//! `Skills` plugin state structs, capability turn/app event handlers, and `core::Plugin` impl.

use crate::contract::{
    self, normalize_channel_key, PinnedSkillConfig, SkillsCompactionDonePayload, SkillsPluginConfig,
};
use crate::discovery::{
    collect_channel_prompt_files, discover_prompt_sections, match_turn_skills_for_context,
    resolve_role_settings,
};
use crate::guards::{
    self, decision_to_loaded_skill, SharedDecisions, SkillGuardState, STATE_SKILLS_LOADED,
    TurnMatchContext,
};
use crate::isolation;
use crate::markdown::{compact, is_false, is_zero_u64, src_str, LoadedSkill, Skill};
use crate::sync::{
    build_skill_hints, build_skills_delta_note, build_state_sync, parse_skills_reload_bust_cache,
    path_opt, render_pinned_skills_block_with_overlays, selection_digest, BuildStateOut,
    RenderedPinnedSkills, SkillsSyncState, StateSyncInput,
};
use crate::contract::{SkillsStatePatch as StatePatch, SkillsTurnState as State};
use crate::local_io::try_load_config_section;
use impromptu_core::agent::Message;
use impromptu_core::pkg::runtime::config_path;
use impromptu_core::tool::{
    classify_turn_store_trust, ContextToolExt, OutputTurnExt, TrustedConfig, TurnStoreTrust,
};
use impromptu_core::{lock_or_recover, state_get, Context, Func, Input, Output, StateFn};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

pub(crate) type SkillsConfig = SkillsPluginConfig;

#[derive(Clone, Default)]
pub struct Skills {
    pub paths: Vec<String>,
    pub fallback_paths: Vec<PathBuf>,
    pub roots: Vec<(String, PathBuf)>,
    pub workspace: Option<PathBuf>,
    pub enforce_allowed_tools: Option<bool>,
    pub shell_access: Option<bool>,
    pub skip_agents_md: bool,
    pub no_global_skills: bool,
    pub cwd: Option<PathBuf>,
    pub channel: Option<String>,
    pub pinned_skills: Vec<PinnedSkillConfig>,
    pub pinned_skills_override: bool,
    pub channel_prompt_files: BTreeMap<String, Vec<String>>,
    pub channel_prompt_files_override: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsConfigState {
    pub paths: Vec<String>,
    pub fallback_paths: Vec<PathBuf>,
    pub roots: Vec<(String, PathBuf)>,
    pub workspace: Option<PathBuf>,
    pub enforce_allowed_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_access: Option<bool>,
    pub skip_agents_md: bool,
    pub no_global_skills: bool,
    pub config_path: Option<PathBuf>,
    pub role: Option<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_skills: Vec<PinnedSkillConfig>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned_skills_override: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channel_prompt_files: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub channel_prompt_files_override: bool,
}

impl SkillsConfigState {
    pub const KEY: &'static str = "skills.config";
}

/// Role-scoped skill bindings hydrated from the Store `role_skills` + `skills` tables.
/// Used to enforce strict catalog isolation for narrow (`shell_access = false`) roles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleSkillBindings {
    pub enabled_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub store_skills: Vec<Skill>,
}

impl RoleSkillBindings {
    pub const KEY: &'static str = "skills.role_bindings";
}

/// Active channel prompt-file overrides hydrated from a Store `channel:<ch>` node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelPromptFiles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_files: Vec<String>,
}

impl ChannelPromptFiles {
    pub const KEY: &'static str = "skills.channel_prompts";
}

enum CatalogResolution {
    Loaded {
        catalog: Vec<LoadedSkill>,
        enforce_allowed: bool,
        shell_access: bool,
        rollback_err: Option<String>,
    },
    Early(Box<BuildStateOut>),
    Empty,
}

#[derive(Clone, Copy)]
struct TurnBuildOpts {
    lock_session: bool,
    bust_cache: bool,
}

struct CatalogInputs<'a> {
    cfg: Option<&'a Path>,
    role: Option<&'a str>,
    bundled: BundledSkills,
    dyn_paths: DynamicSkillPaths,
    role_bindings: &'a RoleSkillBindings,
    has_decisions: bool,
    has_pinned: bool,
    bust_cache: bool,
}

impl Skills {
    pub fn from_override(override_path: Option<&Path>, fallback_paths: Vec<PathBuf>) -> Self {
        match override_path {
            Some(p) => Self {
                paths: vec![p.display().to_string()],
                ..Default::default()
            },
            None => Self {
                fallback_paths,
                ..Default::default()
            },
        }
    }

    pub fn to_config_state(
        &self,
        config_path: Option<PathBuf>,
        role: Option<String>,
        cwd: Option<PathBuf>,
    ) -> SkillsConfigState {
        SkillsConfigState {
            paths: self.paths.clone(),
            fallback_paths: self.fallback_paths.clone(),
            roots: self.roots.clone(),
            workspace: self.workspace.clone(),
            enforce_allowed_tools: self.enforce_allowed_tools,
            shell_access: self.shell_access,
            skip_agents_md: self.skip_agents_md,
            no_global_skills: self.no_global_skills,
            config_path,
            role,
            cwd: cwd.or_else(|| self.cwd.clone()),
            channel: self.channel.clone(),
            pinned_skills: self.pinned_skills.clone(),
            pinned_skills_override: self.pinned_skills_override,
            channel_prompt_files: self.channel_prompt_files.clone(),
            channel_prompt_files_override: self.channel_prompt_files_override,
        }
    }

    pub fn from_config_state(cfg: SkillsConfigState) -> Self {
        Self {
            paths: cfg.paths,
            fallback_paths: cfg.fallback_paths,
            roots: cfg.roots,
            workspace: cfg.workspace,
            enforce_allowed_tools: cfg.enforce_allowed_tools,
            shell_access: cfg.shell_access,
            skip_agents_md: cfg.skip_agents_md,
            no_global_skills: cfg.no_global_skills,
            cwd: cfg.cwd,
            channel: cfg.channel,
            pinned_skills: cfg.pinned_skills,
            pinned_skills_override: cfg.pinned_skills_override,
            channel_prompt_files: cfg.channel_prompt_files,
            channel_prompt_files_override: cfg.channel_prompt_files_override,
        }
    }

    fn has_matching_pinned(&self, cfg: Option<&Path>, role: Option<&str>) -> Result<bool, String> {
        let c: SkillsConfig = cfg
            .filter(|p| p.exists())
            .map(|p| try_load_config_section(p, "skills"))
            .transpose()?
            .unwrap_or_default();
        let entries = if self.pinned_skills_override || !self.pinned_skills.is_empty() {
            &self.pinned_skills
        } else {
            &c.pinned_skills
        };
        if entries.is_empty() {
            return Ok(false);
        }
        contract::validate_pinned_skills(entries)?;
        Ok(entries.iter().any(|e| e.matches_role(role)))
    }

    fn resolve_pinned(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        catalog: &[LoadedSkill],
    ) -> Result<Option<RenderedPinnedSkills>, String> {
        let c: SkillsConfig = cfg
            .filter(|p| p.exists())
            .map(|p| try_load_config_section(p, "skills"))
            .transpose()?
            .unwrap_or_default();
        let entries = if self.pinned_skills_override || !self.pinned_skills.is_empty() {
            &self.pinned_skills
        } else {
            &c.pinned_skills
        };
        if entries.is_empty() {
            return Ok(None);
        }
        let isolated = isolation::is_skills_isolated(self.no_global_skills || c.no_global_skills);
        let roots = self.confined_roots(cfg, &c, self.cwd.as_deref(), isolated);
        let catalog_sources: BTreeMap<String, crate::sync::CatalogPinnedSource> = catalog
            .iter()
            .map(|ls| {
                (
                    ls.skill.name.clone(),
                    crate::sync::CatalogPinnedSource {
                        base_path: ls.skill.path.clone(),
                        overlay_paths: ls.skill.overlay_paths.clone(),
                    },
                )
            })
            .collect();
        render_pinned_skills_block_with_overlays(entries, role, &roots, &catalog_sources)
    }

    pub fn populate_state_in(&self, ctx: &mut Context) -> Result<(), String> {
        let tr = ctx.trusted();
        let cfg = config_path(&tr);
        let role = tr.get("role").and_then(Value::as_str);
        let match_ctx = TurnMatchContext {
            role: role.map(str::to_string),
            ..Default::default()
        };
        let cur = ctx_turn_state_snapshot(ctx);
        if let Some(out) = self.build_state(
            cfg.as_deref(),
            role,
            &cur,
            &match_ctx,
            TurnBuildOpts {
                lock_session: false,
                bust_cache: false,
            },
        )? {
            if let Ok(v) = serde_json::to_value(&out.st) {
                ctx_plugin_state_insert(ctx, SkillsState::KEY, v);
            }
        }
        Ok(())
    }

    fn resolve_catalog_for_state(
        &self,
        inp: CatalogInputs<'_>,
        existing_sync: &Option<SkillsSyncState>,
    ) -> Result<CatalogResolution, String> {
        match self.load_catalog_checked(
            inp.cfg,
            inp.role,
            inp.bundled,
            inp.dyn_paths,
            inp.role_bindings,
        ) {
            Ok(Some((catalog, enforce_allowed, shell_access))) => Ok(CatalogResolution::Loaded {
                catalog,
                enforce_allowed,
                shell_access,
                rollback_err: None,
            }),
            Ok(None) => {
                if !inp.has_decisions && !inp.has_pinned {
                    if let Some(mut sync) = existing_sync.clone() {
                        if inp.bust_cache {
                            let had_pinned = !sync.frozen_pinned.is_empty();
                            sync.frozen_index.clear();
                            sync.clear_pinned();
                            if had_pinned {
                                sync.pinned_refresh_generation =
                                    sync.pinned_refresh_generation.saturating_add(1);
                            }
                            sync.frozen_allowed_patterns.clear();
                            sync.last_sent_skills.clear();
                            sync.last_sent_selection_digest =
                                selection_digest(&sync.last_sent_skills);
                            sync.catalog_digest.clear();
                            sync.last_good_catalog.clear();
                            sync.reload_generation =
                                sync.reload_generation.max(1).saturating_add(1);
                            sync.pending_bust_cache = false;
                            sync.rolled_back = false;
                            sync.last_reload_error = None;
                            let st = SkillsState {
                                reload_generation: sync.reload_generation,
                                ..Default::default()
                            };
                            return Ok(CatalogResolution::Early(Box::new(BuildStateOut {
                                st,
                                sync: Some(sync),
                                sync_dirty: true,
                                tail_note: None,
                                guards: SkillGuardState::default(),
                            })));
                        }
                        let delta = (!sync.last_sent_skills.is_empty())
                            .then(|| {
                                build_skills_delta_note(
                                    &sync.last_sent_skills,
                                    &BTreeMap::new(),
                                    &[],
                                )
                            })
                            .flatten();
                        let sync_dirty = delta.is_some();
                        if sync_dirty {
                            sync.last_sent_skills.clear();
                            sync.last_sent_selection_digest =
                                selection_digest(&sync.last_sent_skills);
                        }
                        let st = SkillsState {
                            pinned_skills: sync.frozen_pinned_names.clone(),
                            pinned_bytes: sync.frozen_pinned.len(),
                            pinned_truncated: sync.frozen_pinned_truncated,
                            ..Default::default()
                        };
                        return Ok(CatalogResolution::Early(Box::new(BuildStateOut {
                            st,
                            sync: Some(sync),
                            sync_dirty,
                            tail_note: delta,
                            guards: SkillGuardState::default(),
                        })));
                    }
                    return Ok(CatalogResolution::Empty);
                }
                let shell_access = resolve_role_settings(
                    inp.cfg,
                    inp.role,
                    self.shell_access,
                    self.no_global_skills,
                    &[],
                )
                .map(|rs| rs.shell_access)
                .unwrap_or_else(|_| self.shell_access.unwrap_or(true));
                Ok(CatalogResolution::Loaded {
                    catalog: Vec::new(),
                    enforce_allowed: self.enforce_allowed_tools.unwrap_or(false),
                    shell_access,
                    rollback_err: None,
                })
            }
            Err(err) => {
                if let Some(ref sync) = existing_sync {
                    if sync.reload_generation > 0 || !sync.last_good_catalog.is_empty() {
                        let shell_access = resolve_role_settings(
                            inp.cfg,
                            inp.role,
                            self.shell_access,
                            self.no_global_skills,
                            &[],
                        )
                        .map(|rs| rs.shell_access)
                        .unwrap_or_else(|_| self.shell_access.unwrap_or(true));
                        Ok(CatalogResolution::Loaded {
                            catalog: sync.last_good_catalog.clone(),
                            enforce_allowed: sync.frozen_enforce_allowed,
                            shell_access,
                            rollback_err: Some(err),
                        })
                    } else {
                        Err(err)
                    }
                } else {
                    Err(err)
                }
            }
        }
    }

    fn build_state(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        app: &State,
        match_ctx: &TurnMatchContext,
        opts: TurnBuildOpts,
    ) -> Result<Option<BuildStateOut>, String> {
        let existing_sync: Option<SkillsSyncState> = app
            .plugin_state
            .get(SkillsSyncState::KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let effective_bust_cache = opts.bust_cache
            || existing_sync
                .as_ref()
                .is_some_and(|s| s.pending_bust_cache);
        let needs_pinned_refresh = existing_sync.is_none() || effective_bust_cache;
        let has_pinned = if needs_pinned_refresh {
            self.has_matching_pinned(cfg, role)?
        } else {
            existing_sync
                .as_ref()
                .is_some_and(|s| !s.frozen_pinned.is_empty())
        };
        let bundled = read_plugin_state(app, BundledSkills::KEY)?;
        let dyn_paths = read_plugin_state(app, DynamicSkillPaths::KEY)?;
        let role_bindings: RoleSkillBindings = read_plugin_state(app, RoleSkillBindings::KEY)?;
        let decisions_state: SharedDecisions = read_plugin_state(app, SharedDecisions::KEY)?;
        let decision_skills: Vec<LoadedSkill> = decisions_state
            .decisions
            .iter()
            .filter(|d| d.enabled && !d.id.trim().is_empty())
            .map(decision_to_loaded_skill)
            .collect();

        let (cat, enforce_allowed, shell_access, rollback_err) = match self
            .resolve_catalog_for_state(
                CatalogInputs {
                    cfg,
                    role,
                    bundled,
                    dyn_paths,
                    role_bindings: &role_bindings,
                    has_decisions: !decision_skills.is_empty(),
                    has_pinned,
                    bust_cache: effective_bust_cache,
                },
                &existing_sync,
            )? {
            CatalogResolution::Loaded {
                catalog,
                enforce_allowed,
                shell_access,
                rollback_err,
            } => (catalog, enforce_allowed, shell_access, rollback_err),
            CatalogResolution::Early(early) => return Ok(Some(*early)),
            CatalogResolution::Empty => return Ok(None),
        };
        let refresh_pinned = if needs_pinned_refresh && rollback_err.is_none() {
            Some(self.resolve_pinned(cfg, role, &cat)?)
        } else {
            None
        };

        let selection = read_plugin_state(app, SkillSelection::KEY).unwrap_or_default();
        let (mut st, mut active_static, mut active_all) = (
            SkillsState {
                selection,
                enforce_allowed,
                ..Default::default()
            },
            Vec::new(),
            Vec::new(),
        );
        for ls in cat.iter().chain(decision_skills.iter()) {
            let s = &ls.skill;
            let role_blocked = !shell_access
                && ls.origin != "decision"
                && role_bindings.disabled_skills.iter().any(|d| d == &s.name);
            let enabled = !role_blocked && st.selection.is_enabled(&s.name);
            st.available.push(SkillEntry {
                name: s.name.clone(),
                description: compact(&s.description),
                source: ls.via.clone().unwrap_or_else(|| src_str(s)),
                path: path_opt(s),
                enabled,
                model_invocable: s.is_model_invocable(),
                user_invocable: s.is_user_invocable(),
            });
            if !s.overlay_paths.is_empty() {
                st.overlay_paths.insert(
                    s.name.clone(),
                    s.overlay_paths
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect(),
                );
            }
            if enabled {
                if !ls.origin.is_empty() {
                    *st.origin_counts.entry(ls.origin.clone()).or_default() += 1;
                }
                if s.is_model_invocable() {
                    st.invocable.push(s.name.clone());
                }
                if ls.origin != "decision" {
                    active_static.push(ls.clone());
                }
                active_all.push(ls.clone());
            }
        }
        st.loaded_count = active_all.len();
        let matched = match_turn_skills_for_context(&active_all, match_ctx);
        st.injected_skills = matched
            .iter()
            .map(|(ls, _, _)| ls.skill.name.clone())
            .collect();
        let guards = guards::build_guard_state_for_matched(&matched);
        let frozen_tools = if effective_bust_cache && rollback_err.is_none() {
            None
        } else {
            existing_sync
                .as_ref()
                .filter(|s| s.frozen_enforce_allowed)
                .map(|s| s.frozen_allowed_patterns.clone())
        };
        let already_sent = if effective_bust_cache && rollback_err.is_none() {
            None
        } else {
            existing_sync.as_ref().map(|s| &s.sent_turn_hints)
        };
        let (hints, usage, newly_sent_hints) =
            build_skill_hints(&matched, frozen_tools.as_deref(), already_sent);
        st.turn_usage = usage;
        let mut out = build_state_sync(StateSyncInput {
            existing_sync,
            st,
            full_catalog: &cat,
            active: &active_static,
            hints,
            newly_sent_hints,
            lock_session: opts.lock_session,
            bust_cache: effective_bust_cache,
            rollback_error: rollback_err,
        });
        if out.st.rolled_back {
            if let Some(ref sync) = out.sync {
                if !sync.frozen_pinned.is_empty() {
                    out.st.pinned_skills = sync.frozen_pinned_names.clone();
                    out.st.pinned_bytes = sync.frozen_pinned.len();
                    out.st.pinned_truncated = sync.frozen_pinned_truncated;
                }
            }
        } else if let Some(pinned_opt) = refresh_pinned {
            match pinned_opt {
                Some(ref pinned) => {
                    out.st.pinned_skills = pinned.names.clone();
                    out.st.pinned_bytes = pinned.block.len();
                    out.st.pinned_truncated = pinned.truncated;
                    if let Some(ref mut sync) = out.sync {
                        sync.apply_pinned(pinned);
                        sync.pinned_refresh_generation =
                            sync.pinned_refresh_generation.saturating_add(1).max(1);
                        out.sync_dirty = true;
                    }
                }
                None => {
                    out.st.pinned_skills.clear();
                    out.st.pinned_bytes = 0;
                    out.st.pinned_truncated = false;
                    if let Some(ref mut sync) = out.sync {
                        if !sync.frozen_pinned.is_empty() {
                            sync.clear_pinned();
                            sync.pinned_refresh_generation =
                                sync.pinned_refresh_generation.saturating_add(1);
                            out.sync_dirty = true;
                        }
                    }
                }
            }
        } else if let Some(ref sync) = out.sync {
            if !sync.frozen_pinned.is_empty() {
                out.st.pinned_skills = sync.frozen_pinned_names.clone();
                out.st.pinned_bytes = sync.frozen_pinned.len();
                out.st.pinned_truncated = sync.frozen_pinned_truncated;
            }
        }
        out.guards = guards;
        Ok(Some(out))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BundledSkills {
    pub paths: Vec<PathBuf>,
    pub skills: Vec<Skill>,
}

impl BundledSkills {
    pub const KEY: &'static str = "skills.bundled";
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillSelection {
    pub enabled: Option<Vec<String>>,
    pub disabled: Vec<String>,
}

impl SkillSelection {
    pub const KEY: &'static str = "skills.selection";

    pub fn is_enabled(&self, name: &str) -> bool {
        !self.disabled.iter().any(|d| d == name)
            && self
                .enabled
                .as_ref()
                .is_none_or(|a| a.iter().any(|e| e == name))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: Option<String>,
    pub enabled: bool,
    pub model_invocable: bool,
    pub user_invocable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillTurnUsage {
    pub name: String,
    pub origin: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsState {
    pub loaded_count: usize,
    pub invocable: Vec<String>,
    pub injected_skills: Vec<String>,
    pub allowed_patterns: Vec<String>,
    pub available: Vec<SkillEntry>,
    pub selection: SkillSelection,
    pub enforce_allowed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_usage: Vec<SkillTurnUsage>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub origin_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub reload_generation: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pinned_bytes: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned_truncated: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overlay_paths: BTreeMap<String, Vec<String>>,
}

impl SkillsState {
    pub const KEY: &'static str = "skills";
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DynamicSkillPaths {
    pub paths: Vec<String>,
    pub disabled_paths: Vec<String>,
}

impl DynamicSkillPaths {
    pub const KEY: &'static str = "skills.paths";
}

pub fn attach_skill_paths<RF, RFut>(ctx: &mut Context, initial_paths: Option<Value>, read_paths: RF)
where
    RF: Fn() -> RFut + Send + Sync + 'static,
    RFut: std::future::Future<Output = Option<Value>> + Send + 'static,
{
    if let Some(v) = initial_paths {
        ctx_plugin_state_insert(ctx, DynamicSkillPaths::KEY, v);
    }
    let read_paths = Arc::new(read_paths);
    ctx.func(
        Func::on(DynamicSkillPaths::KEY, ["turn.start"], move |_, _| {
            let r = Arc::clone(&read_paths);
            async move {
                Ok(match r().await {
                    Some(v) => Output::default().with_plugin_state(DynamicSkillPaths::KEY, &v),
                    None => Output::default(),
                })
            }
        })
        .with_priority(-10),
    );
}

pub(crate) fn ctx_plugin_state_get(ctx: &Context, key: &str) -> Option<Value> {
    if ctx.has_state() && !ctx.has_external_state() {
        ctx.memory_kv().get(key).cloned()
    } else {
        None
    }
}

pub(crate) fn ctx_plugin_state_insert(ctx: &mut Context, key: impl Into<String>, value: Value) {
    if !ctx.has_external_state() {
        ctx.enable_memory_state();
        ctx.memory_put(key.into(), value);
    }
}

pub(crate) fn ctx_turn_state_snapshot(ctx: &Context) -> State {
    let plugin_state = if ctx.has_state() && !ctx.has_external_state() {
        (**ctx.memory_kv()).clone()
    } else {
        BTreeMap::new()
    };
    State {
        shutting_down: ctx.shutting_down,
        plugin_state,
        ..State::default()
    }
}

pub(crate) async fn overlay_state_keys(
    base: &State,
    state: &Option<StateFn>,
    keys: impl IntoIterator<Item = &str>,
) -> State {
    let mut out = base.clone();
    if state.is_none() {
        return out;
    }
    let mut checked = std::collections::HashSet::new();
    for k in keys {
        if checked.insert(k.to_string()) {
            if let Ok(val) = state_get(state, k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k.to_string(), v)),
                    None => drop(out.plugin_state.remove(k)),
                }
            }
        }
    }
    let existing: Vec<String> = out.plugin_state.keys().cloned().collect();
    for k in existing {
        if checked.insert(k.clone()) {
            if let Ok(val) = state_get(state, &k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k, v)),
                    None => drop(out.plugin_state.remove(&k)),
                }
            }
        }
    }
    out
}

pub(crate) fn read_plugin_state<T: DeserializeOwned + Default>(
    st: &State,
    key: &str,
) -> Result<T, String> {
    match st.plugin_state.get(key) {
        Some(val) => {
            serde_json::from_value(val.clone()).map_err(|e| format!("invalid {key} state: {e}"))
        }
        None => Ok(T::default()),
    }
}

fn catalog_sig(mut v: Value) -> Value {
    if let Some(obj) = v.as_object_mut() {
        obj.remove("turn_usage");
        obj.remove("injected_skills");
    }
    v
}

pub fn attach_skills<RF, RFut, WF, WFut>(
    ctx: &mut Context,
    initial_selection: Option<Value>,
    read_selection: RF,
    write_meta: WF,
) where
    RF: Fn() -> RFut + Send + Sync + 'static,
    RFut: std::future::Future<Output = Option<Value>> + Send + 'static,
    WF: Fn(Value) -> WFut + Send + Sync + 'static,
    WFut: std::future::Future<Output = bool> + Send + 'static,
{
    if let Some(v) = initial_selection {
        ctx_plugin_state_insert(ctx, SkillSelection::KEY, v);
    }
    let read_selection = Arc::new(read_selection);
    ctx.func(
        Func::on(SkillSelection::KEY, ["turn.start"], move |_, _| {
            let r = Arc::clone(&read_selection);
            async move {
                Ok(match r().await {
                    Some(v) => Output::default().with_plugin_state(SkillSelection::KEY, &v),
                    None => Output::default(),
                })
            }
        })
        .with_priority(-10),
    );
    let (write_meta, last) = (Arc::new(write_meta), Arc::new(Mutex::new(None::<Value>)));
    ctx.on("agent-skills-meta", ["turn.done"], move |inp, state| {
        let (w, last) = (Arc::clone(&write_meta), Arc::clone(&last));
        async move {
            let val = match state_get(&state, SkillsState::KEY).await.ok().flatten() {
                Some(v) => Some(v),
                None => inp.ctx().and_then(|c| ctx_plugin_state_get(c, SkillsState::KEY)),
            };
            let Some(val) = val else {
                return Ok(Default::default());
            };
            let sig = catalog_sig(val.clone());
            if Some(&sig) == lock_or_recover(&last).as_ref() {
                return Ok(Default::default());
            }
            if w(val).await {
                *lock_or_recover(&last) = Some(sig);
            }
            Ok(Default::default())
        }
    });
}

pub(crate) fn env_on(k: &str) -> bool {
    matches!(
        std::env::var(k).as_deref().map(str::trim),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

struct ResolvedSkillEnv {
    skills: Skills,
    cfg: Option<PathBuf>,
    role: Option<String>,
    channel: Option<String>,
    cwd: Option<PathBuf>,
}

fn env_strings_list(key: &str) -> Vec<String> {
    let Ok(raw) = std::env::var(key) else {
        return Vec::new();
    };
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    if t.starts_with('[') {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(t) {
            return items.into_iter().filter(|s| !s.trim().is_empty()).collect();
        }
    }
    vec![t.to_string()]
}

fn resolve_skill_env(app: &State, payload: &Value) -> Result<ResolvedSkillEnv, String> {
    let mut cfg_state: SkillsConfigState = read_plugin_state(app, SkillsConfigState::KEY)?;
    if cfg_state.paths.is_empty() {
        cfg_state.paths = env_strings_list("IMP_SKILLS_CLI");
    }
    if cfg_state.fallback_paths.is_empty() {
        cfg_state.fallback_paths = env_strings_list("IMP_SKILL_FALLBACK_PATHS")
            .into_iter()
            .map(PathBuf::from)
            .collect();
    }
    if env_on("IMP_NO_AGENTS_MD") {
        cfg_state.skip_agents_md = true;
    }
    let cfg = cfg_state.config_path.clone().or_else(|| {
        std::env::var_os("IMP_CONFIG_PATH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    });
    if isolation::is_skills_isolated(cfg_state.no_global_skills) {
        cfg_state.no_global_skills = true;
    } else if let Some(ref cp) = cfg {
        if let Ok(c) = try_load_config_section::<SkillsConfig>(cp, "skills") {
            if c.no_global_skills {
                cfg_state.no_global_skills = true;
            }
        }
    }
    let role = cfg_state.role.clone().or_else(|| {
        std::env::var("IMP_ROLE")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    let channel = match payload
        .get("channel")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => Some(normalize_channel_key(raw)?),
        None => match cfg_state.channel.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(raw) => Some(normalize_channel_key(raw)?),
            None => match std::env::var("IMP_CHANNEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
            {
                Some(raw) => Some(normalize_channel_key(&raw)?),
                None => None,
            },
        },
    };
    cfg_state.channel = channel.clone();
    let explicit_cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| cfg_state.cwd.clone())
        .or_else(|| {
            std::env::var("IMP_CWD")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var("IMP_WORKSPACE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
        });
    cfg_state.cwd = explicit_cwd.clone();
    let cwd = explicit_cwd.or_else(|| std::env::current_dir().ok());
    Ok(ResolvedSkillEnv {
        skills: Skills::from_config_state(cfg_state),
        cfg,
        role,
        channel,
        cwd,
    })
}

pub fn handle_app_start(app: &State, payload: &Value) -> Result<StatePatch, String> {
    let env = resolve_skill_env(app, payload)?;
    let mut patch = StatePatch::default();
    let skills_cfg: SkillsConfig = match env
        .cfg
        .as_deref()
        .filter(|p| p.exists())
        .map(|p| try_load_config_section(p, "skills"))
        .transpose()
    {
        Ok(opt) => opt.unwrap_or_default(),
        Err(e) if e.contains("channel_prompt_files") || e.contains("pinned_skills") => {
            return Err(e);
        }
        // Defer non-app.start `[skills]` schema errors (e.g. `paths = 123`) to `turn.start` so the
        // turn loop records the structured `turn denied: invalid [skills]` diagnostic.
        Err(_) => SkillsConfig::default(),
    };
    let isolated =
        isolation::is_skills_isolated(env.skills.no_global_skills || skills_cfg.no_global_skills);
    let refs: Vec<_> = env
        .skills
        .roots
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_path()))
        .collect();
    let role_settings = resolve_role_settings(
        env.cfg.as_deref(),
        env.role.as_deref(),
        env.skills.shell_access,
        isolated,
        &refs,
    )?;
    let store_prompts: ChannelPromptFiles = read_plugin_state(app, ChannelPromptFiles::KEY)?;
    let active_channel = match env
        .channel
        .as_deref()
        .or(store_prompts.channel.as_deref())
        .or(role_settings.channel.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => Some(normalize_channel_key(raw)?),
        None => None,
    };

    if !env.skills.skip_agents_md && !env_on("IMP_NO_AGENTS_MD") {
        let home = std::env::var_os("HOME")
            .filter(|s| !s.is_empty() && !isolated && !env_on("IMP_NO_USER_AGENTS_MD"))
            .map(PathBuf::from);
        if let Some(ref cwd) = env.cwd {
            let narrow_role = (!role_settings.shell_access)
                .then_some(env.role.as_deref())
                .flatten();
            let empty_map = BTreeMap::new();
            let disk_ch_map = if env.skills.channel_prompt_files_override {
                &empty_map
            } else {
                &skills_cfg.channel_prompt_files
            };
            let ch_files = match active_channel.as_deref() {
                Some(ch) => collect_channel_prompt_files(
                    env.cfg.as_deref(),
                    ch,
                    disk_ch_map,
                    &env.skills.channel_prompt_files,
                    Some(&store_prompts),
                )?,
                None => Vec::new(),
            };
            let prompt_roots =
                env.skills
                    .confined_roots(env.cfg.as_deref(), &skills_cfg, Some(cwd), isolated);
            let secs = discover_prompt_sections(
                home.as_deref(),
                cwd,
                &app.system_prompt,
                narrow_role,
                &ch_files,
                &prompt_roots,
            )?;
            if !secs.is_empty() {
                patch.append_system = Some(secs.join("\n\n"));
            }
        }
    }
    let empty_ctx = TurnMatchContext {
        role: env.role.clone(),
        ..Default::default()
    };
    if let Ok(Some(out)) = env.skills.build_state(
        env.cfg.as_deref(),
        env.role.as_deref(),
        app,
        &empty_ctx,
        TurnBuildOpts {
            lock_session: false,
            bust_cache: false,
        },
    ) {
        let st_val = serde_json::to_value(&out.st).map_err(|e| format!("encode skills: {e}"))?;
        patch
            .plugin_state_patch
            .insert(SkillsState::KEY.into(), st_val);
    }
    Ok(patch)
}

/// Schedules an explicit skills reload on `app`.
///
/// When `bust_cache` is `false`, returns an empty patch (default prefix-cache-preserving
/// `<skills_delta>` hot-reload already runs automatically on the next `turn.start`). When
/// `bust_cache` is `true` and a session `SkillsSyncState` exists, marks `pending_bust_cache = true`
/// so the next `turn.start` refreshes the frozen `<available_skills>` index, `pinned_skills`
/// block, and `allowed_patterns` snapshot without requiring a process restart.
pub fn handle_skills_reload(app: &State, bust_cache: bool) -> Result<StatePatch, String> {
    if !bust_cache {
        return Ok(StatePatch::default());
    }
    let Some(mut sync) = app
        .plugin_state
        .get(SkillsSyncState::KEY)
        .and_then(|v| serde_json::from_value::<SkillsSyncState>(v.clone()).ok())
    else {
        return Ok(StatePatch::default());
    };
    sync.pending_bust_cache = true;
    let mut patch = StatePatch::default();
    let v = serde_json::to_value(&sync).map_err(|e| format!("encode skills.sync: {e}"))?;
    patch
        .plugin_state_patch
        .insert(SkillsSyncState::KEY.into(), v);
    Ok(patch)
}

pub fn handle_turn_start(app: &State, payload: &Value) -> Result<StatePatch, String> {
    let env = resolve_skill_env(app, payload)?;
    let user_input = payload["user_input"].as_str().unwrap_or("");
    let payload_bust = payload
        .get("bust_cache")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let bust_cache = payload_bust || parse_skills_reload_bust_cache(user_input);
    let match_ctx = TurnMatchContext::from_payload(user_input, env.role.as_deref(), payload);
    let mut patch = StatePatch::default();
    let Some(BuildStateOut {
        st,
        sync,
        sync_dirty,
        tail_note,
        guards,
    }) = env.skills.build_state(
        env.cfg.as_deref(),
        env.role.as_deref(),
        app,
        &match_ctx,
        TurnBuildOpts {
            lock_session: true,
            bust_cache,
        },
    )?
    else {
        if app.plugin_state.contains_key(SkillsState::KEY) {
            let empty = serde_json::to_value(SkillsState::default())
                .map_err(|e| format!("encode skills: {e}"))?;
            patch
                .plugin_state_patch
                .insert(SkillsState::KEY.into(), empty);
        }
        if app.plugin_state.contains_key(STATE_SKILLS_LOADED) {
            let empty_l = serde_json::to_value(guards::LoadedSkillsSnapshot::default())
                .map_err(|e| format!("encode skills.loaded: {e}"))?;
            patch
                .plugin_state_patch
                .insert(STATE_SKILLS_LOADED.into(), empty_l);
        }
        if app.plugin_state.contains_key(SkillGuardState::KEY) {
            let empty_g = serde_json::to_value(SkillGuardState::default())
                .map_err(|e| format!("encode skills.guard: {e}"))?;
            patch
                .plugin_state_patch
                .insert(SkillGuardState::KEY.into(), empty_g);
        }
        return Ok(patch);
    };
    if let Some(frozen) = sync.as_ref().and_then(SkillsSyncState::system_block) {
        patch.append_system = Some(frozen);
    }
    if sync_dirty {
        if let Some(ref s) = sync {
            let v = serde_json::to_value(s).map_err(|e| format!("encode skills.sync: {e}"))?;
            patch
                .plugin_state_patch
                .insert(SkillsSyncState::KEY.into(), v);
        }
    }
    if let Some(note) = tail_note {
        patch.append_messages.push(Message::user(note));
    }
    let loaded_snap = guards::LoadedSkillsSnapshot {
        enforce_allowed: st.enforce_allowed,
        allowed_patterns: st.allowed_patterns.clone(),
        loaded: st.available.iter().map(|e| e.name.clone()).collect(),
        matched: st.injected_skills.clone(),
        rules: guards.rules.clone(),
    };
    let loaded_val = serde_json::to_value(&loaded_snap)
        .map_err(|e| format!("encode skills.loaded: {e}"))?;
    patch
        .plugin_state_patch
        .insert(STATE_SKILLS_LOADED.into(), loaded_val);
    let guards_val =
        serde_json::to_value(&guards).map_err(|e| format!("encode skills.guard: {e}"))?;
    patch
        .plugin_state_patch
        .insert(SkillGuardState::KEY.into(), guards_val);
    let st_val = serde_json::to_value(&st).map_err(|e| format!("encode skills: {e}"))?;
    patch
        .plugin_state_patch
        .insert(SkillsState::KEY.into(), st_val);
    Ok(patch)
}

/// Refreshes role-matched `pinned_skills` on `compaction.done`, enforcing the `4k` tok (`16 KiB`)
/// per-skill and `8k` tok (`32 KiB`) total caps on the single `SkillsSyncState::frozen_pinned`
/// system-prompt surface.
///
/// Because `compaction.done` runs between turns and `turn.start` rebuilds `messages[0]`
/// (`role == "system"`) from `SkillsSyncState::system_block()`, this handler never appends a
/// second copy of `fresh.block` into `append_messages` (which would duplicate `pinned_skills`
/// across `system_prompt` and `messages` and breach the `32 KiB` total cap). Unchanged digests
/// leave `frozen_pinned` untouched to preserve KV-cache stability, and pre-Turn-1 deliveries
/// (`existing_sync.is_none()`) are no-ops so Turn 1 emits a single copy alongside the catalog.
pub fn handle_compaction_done(app: &State, payload: &Value) -> Result<StatePatch, String> {
    let parsed =
        SkillsCompactionDonePayload::from_event_payload(payload).map_err(|e| e.message)?;
    let env = resolve_skill_env(app, payload)?;
    let Some(mut sync) = app
        .plugin_state
        .get(SkillsSyncState::KEY)
        .and_then(|v| serde_json::from_value::<SkillsSyncState>(v.clone()).ok())
    else {
        return Ok(StatePatch::default());
    };
    let generation = parsed.compaction_count.filter(|&g| g > 0).map(|g| g as u64);

    let bundled = read_plugin_state(app, BundledSkills::KEY).unwrap_or_default();
    let dyn_paths = read_plugin_state(app, DynamicSkillPaths::KEY).unwrap_or_default();
    let role_bindings: RoleSkillBindings =
        read_plugin_state(app, RoleSkillBindings::KEY).unwrap_or_default();
    let catalog_for_overlays = env
        .skills
        .load_catalog_checked(
            env.cfg.as_deref(),
            env.role.as_deref(),
            bundled,
            dyn_paths,
            &role_bindings,
        )
        .ok()
        .flatten()
        .map_or_else(|| sync.last_good_catalog.clone(), |(cat, _, _)| cat);

    let mut patch = StatePatch::default();
    let compaction_advanced = generation
        .map_or(!sync.sent_turn_hints.is_empty(), |g| sync.last_compaction_generation != Some(g));
    if compaction_advanced {
        sync.sent_turn_hints.clear();
    }
    match env.skills.resolve_pinned(
        env.cfg.as_deref(),
        env.role.as_deref(),
        &catalog_for_overlays,
    )? {
        Some(fresh) => {
            if sync.frozen_pinned_digest == fresh.digest {
                if compaction_advanced {
                    if generation.is_some() {
                        sync.last_compaction_generation = generation;
                    }
                    let sv = serde_json::to_value(&sync)
                        .map_err(|e| format!("encode skills.sync: {e}"))?;
                    patch
                        .plugin_state_patch
                        .insert(SkillsSyncState::KEY.into(), sv);
                }
                return Ok(patch);
            }
            sync.apply_pinned(&fresh);
            sync.pinned_refresh_generation = sync.pinned_refresh_generation.saturating_add(1);
            if generation.is_some() {
                sync.last_compaction_generation = generation;
            }
            let sv = serde_json::to_value(&sync).map_err(|e| format!("encode skills.sync: {e}"))?;
            patch
                .plugin_state_patch
                .insert(SkillsSyncState::KEY.into(), sv);

            let mut st: SkillsState = read_plugin_state(app, SkillsState::KEY).unwrap_or_default();
            st.pinned_skills = fresh.names;
            st.pinned_bytes = fresh.block.len();
            st.pinned_truncated = fresh.truncated;
            let stv = serde_json::to_value(&st).map_err(|e| format!("encode skills: {e}"))?;
            patch
                .plugin_state_patch
                .insert(SkillsState::KEY.into(), stv);
        }
        None => {
            if !sync.frozen_pinned.is_empty() {
                sync.clear_pinned();
                sync.pinned_refresh_generation = sync.pinned_refresh_generation.saturating_add(1);
                if generation.is_some() {
                    sync.last_compaction_generation = generation;
                }
                let sv =
                    serde_json::to_value(&sync).map_err(|e| format!("encode skills.sync: {e}"))?;
                patch
                    .plugin_state_patch
                    .insert(SkillsSyncState::KEY.into(), sv);

                if app.plugin_state.contains_key(SkillsState::KEY) {
                    let mut st: SkillsState =
                        read_plugin_state(app, SkillsState::KEY).unwrap_or_default();
                    st.pinned_skills.clear();
                    st.pinned_bytes = 0;
                    st.pinned_truncated = false;
                    let stv =
                        serde_json::to_value(&st).map_err(|e| format!("encode skills: {e}"))?;
                    patch
                        .plugin_state_patch
                        .insert(SkillsState::KEY.into(), stv);
                }
            } else if compaction_advanced {
                if generation.is_some() {
                    sync.last_compaction_generation = generation;
                }
                let sv =
                    serde_json::to_value(&sync).map_err(|e| format!("encode skills.sync: {e}"))?;
                patch
                    .plugin_state_patch
                    .insert(SkillsSyncState::KEY.into(), sv);
            }
        }
    }
    Ok(patch)
}

/// Pure `Skills` capability `turn.start` handler (publishes `skills` + `skills.loaded` without
/// touching `skills.guard` or installing any tool-blocking rule).
pub fn handle_turn_start_capability_only(app: &State, payload: &Value) -> Result<StatePatch, String> {
    let mut patch = handle_turn_start(app, payload)?;
    patch.plugin_state_patch.remove(SkillGuardState::KEY);
    Ok(patch)
}

const TRUSTED_TURN_STORE_KEY: &str = "turn_store";
const TRUSTED_STORES_KEY: &str = "stores";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnStoreGate {
    Allow {
        #[cfg(feature = "store")]
        allow_store_read: bool,
        #[cfg(feature = "store")]
        allow_store_write: bool,
    },
    Skip,
    Malformed(String),
}

#[cfg(feature = "store")]
#[derive(Clone, Copy)]
pub(crate) enum InprocRouterHint<'a> {
    Resolver(&'a dyn impromptu_core::state::TurnStoreResolver),
    Host {
        host: &'a dyn impromptu_core::state::PluginStoreHost,
        ctx: &'a Context,
    },
}

#[cfg(feature = "store")]
impl InprocRouterHint<'_> {
    fn resolve_alias_and_primary(self, requested: Option<&str>) -> Result<(String, bool), String> {
        use impromptu_core::state::{
            Caller, ResolvedTurnChoice, StoreAccessKind, TurnRouteRequest, DEFAULT_STORE_ALIAS,
        };
        match self {
            Self::Resolver(resolver) => {
                let slot = resolver.resolve_turn_store(requested, None, StoreAccessKind::Read)?;
                Ok((slot.alias, slot.primary))
            }
            Self::Host { host, ctx } => {
                let mut probe_ctx = Context::new();
                probe_ctx.extensions = ctx.extensions.clone();
                let probe_inp = Input::new(
                    "skills.capability",
                    impromptu_core::Event::new(contract::EVENT_TURN_START, Value::Null),
                    0,
                )
                .with_ctx(Arc::new(probe_ctx));
                let fallback = Caller::new(contract::PLUGIN_NAME);
                let opts = TurnRouteRequest {
                    label: contract::PLUGIN_NAME,
                    cfg_path: None,
                    primary_target: None,
                    primary_socket: None,
                    cfg_store_id: None,
                    preconfigured: false,
                    fallback_caller: &fallback,
                };
                match host.resolve_turn_store(
                    requested,
                    Some(&probe_inp),
                    StoreAccessKind::Read,
                    &opts,
                )? {
                    ResolvedTurnChoice::Primary { alias, .. } => Ok((alias, true)),
                    ResolvedTurnChoice::HostDirect { .. } => {
                        let alias = requested
                            .map(str::to_string)
                            .or_else(|| host.attached_store_alias(ctx))
                            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
                        Ok((alias, true))
                    }
                    ResolvedTurnChoice::Opened { is_primary, .. } => {
                        let alias = requested
                            .map(str::to_string)
                            .or_else(|| host.attached_store_alias(ctx))
                            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
                        Ok((alias, is_primary))
                    }
                }
            }
        }
    }

    fn is_read_only(self, alias: &str) -> bool {
        use impromptu_core::state::StoreAccessKind;
        match self {
            Self::Resolver(resolver) => resolver
                .resolve_turn_store(Some(alias), None, StoreAccessKind::Write)
                .is_err(),
            Self::Host { host, ctx } => host.router_store_is_read_only(ctx, alias),
        }
    }
}

#[cfg(feature = "store")]
#[derive(Clone, Copy, Default)]
pub(crate) struct PrimaryGateHint<'a> {
    pub primary_alias: Option<&'a str>,
    pub has_config_attachments: bool,
    pub primary_target: Option<&'a impromptu_core::state::StoreTarget>,
    pub pinned_uids: &'a [(String, String)],
    pub read_only: bool,
    pub config_error: bool,
    pub router: Option<InprocRouterHint<'a>>,
}

pub(crate) fn has_non_null_turn_store(trusted: &BTreeMap<String, Value>) -> bool {
    trusted
        .get(TRUSTED_TURN_STORE_KEY)
        .is_some_and(|v| !v.is_null())
}

pub(crate) fn evaluate_turn_store_gate(
    trusted: &BTreeMap<String, Value>,
    #[cfg(feature = "store")] hint: PrimaryGateHint<'_>,
) -> TurnStoreGate {
    let trust = classify_turn_store_trust(trusted);
    if let TurnStoreTrust::Malformed { reason } = trust {
        return TurnStoreGate::Malformed(format!("permission denied: {reason}"));
    }
    match TrustedConfig::parse_turn_store_partition(
        trusted.get(TRUSTED_TURN_STORE_KEY),
        trusted.get(TRUSTED_STORES_KEY),
    ) {
        Err(e) => {
            #[cfg(feature = "store")]
            let e = impromptu_core::state::redact_uri_passwords_in_text(&e);
            return TurnStoreGate::Malformed(e);
        }
        Ok(Some((_, tier, _))) if tier != TrustedConfig::TRUST_TIER_OWNER => {
            return TurnStoreGate::Skip;
        }
        Ok(_) => {}
    }
    if !trust.is_personal_primary() {
        return TurnStoreGate::Skip;
    }
    #[cfg(not(feature = "store"))]
    {
        TurnStoreGate::Allow {}
    }
    #[cfg(feature = "store")]
    {
        evaluate_store_turn_gate(trusted, hint)
    }
}

#[cfg(feature = "store")]
fn evaluate_store_turn_gate(
    trusted: &BTreeMap<String, Value>,
    hint: PrimaryGateHint<'_>,
) -> TurnStoreGate {
    use crate::plugin::{parse_resolved_store_target, store_targets_match};
    use impromptu_core::state::{
        check_turn_store_access, parse_trusted_store_entry, parse_trusted_stores_map,
        redact_uri_passwords_in_text, trusted_stores_primary_alias, turn_store_scope_from_trusted,
        StoreAccessKind, DEFAULT_STORE_ALIAS,
    };

    let scope = match turn_store_scope_from_trusted(trusted) {
        Ok(s) => s,
        Err(e) => return TurnStoreGate::Malformed(redact_uri_passwords_in_text(&e)),
    };
    let stores_map = match parse_trusted_stores_map(Some(trusted), scope.is_some()) {
        Ok(m) => m,
        Err(e) => return TurnStoreGate::Malformed(redact_uri_passwords_in_text(&e)),
    };

    let mut router_default_alias: Option<String> = None;
    if let Some(router) = hint.router {
        match scope.as_ref() {
            Some(sc) => match router.resolve_alias_and_primary(Some(&sc.origin_alias)) {
                Err(_) => {
                    return TurnStoreGate::Malformed(format!(
                        "permission denied: unknown store '{}'",
                        redact_uri_passwords_in_text(&sc.origin_alias)
                    ));
                }
                Ok((_, false)) => return TurnStoreGate::Skip,
                Ok(_) => {}
            },
            None => {
                if let Ok((resolved_alias, is_pri)) = router.resolve_alias_and_primary(None) {
                    if !is_pri {
                        return TurnStoreGate::Skip;
                    }
                    router_default_alias = Some(resolved_alias);
                }
            }
        }
    }

    let (alias, local_ro): (&str, bool) = if let Some(map) = stores_map {
        let explicit_pri = match trusted_stores_primary_alias(map) {
            Ok(p) => p,
            Err(e) => return TurnStoreGate::Malformed(redact_uri_passwords_in_text(&e)),
        };
        let pri_alias = explicit_pri.or_else(|| map.keys().next().map(String::as_str));
        let Some(target_alias) = scope.as_ref().map(|s| s.origin_alias.as_str()).or(pri_alias)
        else {
            return TurnStoreGate::Malformed("permission denied: empty trusted stores map".into());
        };
        let Some(raw_entry) = map.get(target_alias) else {
            return TurnStoreGate::Malformed(format!(
                "permission denied: unknown store '{}'",
                redact_uri_passwords_in_text(target_alias)
            ));
        };
        let entry = match parse_trusted_store_entry(trusted, target_alias, raw_entry) {
            Ok(e) => e,
            Err(e) => return TurnStoreGate::Malformed(redact_uri_passwords_in_text(&e)),
        };
        let is_pri = entry.primary || (explicit_pri.is_none() && pri_alias == Some(target_alias));
        if !is_pri {
            return TurnStoreGate::Skip;
        }
        if let (Some(p), Some(pt)) = (entry.path.as_deref(), hint.primary_target) {
            let matches = parse_resolved_store_target(p)
                .ok()
                .is_some_and(|parsed| store_targets_match(&parsed, pt));
            if !matches {
                return TurnStoreGate::Skip;
            }
        } else if entry.path.is_none()
            && hint.has_config_attachments
            && hint
                .primary_alias
                .is_some_and(|pa| !target_alias.eq_ignore_ascii_case(pa))
        {
            return TurnStoreGate::Skip;
        }
        let router_ro = hint
            .router
            .is_some_and(|r| r.is_read_only(target_alias));
        (target_alias, hint.read_only || entry.read_only || router_ro)
    } else if let Some(router) = hint.router {
        let target_alias = match scope.as_ref() {
            Some(sc) => sc.origin_alias.as_str(),
            None => router_default_alias
                .as_deref()
                .unwrap_or(DEFAULT_STORE_ALIAS),
        };
        (target_alias, hint.read_only || router.is_read_only(target_alias))
    } else {
        if hint.config_error {
            return if scope.is_some() {
                TurnStoreGate::Skip
            } else {
                TurnStoreGate::Allow {
                    allow_store_read: false,
                    allow_store_write: false,
                }
            };
        }
        let expected = hint.primary_alias.unwrap_or(DEFAULT_STORE_ALIAS);
        if let Some(ref sc) = scope {
            if !sc.origin_alias.eq_ignore_ascii_case(expected) {
                return TurnStoreGate::Skip;
            }
        }
        (expected, hint.read_only)
    };

    if let Some(ref sc) = scope {
        let su = sc.origin_uid.trim();
        if !su.is_empty()
            && hint
                .pinned_uids
                .iter()
                .any(|(a, uid)| a.eq_ignore_ascii_case(alias) && uid != su)
        {
            return TurnStoreGate::Malformed(
                "permission denied: turn_store.origin_uid mismatches configured store_uid".into(),
            );
        }
    }

    if hint.config_error {
        return TurnStoreGate::Allow {
            allow_store_read: false,
            allow_store_write: false,
        };
    }

    let allow_store_read = check_turn_store_access(
        alias,
        scope.as_ref(),
        Some(trusted),
        local_ro,
        StoreAccessKind::Read,
    )
    .is_ok();
    let allow_store_write = check_turn_store_access(
        alias,
        scope.as_ref(),
        Some(trusted),
        local_ro,
        StoreAccessKind::Write,
    )
    .is_ok();
    TurnStoreGate::Allow {
        allow_store_read,
        allow_store_write,
    }
}

fn evaluate_inproc_turn_gate(
    inp_ctx: Option<&Context>,
    auth_ctx: Option<&Context>,
) -> TurnStoreGate {
    let base_ctx = inp_ctx.or(auth_ctx);
    let base_trusted = base_ctx.map(ContextToolExt::trusted);
    let empty = BTreeMap::new();
    let mut trusted = std::borrow::Cow::Borrowed(base_trusted.as_deref().unwrap_or(&empty));
    if !has_non_null_turn_store(&trusted) {
        let non_null_ts = |c: &Context| {
            c.trusted()
                .get(TRUSTED_TURN_STORE_KEY)
                .filter(|v| !v.is_null())
                .cloned()
        };
        if let Some(pending) = inp_ctx
            .and_then(non_null_ts)
            .or_else(|| auth_ctx.and_then(non_null_ts))
        {
            trusted
                .to_mut()
                .insert(TRUSTED_TURN_STORE_KEY.to_string(), pending);
        }
    }
    if trusted.get(TRUSTED_STORES_KEY).is_none_or(Value::is_null) {
        if let Some(stores) = auth_ctx.and_then(|c| {
            c.trusted()
                .get(TRUSTED_STORES_KEY)
                .filter(|v| !v.is_null())
                .cloned()
        }) {
            trusted
                .to_mut()
                .insert(TRUSTED_STORES_KEY.to_string(), stores);
        }
    }
    #[cfg(not(feature = "store"))]
    {
        evaluate_turn_store_gate(&trusted)
    }
    #[cfg(feature = "store")]
    {
        use crate::plugin::load_standalone_store_attachments;
        use impromptu_core::state::{PluginStoreHost, TurnStoreResolver};

        let resolver_ext = inp_ctx
            .and_then(|c| c.extensions.get::<Arc<dyn TurnStoreResolver>>())
            .or_else(|| auth_ctx.and_then(|c| c.extensions.get::<Arc<dyn TurnStoreResolver>>()));
        let host_ext = inp_ctx
            .and_then(|c| {
                c.extensions
                    .get::<Arc<dyn PluginStoreHost>>()
                    .map(|h| (h, c))
            })
            .or_else(|| {
                auth_ctx.and_then(|c| {
                    c.extensions
                        .get::<Arc<dyn PluginStoreHost>>()
                        .map(|h| (h, c))
                })
            });
        let router = if let Some(ref r) = resolver_ext {
            Some(InprocRouterHint::Resolver(r.as_ref().as_ref()))
        } else if let Some((ref h, c)) = host_ext {
            let host_ref = h.as_ref().as_ref();
            host_ref
                .has_scoped_router(c)
                .then_some(InprocRouterHint::Host {
                    host: host_ref,
                    ctx: c,
                })
        } else {
            None
        };
        let cfg_p = config_path(&trusted);
        let mut cfg_primary: Option<String> = None;
        let mut has_cfg_atts = false;
        let mut cfg_err = false;
        if router.is_none()
            && trusted.get(TRUSTED_STORES_KEY).is_none_or(Value::is_null)
            && has_non_null_turn_store(&trusted)
        {
            if let Some(ref cp) = cfg_p {
                match load_standalone_store_attachments(Some(cp), None, true) {
                    Ok(atts) => {
                        if let Some(pa) = atts.iter().find(|a| a.primary).or_else(|| atts.first()) {
                            cfg_primary = Some(pa.alias.clone());
                            has_cfg_atts = true;
                        }
                    }
                    Err(_) => cfg_err = true,
                }
            }
        }
        evaluate_turn_store_gate(
            &trusted,
            PrimaryGateHint {
                primary_alias: cfg_primary.as_deref(),
                has_config_attachments: has_cfg_atts,
                config_error: cfg_err,
                router,
                ..Default::default()
            },
        )
    }
}

/// Evaluates the Store-partition-scoped `skills` capability event (`app.start`, `turn.start`, or
/// `compaction.done`) for direct in-process callers with an explicit resolved `auth_ctx` (carrying
/// any active `trusted["turn_store"]` / `trusted["stores"]` / `StoreRouter`) and `base` snapshot.
///
/// Full turn-loop hosts execute `impromptu-skills` over `core::rpc` (`plugin::plugin_builder` /
/// `plugin::run_plugin_io_with_env`), where the host bridge resolves pre-start `turn_store` scopes
/// and applies `append_system` / `append_messages` patches.
pub async fn handle_capability_event_for_input(
    inp: &Input,
    auth_ctx: Option<&Context>,
    base: &State,
    state: &Option<StateFn>,
) -> Result<StatePatch, String> {
    let gate = evaluate_inproc_turn_gate(inp.ctx(), auth_ctx);
    match (inp.event.kind.as_str(), gate) {
        (contract::EVENT_APP_START, TurnStoreGate::Skip | TurnStoreGate::Malformed(_))
        | (
            contract::EVENT_TURN_START | contract::EVENT_COMPACTION_DONE,
            TurnStoreGate::Skip,
        )
        | (contract::EVENT_TURN_DONE, _) => return Ok(StatePatch::default()),
        (
            contract::EVENT_TURN_START | contract::EVENT_COMPACTION_DONE,
            TurnStoreGate::Malformed(err),
        ) => return Err(err),
        _ => {}
    }
    let app = overlay_state_keys(
        base,
        state,
        [
            SkillsConfigState::KEY,
            SkillsState::KEY,
            SkillsSyncState::KEY,
            STATE_SKILLS_LOADED,
            DynamicSkillPaths::KEY,
            RoleSkillBindings::KEY,
            ChannelPromptFiles::KEY,
            SkillSelection::KEY,
            SharedDecisions::KEY,
        ],
    )
    .await;
    match inp.event.kind.as_str() {
        contract::EVENT_APP_START => handle_app_start(&app, &inp.event.payload),
        contract::EVENT_TURN_START => handle_turn_start_capability_only(&app, &inp.event.payload),
        contract::EVENT_COMPACTION_DONE => handle_compaction_done(&app, &inp.event.payload),
        _ => Ok(StatePatch::default()),
    }
}

impl impromptu_core::Plugin for Skills {
    fn name(&self) -> &str {
        contract::PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let initial_cfg = self.to_config_state(None, None, None);
        if let Ok(v) = serde_json::to_value(&initial_cfg) {
            ctx_plugin_state_insert(ctx, SkillsConfigState::KEY, v);
        }
        Ok(())
    }
}
