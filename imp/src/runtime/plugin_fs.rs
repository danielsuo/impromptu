//! Host plugin manifest filesystem loaders and discovery (`specs/packages.md` §§2.1, 7.3
//! `W4.1a`).
//!
//! Backed by [`super::fs_io`], [`super::stack`], and pure [`impromptu_core::pkg::runtime`] /
//! `impromptu_core::plugin` manifest and validation types, with zero imports of legacy
//! `core` child/config/watch/stack or discovery modules. Calls to
//! `impromptu_core::plugin::exec` and `resolve_bare_plugin_exe` remain until `W4.1b` moves
//! `plugin/{exec,peer,prepare,reload,supervisor}` into `imp/src/runtime/`.

use super::fs_io::{
    fold_lex_path, load_config_json, merge_config_overlay, resolve_config_path, resolve_path,
    try_load_config, try_load_config_section,
};
pub use super::stack::{EmbeddedBaseManifest, ResolvedStack, StackEntry, StackProvenance};
use super::stack::{
    dedup_pane_decls, discover_colocated_panes, discover_colocated_themes,
    discover_colocated_windows, resolve_bootstrap_stack, resolve_stack, STACK_ENV_VAR,
};
use impromptu_core::pkg::runtime::{
    manifest_declares_store_scope, parse_config_str, parse_toml_str,
    reject_legacy_plugin_config_keys,
};
use impromptu_core::plugin::exec::{apply_host_and_config, is_store_backend_plugin};
use impromptu_core::plugin::inproc::lookup_builtin_plugin;
use impromptu_core::plugin::lifecycle::{HostContext, RESERVED_PLUGINS_TABLE_KEYS};
use impromptu_core::plugin::manifest::{
    is_plugin_name_enabled_in_config, is_spec_enabled_in_config, validate_manifest_groups,
    validate_manifest_tables, CmdField, PluginManifest,
};
use impromptu_core::plugin::supervisor::resolve_bare_plugin_exe;
use impromptu_core::plugin::validate::{
    resolve_layout_descriptor_with, resolve_theme_descriptor_with, resolve_widget_descriptor_with,
    theme_decl_from_path, validate_callback_decl, validate_manifest_commands,
    validate_manifest_objects, validate_manifest_setup, validate_plugin_name,
};
use impromptu_core::plugin::{
    validate_rpc_version, CallbackDecl, CapabilitySet, LayoutDecl, LayoutDescriptor, LayoutItem,
    PluginPolicyConfig, PluginSpec, PluginsConfig, SkillDecl, SkillItem, ThemeDecl,
    ThemeDescriptor, ThemeItem, ThemeMode, WidgetDecl, WidgetDescriptor, CORE_PLUGIN_RPC_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct ManifestSeedHints {
    default_enabled: Option<bool>,
}

fn parse_plugin_manifest_with_dir(
    root_dir: PathBuf,
    raw_name_fallback: &str,
    manifest: PluginManifest,
    default_enabled_hint: Option<bool>,
    policies: &BTreeMap<String, PluginPolicyConfig>,
    scan_colocated: bool,
    default_grant_manifest: bool,
) -> Result<(PluginSpec, bool), String> {
    let raw_name = manifest.name.as_deref().unwrap_or(raw_name_fallback);
    let name = validate_plugin_name(raw_name)?;
    let policy = policies.get(&name).cloned().unwrap_or_else(|| PluginPolicyConfig {
        grant_manifest: default_grant_manifest,
        ..Default::default()
    });
    let spec =
        plugin_spec_from_manifest_with_colocated(&name, manifest, root_dir, &policy, scan_colocated)?;
    let config_enabled = policy.enabled.unwrap_or_else(|| default_enabled_hint.unwrap_or(true));
    Ok((spec, config_enabled))
}

pub fn plugin_spec_from_manifest(
    name: &str,
    manifest: PluginManifest,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
) -> Result<PluginSpec, String> {
    plugin_spec_from_manifest_with_colocated(name, manifest, root_dir, policy, false)
}


struct EffectiveManifestPolicy {
    allowed: CapabilitySet,
    allow_in_subagent: bool,
    emit_allow: Vec<String>,
    tables_allow: Vec<String>,
    read_tables: Vec<String>,
    write_tables: Vec<String>,
}

fn resolve_manifest_policy(
    manifest: &PluginManifest,
    policy: &PluginPolicyConfig,
) -> Result<EffectiveManifestPolicy, String> {
    let mc = &manifest.capabilities;
    let effective_allow: Vec<&str> = match &policy.allow {
        Some(explicit) => explicit.iter().map(String::as_str).collect(),
        None if policy.grant_manifest => mc.allow.iter().map(String::as_str).collect(),
        None => Vec::new(),
    };
    let effective_emit_allow = match &policy.emit_allow {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.emit_allow.clone(),
        None => Vec::new(),
    };
    let effective_tables_allow = match &policy.tables_allow {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.tables_allow.clone(),
        None => Vec::new(),
    };
    let effective_read_tables = match &policy.read_tables {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.read_tables.clone(),
        None => Vec::new(),
    };
    let effective_write_tables = match &policy.write_tables {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.write_tables.clone(),
        None => Vec::new(),
    };
    let allow_in_subagent =
        policy.allow_in_subagent.unwrap_or(policy.grant_manifest && mc.allow_in_subagent);
    Ok(EffectiveManifestPolicy {
        allowed: CapabilitySet::from_strings(effective_allow)?,
        allow_in_subagent,
        emit_allow: effective_emit_allow,
        tables_allow: effective_tables_allow,
        read_tables: effective_read_tables,
        write_tables: effective_write_tables,
    })
}

fn parse_manifest_scope(name: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "agent" => Ok("agent".to_string()),
            "store" => Ok("store".to_string()),
            other => Err(format!(
                "invalid scope '{other}' in plugin '{name}' (expected 'agent' or 'store')"
            )),
        })
        .transpose()
}

fn plugin_spec_from_manifest_with_colocated(
    name: &str,
    manifest: PluginManifest,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
    scan_colocated: bool,
) -> Result<PluginSpec, String> {
    let name = validate_plugin_name(name)?;
    let eff = resolve_manifest_policy(&manifest, policy)?;
    let (cmd, cmd_overridden) = if let Some(ref override_cmd) = policy.cmd {
        let v = override_cmd.clone().into_vec();
        if v.is_empty() {
            return Err(format!("invalid [plugins.{name}].cmd: must not be empty"));
        }
        (v, true)
    } else {
        let mut cmd = manifest.cmd.map(CmdField::into_vec).unwrap_or_default();
        cmd.extend(manifest.args);
        (cmd, false)
    };
    let cwd = match manifest.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(rel) => fold_lex_path(Path::new(rel), Some(&root_dir))?,
        None => root_dir.clone(),
    };
    let mut env = manifest.env;
    env.extend(policy.env.clone());
    let mut callbacks = manifest.callbacks;
    callbacks.extend(manifest.events);
    for cb in &callbacks {
        validate_callback_decl(cb)?;
    }

    let (skill_paths, skills) = if scan_colocated || !manifest.skills.is_empty() {
        collect_manifest_skills(&root_dir, manifest.skills)?
    } else {
        (Vec::new(), Vec::new())
    };
    let widgets = if scan_colocated || !manifest.widgets.is_empty() {
        collect_manifest_widgets(&root_dir, manifest.widgets)?
    } else {
        Vec::new()
    };
    let layouts = if scan_colocated || !manifest.layouts.is_empty() {
        collect_manifest_layouts(&root_dir, manifest.layouts)?
    } else {
        Vec::new()
    };
    let themes = if scan_colocated || !manifest.themes.is_empty() {
        collect_manifest_themes(&name, &root_dir, manifest.themes)?
    } else {
        Vec::new()
    };
    let rpc_version = manifest.rpc_version.unwrap_or(CORE_PLUGIN_RPC_VERSION);
    validate_rpc_version(&name, rpc_version)?;
    for (contract, ver) in &manifest.contracts {
        if *ver != CORE_PLUGIN_RPC_VERSION {
            return Err(format!(
                "plugin '{name}' contract '{contract}' requires rpc_version={ver}, but host provides rpc_version={CORE_PLUGIN_RPC_VERSION}"
            ));
        }
    }
    let (tables, table_access) = validate_manifest_tables(&name, manifest.tables)?;
    validate_manifest_commands(&name, &manifest.commands)?;
    validate_manifest_objects(&name, &manifest.objects)?;
    if let Some(ref setup) = manifest.setup {
        validate_manifest_setup(&name, setup, &cmd, &env)?;
    }
    let scope = parse_manifest_scope(&name, manifest.scope.as_deref())?;

    let groups = validate_manifest_groups(&name, &manifest.groups)?;
    let eff_scope = if scope.as_deref() == Some("store") { "store" } else { "agent" };
    for g in &groups {
        if g.effective_scope(scope.as_deref()) == eff_scope {
            for cb in &g.callbacks {
                if !callbacks
                    .iter()
                    .any(|e| e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command)
                {
                    callbacks.push(cb.clone());
                }
            }
        }
    }

    Ok(PluginSpec {
        name,
        version: manifest.version,
        description: manifest.description,
        scope,
        kind: manifest.kind,
        default_enabled: manifest.default_enabled,
        pinned: manifest.pinned,
        rpc_version,
        contracts: manifest.contracts,
        root_dir,
        cmd,
        cmd_overridden,
        cwd,
        env,
        handshake: manifest.handshake,
        handshake_timeout_ms: manifest.handshake_timeout_ms,
        allowed: eff.allowed,
        allow_in_subagent: eff.allow_in_subagent,
        emit_allow: eff.emit_allow,
        requires: manifest.requires,
        emit_schemes: manifest
            .emit_schemes
            .into_iter()
            .map(|s| s.trim().trim_end_matches("://").to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        isolated_edge_kinds: manifest
            .isolated_edge_kinds
            .into_iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .collect(),
        consumes: manifest.consumes,
        emits: manifest.emits,
        lifecycle_emits: manifest.lifecycle_emits,
        event_schemas: manifest.event_schemas,
        state_keys: manifest.state_keys,
        tables_allow: eff.tables_allow,
        read_tables: eff.read_tables,
        write_tables: eff.write_tables,
        tools: manifest.tools,
        callbacks,
        skill_paths,
        skills,
        widgets,
        commands: manifest.commands,
        objects: manifest.objects,
        layouts,
        themes,
        tables,
        table_access,
        models: manifest.models,
        groups,
        group_configs: BTreeMap::new(),
        group_config_error: None,
        host: HostContext::default(),
        config: serde_json::Value::Null,
        has_background_source: false,
        setup: manifest.setup,
        scoped_secrets: Vec::new(),
        config_schema: manifest.config_schema,
    })
}

pub fn plugin_spec_from_manifest_toml(
    name: &str,
    raw_toml: &str,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
) -> Result<PluginSpec, String> {
    let manifest: PluginManifest = parse_toml_str(raw_toml)?;
    plugin_spec_from_manifest(name, manifest, root_dir, policy)
}

pub fn policy_for_plugin(
    cfg_path: Option<&Path>,
    name: &str,
) -> Result<PluginPolicyConfig, String> {
    Ok(load_policies_from_config(cfg_path)?.remove(name).unwrap_or_default())
}

pub fn parse_plugin_manifest_str(
    name_fallback: &str,
    root_dir: &Path,
    raw_toml: &str,
    policy: Option<&PluginPolicyConfig>,
) -> Result<(PluginSpec, bool), String> {
    let val = parse_config_str(Some("toml"), raw_toml)?;
    let manifest: PluginManifest =
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid plugin manifest: {e}"))?;
    let hints: ManifestSeedHints =
        serde_json::from_value(val).map_err(|e| format!("invalid plugin hints: {e}"))?;
    let mut policies = BTreeMap::new();
    if let Some(p) = policy {
        let key = manifest.name.as_deref().unwrap_or(name_fallback);
        if let Ok(name) = validate_plugin_name(key) {
            policies.insert(name, p.clone());
        }
    }
    parse_plugin_manifest_with_dir(
        root_dir.to_path_buf(),
        name_fallback,
        manifest,
        hints.default_enabled,
        &policies,
        false,
        false,
    )
}

fn parse_plugin_manifest_entry(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<(PluginSpec, bool), String> {
    parse_plugin_manifest_entry_with_default_grant(entry_path, policies, false)
}

fn parse_plugin_manifest_entry_with_default_grant(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
    default_grant_manifest: bool,
) -> Result<(PluginSpec, bool), String> {
    let (root_dir, manifest_path) = if entry_path.is_dir() {
        (entry_path.to_path_buf(), entry_path.join("plugin.toml"))
    } else {
        if entry_path.file_name().and_then(|s| s.to_str()) != Some("plugin.toml") {
            return Err(format!(
                "plugin path '{}' must be a directory or plugin.toml file",
                entry_path.display()
            ));
        }
        let dir = entry_path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        (dir, entry_path.to_path_buf())
    };
    if !manifest_path.is_file() {
        return Err(format!("missing plugin manifest: {}", manifest_path.display()));
    }
    let manifest: PluginManifest = try_load_config(&manifest_path)?;
    let hints: ManifestSeedHints = try_load_config(&manifest_path)?;
    let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin").to_string();
    parse_plugin_manifest_with_dir(
        root_dir,
        &dir_name,
        manifest,
        hints.default_enabled,
        policies,
        true,
        default_grant_manifest,
    )
}


fn load_single_manifest(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Option<PluginSpec>, String> {
    let (spec, enabled) = parse_plugin_manifest_entry(entry_path, policies)?;
    Ok(enabled.then_some(spec))
}

pub fn load_policies_from_config(
    cfg_path: Option<&Path>,
) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    load_policies_from_config_with_overlay(cfg_path, None)
}

pub fn load_policies_from_config_with_overlay(
    cfg_path: Option<&Path>,
    overlay_cfg_path: Option<&Path>,
) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    let base_cfg = resolve_config_path(cfg_path).filter(|p| p.exists());
    let overlay_cfg = overlay_cfg_path
        .filter(|p| p.exists() && base_cfg.as_deref() != Some(*p));
    if overlay_cfg.is_none() {
        let Some(cfg) = base_cfg else {
            return Ok(BTreeMap::new());
        };
        let root_val = load_config_json(&cfg)?;
        if let Some(root_obj) = root_val.as_object() {
            reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
        }
        let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
        return section.parse_policies();
    }
    let mut merged = serde_json::Value::Object(serde_json::Map::new());
    if let Some(ref cfg) = base_cfg {
        let v = load_config_json(cfg)?;
        if let Some(obj) = v.as_object() {
            reject_legacy_plugin_config_keys(obj, Some(cfg))?;
        }
        merge_config_overlay(&mut merged, v);
    }
    if let Some(ov) = overlay_cfg {
        let v = load_config_json(ov)?;
        if let Some(obj) = v.as_object() {
            reject_legacy_plugin_config_keys(obj, Some(ov))?;
        }
        merge_config_overlay(&mut merged, v);
    }
    let section: PluginsConfig = match merged.as_object().and_then(|o| o.get("plugins")) {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] config section: {e}"))?,
        None => PluginsConfig::default(),
    };
    section.parse_policies()
}

pub fn validate_and_load_plugin_path(
    raw_path: &str,
    cfg_path: Option<&Path>,
) -> Result<PluginSpec, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("plugin path must be a non-empty valid path".into());
    }
    let cfg_resolved = resolve_config_path(cfg_path);
    let cfg_dir = cfg_resolved.as_deref().and_then(Path::parent);
    let candidate =
        resolve_entry_path(trimmed, cfg_dir).ok_or_else(|| format!("invalid path '{trimmed}'"))?;
    let folded = fold_lex_path(&candidate, None)?;
    let canon = std::fs::canonicalize(&folded)
        .map_err(|e| format!("plugin path '{}' is not accessible: {e}", folded.display()))?;
    let policies = load_policies_from_config(cfg_path)?;
    let (spec, _) = parse_plugin_manifest_entry(&canon, &policies)?;
    for w in &spec.widgets {
        resolve_widget_descriptor(&spec.name, &spec.root_dir, w)?;
    }
    for l in &spec.layouts {
        resolve_layout_descriptor(&spec.name, &spec.root_dir, l)?;
    }
    Ok(spec)
}

pub fn load_spec_from_path(path: &Path, cfg_path: Option<&Path>) -> Result<PluginSpec, String> {
    load_spec_from_path_with_default_grant(path, cfg_path, false)
}

pub fn load_spec_from_path_with_overlay(
    path: &Path,
    cfg_path: Option<&Path>,
    overlay_cfg_path: Option<&Path>,
    default_grant_manifest: bool,
) -> Result<PluginSpec, String> {
    let policies = load_policies_from_config_with_overlay(cfg_path, overlay_cfg_path)?;
    let (spec, _) =
        parse_plugin_manifest_entry_with_default_grant(path, &policies, default_grant_manifest)?;
    Ok(spec)
}

pub fn load_spec_from_path_with_default_grant(
    path: &Path,
    cfg_path: Option<&Path>,
    default_grant_manifest: bool,
) -> Result<PluginSpec, String> {
    let policies = load_policies_from_config(cfg_path)?;
    let (spec, _) =
        parse_plugin_manifest_entry_with_default_grant(path, &policies, default_grant_manifest)?;
    Ok(spec)
}

pub fn load_specs_from_paths(
    paths: &[PathBuf],
    cfg_path: Option<&Path>,
) -> Result<Vec<PluginSpec>, String> {
    let (specs, issues) = load_specs_from_paths_tolerant(paths, cfg_path);
    if let Some(first) = issues.into_iter().next() {
        return Err(first.message);
    }
    Ok(specs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDiscoveryIssue {
    pub code: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct PluginDiscoveryReport {
    pub plugins: Vec<(PluginSpec, bool, String)>,
    pub issues: Vec<PluginDiscoveryIssue>,
    pub warnings: Vec<String>,
}

pub fn load_specs_from_paths_tolerant(
    paths: &[PathBuf],
    cfg_path: Option<&Path>,
) -> (Vec<PluginSpec>, Vec<PluginDiscoveryIssue>) {
    let mut issues = Vec::new();
    let policies = match load_policies_from_config(cfg_path) {
        Ok(p) => p,
        Err(e) => {
            issues.push(PluginDiscoveryIssue {
                code: "plugins_config_invalid".into(),
                path: cfg_path.map(Path::to_path_buf),
                message: e,
            });
            BTreeMap::new()
        }
    };
    let mut specs = Vec::new();
    let mut seen = BTreeSet::new();
    for p in paths {
        let manifest_ok = if p.is_dir() {
            p.join("plugin.toml").is_file()
        } else {
            p.is_file()
        };
        if !manifest_ok {
            issues.push(PluginDiscoveryIssue {
                code: "plugin_manifest_missing".into(),
                path: Some(p.clone()),
                message: format!("missing plugin manifest under '{}'", p.display()),
            });
            continue;
        }
        match parse_plugin_manifest_entry(p, &policies) {
            Ok((spec, _)) => {
                if seen.insert(spec.name.clone()) {
                    specs.push(spec);
                }
            }
            Err(e) => {
                issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_invalid".into(),
                    path: Some(p.clone()),
                    message: e,
                });
            }
        }
    }
    (specs, issues)
}

pub fn resolve_widget_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &WidgetDecl,
) -> Result<WidgetDescriptor, String> {
    resolve_widget_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

pub fn resolve_layout_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &LayoutDecl,
) -> Result<LayoutDescriptor, String> {
    resolve_layout_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

pub fn resolve_theme_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &ThemeDecl,
) -> Result<ThemeDescriptor, String> {
    resolve_theme_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

fn resolve_entry_path(raw: &str, cfg_dir: Option<&Path>) -> Option<PathBuf> {
    let p = resolve_path(raw)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            let joined = base.join(&p);
            if joined.exists() {
                return Some(joined);
            }
        }
    }
    Some(p)
}

fn discover_colocated_skills(root_dir: &Path) -> Vec<PathBuf> {
    let skills_dir = root_dir.join("skills");
    if !skills_dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&skills_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let sm = p.join("SKILL.md");
            if p.is_dir() && sm.is_file() {
                if let Ok(folded) = fold_lex_path(&sm, Some(root_dir)) {
                    out.push(folded);
                }
            }
        }
    }
    out.sort();
    out
}

fn collect_manifest_widgets(
    root_dir: &Path,
    items: Vec<WidgetDecl>,
) -> Result<Vec<WidgetDecl>, String> {
    let primary = items.into_iter().map(|w| {
        let abs = w
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| fold_lex_path(Path::new(raw), Some(root_dir)).ok());
        (w, abs)
    });
    let secondary = discover_colocated_panes(root_dir, fold_lex_path)?;
    Ok(dedup_pane_decls(primary, secondary))
}

fn collect_manifest_skills(
    root_dir: &Path,
    items: Vec<SkillItem>,
) -> Result<(Vec<PathBuf>, Vec<SkillDecl>), String> {
    if root_dir.as_os_str().is_empty() {
        // Embedded manifests without an on-disk plugin directory have no root to resolve
        // relative skill paths against (and must not scan the caller's CWD `./skills`).
        let skills = items
            .into_iter()
            .filter_map(|item| match item {
                SkillItem::Decl(s)
                    if s.path.as_deref().map(str::trim).is_none_or(str::is_empty) =>
                {
                    Some(s)
                }
                _ => None,
            })
            .collect();
        return Ok((Vec::new(), skills));
    }
    let mut skill_paths = Vec::new();
    let mut seen_skill_paths = BTreeSet::new();
    let mut skills = Vec::new();
    for item in items {
        match item {
            SkillItem::Path(raw) => {
                let p = fold_lex_path(Path::new(raw.trim()), Some(root_dir))?;
                if seen_skill_paths.insert(p.clone()) {
                    skill_paths.push(p);
                }
            }
            SkillItem::Decl(mut s) => {
                if let Some(p) = s.path.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                    let abs = fold_lex_path(Path::new(p), Some(root_dir))?;
                    seen_skill_paths.insert(abs.clone());
                    s.path = Some(abs.display().to_string());
                }
                skills.push(s);
            }
        }
    }
    for p in discover_colocated_skills(root_dir) {
        if seen_skill_paths.insert(p.clone()) {
            skill_paths.push(p);
        }
    }
    Ok((skill_paths, skills))
}

fn collect_manifest_layouts(
    root_dir: &Path,
    items: Vec<LayoutItem>,
) -> Result<Vec<LayoutDecl>, String> {
    let mut layouts = Vec::new();
    let mut seen_layouts = BTreeSet::new();
    let mut seen_layout_paths = BTreeSet::new();
    for item in items {
        let decl = match item {
            LayoutItem::Path(raw) => {
                let p = Path::new(raw.trim());
                let nm = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("layout")
                    .to_string();
                LayoutDecl {
                    name: nm,
                    path: raw,
                }
            }
            LayoutItem::Decl(d) => d,
        };
        if seen_layouts.insert(decl.name.clone()) {
            if let Ok(abs) = fold_lex_path(Path::new(decl.path.trim()), Some(root_dir)) {
                seen_layout_paths.insert(abs);
            }
            layouts.push(decl);
        }
    }
    for (name, rel_path, abs_path) in discover_colocated_windows(root_dir, fold_lex_path) {
        if !seen_layout_paths.contains(&abs_path) && seen_layouts.insert(name.clone()) {
            seen_layout_paths.insert(abs_path);
            layouts.push(LayoutDecl {
                name,
                path: rel_path,
            });
        }
    }
    Ok(layouts)
}

fn collect_manifest_themes(
    plugin: &str,
    root_dir: &Path,
    items: Vec<ThemeItem>,
) -> Result<Vec<ThemeDecl>, String> {
    let mut themes = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    for item in items {
        let decl = match item {
            ThemeItem::Path(raw) => theme_decl_from_path(raw),
            ThemeItem::Decl(d) => d,
        };
        // Validate id + lexical confinement + .css extension eagerly on manifest load.
        let desc = resolve_theme_descriptor(plugin, root_dir, &decl)?;
        if seen_ids.insert(decl.id.clone()) {
            seen_paths.insert(PathBuf::from(desc.entry));
            themes.push(decl);
        }
    }
    for (id, rel_path, abs_path) in discover_colocated_themes(root_dir, fold_lex_path) {
        if !seen_paths.contains(&abs_path) && seen_ids.insert(id.clone()) {
            let decl = ThemeDecl {
                id,
                title: None,
                description: None,
                entry: rel_path,
                mode: ThemeMode::Both,
            };
            if resolve_theme_descriptor(plugin, root_dir, &decl).is_ok() {
                seen_paths.insert(abs_path);
                themes.push(decl);
            }
        }
    }
    Ok(themes)
}

pub fn discover_config_and_root_plugins_tolerant(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> PluginDiscoveryReport {
    discover_config_root_and_builtin_plugins_tolerant(cfg_path, roots, &[])
}


fn collect_config_plugins(
    cfg_path: Option<&Path>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
    seen_roots: &mut BTreeSet<PathBuf>,
) -> (BTreeMap<String, PluginPolicyConfig>, Option<PathBuf>) {
    let mut cfg_policies = BTreeMap::new();
    let mut cfg_resolved: Option<PathBuf> = None;
    if let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) {
        cfg_resolved = Some(cfg.clone());
        let legacy_err = load_config_json(&cfg)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .and_then(|obj| reject_legacy_plugin_config_keys(&obj, Some(&cfg)).err());
        if let Some(e) = legacy_err {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugins_config_invalid".into(),
                path: Some(cfg),
                message: e,
            });
            return (cfg_policies, cfg_resolved);
        }
        match try_load_config_section::<PluginsConfig>(&cfg, "plugins")
            .and_then(|section| section.parse_policies().map(|p| (section.paths, p)))
        {
            Ok((paths, policies)) => {
                cfg_policies = policies;
                let cfg_dir = cfg.parent();
                for raw in &paths {
                    let Some(p) = resolve_entry_path(raw, cfg_dir) else {
                        report.issues.push(PluginDiscoveryIssue {
                            code: "plugin_path_invalid".into(),
                            path: Some(cfg.clone()),
                            message: format!("invalid plugin path '{raw}'"),
                        });
                        continue;
                    };
                    match parse_plugin_manifest_entry(&p, &cfg_policies) {
                        Ok((spec, enabled)) => {
                            if !seen_names.insert(spec.name.clone()) {
                                report.issues.push(PluginDiscoveryIssue {
                                    code: "duplicate_plugin_name".into(),
                                    path: Some(p),
                                    message: format!("duplicate plugin name '{}'", spec.name),
                                });
                                continue;
                            }
                            let canon = std::fs::canonicalize(&spec.root_dir)
                                .unwrap_or_else(|_| spec.root_dir.clone());
                            seen_roots.insert(canon);
                            report.plugins.push((spec, enabled, "config".to_string()));
                        }
                        Err(e) => {
                            report.issues.push(PluginDiscoveryIssue {
                                code: "plugin_manifest_invalid".into(),
                                path: Some(p),
                                message: e,
                            });
                        }
                    }
                }
            }
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugins_config_invalid".into(),
                    path: Some(cfg),
                    message: e,
                });
            }
        }
    }
    (cfg_policies, cfg_resolved)
}

fn collect_root_and_builtin_plugins(
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    cfg_policies: &BTreeMap<String, PluginPolicyConfig>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
    seen_roots: &mut BTreeSet<PathBuf>,
) {
    for (root_list, source_label, is_builtin) in [
        (roots, "root", false),
        (builtin_roots, "builtin", true),
    ] {
        for root in root_list {
            let manifest_ok = if root.is_dir() {
                root.join("plugin.toml").is_file()
            } else {
                root.is_file()
            };
            if !manifest_ok {
                continue;
            }
            match parse_plugin_manifest_entry_with_default_grant(root, cfg_policies, is_builtin) {
                Ok((spec, mut enabled)) => {
                    let canon = std::fs::canonicalize(&spec.root_dir)
                        .unwrap_or_else(|_| spec.root_dir.clone());
                    if seen_names.contains(&spec.name) || seen_roots.contains(&canon) {
                        continue;
                    }
                    if is_builtin {
                        enabled = cfg_policies
                            .get(&spec.name)
                            .and_then(|p| p.enabled)
                            .unwrap_or(true);
                    }
                    seen_names.insert(spec.name.clone());
                    seen_roots.insert(canon);
                    report.plugins.push((spec, enabled, source_label.to_string()));
                }
                Err(e) => {
                    report.issues.push(PluginDiscoveryIssue {
                        code: "plugin_manifest_invalid".into(),
                        path: Some(root.clone()),
                        message: e,
                    });
                }
            }
        }
    }
}

fn apply_host_config_to_plugins(cfg: &Path, report: &mut PluginDiscoveryReport) {
    let root_obj = load_config_json(cfg)
        .ok()
        .and_then(|v| v.as_object().cloned());
    for (spec, enabled, _) in &mut report.plugins {
        let host = HostContext {
            config_path: Some(cfg.to_path_buf()),
            cwd: std::env::current_dir().ok(),
            ..spec.host.clone()
        };
        apply_host_and_config(
            std::slice::from_mut(spec),
            &host,
            &BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugin_group_config_invalid".into(),
                path: Some(cfg.to_path_buf()),
                message: err,
            });
        } else {
            *enabled = is_spec_enabled_in_config(
                spec,
                root_obj.as_ref(),
                host.role.as_deref(),
                None,
            );
        }
    }
}

fn collect_enabled_builtin_registry_plugins(
    cfg_policies: &BTreeMap<String, PluginPolicyConfig>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
) {
    for (name, policy) in cfg_policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        match plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy) {
            Ok(spec) => {
                seen_names.insert(spec.name.clone());
                report.plugins.push((spec, true, "builtin".to_string()));
            }
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_invalid".into(),
                    path: None,
                    message: e,
                });
            }
        }
    }
}

pub fn discover_config_root_and_builtin_plugins_tolerant(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
) -> PluginDiscoveryReport {
    let mut report = PluginDiscoveryReport::default();
    let mut seen_names = BTreeSet::new();
    let mut seen_roots = BTreeSet::new();
    let (cfg_policies, cfg_resolved) =
        collect_config_plugins(cfg_path, &mut report, &mut seen_names, &mut seen_roots);
    collect_root_and_builtin_plugins(
        roots,
        builtin_roots,
        &cfg_policies,
        &mut report,
        &mut seen_names,
        &mut seen_roots,
    );
    collect_enabled_builtin_registry_plugins(&cfg_policies, &mut report, &mut seen_names);
    if let Some(ref cfg) = cfg_resolved {
        apply_host_config_to_plugins(cfg, &mut report);
    }
    report
}

pub fn discover_config_and_root_plugins(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> Result<Vec<(PluginSpec, bool, String)>, String> {
    let report = discover_config_and_root_plugins_tolerant(cfg_path, roots);
    if let Some(first) = report.issues.into_iter().next() {
        return Err(first.message);
    }
    Ok(report.plugins)
}

pub fn plugin_roots_from_config(cfg_path: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    Ok(load_plugins_from_config(cfg_path)?
        .into_iter()
        .map(|s| s.root_dir)
        .filter(|r| !r.as_os_str().is_empty())
        .collect())
}

fn load_scoped_plugins_with_disabled(
    cfg_path: Option<&Path>,
    store_scope: bool,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok((Vec::new(), BTreeSet::new()));
    };
    let root_val = load_config_json(&cfg)?;
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(&cfg))?;
    }
    let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
    let policies = section.parse_policies()?;
    let mut disabled = collect_disabled_group_names(root_obj, if store_scope { "store" } else { "agent" });
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.clone()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut push_spec = |mut spec: PluginSpec, seen: &mut BTreeSet<String>| -> Result<(), String> {
        if store_scope {
            if !spec.is_store_oop_eligible()
                || is_store_backend_plugin(&spec.name)
            {
                return Ok(());
            }
            normalize_store_scope_spec(&mut spec);
        } else if !spec.is_agent_oop_eligible() {
            return Ok(());
        }
        apply_host_and_config(
            std::slice::from_mut(&mut spec),
            &host,
            &BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            return Err(err);
        }
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            disabled.insert(spec.name.clone());
            return Ok(());
        }
        disabled.remove(&spec.name);
        if !seen.insert(spec.name.clone()) {
            return Err(if store_scope {
                format!("duplicate store plugin name '{}'", spec.name)
            } else {
                format!("duplicate plugin name '{}'", spec.name)
            });
        }
        out.push(spec);
        Ok(())
    };
    for raw in &section.paths {
        let Some(p) = resolve_entry_path(raw, cfg_dir) else {
            continue;
        };
        if store_scope {
            let manifest_path = if p.is_dir() { p.join("plugin.toml") } else { p.clone() };
            let Ok(raw_toml) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            if !manifest_declares_store_scope(&raw_toml) {
                continue;
            }
        }
        let (spec, _) = parse_plugin_manifest_entry(&p, &policies)?;
        push_spec(spec, &mut seen_names)?;
    }
    for (name, policy) in &policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        if store_scope && !manifest_declares_store_scope(manifest_toml) {
            continue;
        }
        let spec = plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy)?;
        push_spec(spec, &mut seen_names)?;
    }
    Ok((out, disabled))
}

pub fn load_plugins_with_disabled(
    cfg_path: Option<&Path>,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    load_scoped_plugins_with_disabled(cfg_path, false)
}

/// Collects group/plugin names disabled in `root` for `scope` (`"agent"` or `"store"`), honoring
/// `[<name>].enabled` (Agent scope only), `[plugins].disabled`, and `[plugins.<name>]`.
pub fn collect_disabled_group_names(
    root: Option<&serde_json::Map<String, serde_json::Value>>,
    scope: &str,
) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    let Some(root) = root else {
        return candidates;
    };
    if let Some(t) = root.get("plugins").and_then(serde_json::Value::as_object) {
        if let Some(arr) = t.get("disabled").and_then(serde_json::Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    candidates.insert(s.to_string());
                }
            }
        }
        for k in t.keys() {
            if !RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                candidates.insert(k.clone());
            }
        }
    }
    if !scope.eq_ignore_ascii_case("store") {
        for (k, v) in root {
            if !matches!(k.as_str(), "plugins" | "store" | "stores" | "roles")
                && v.get("enabled").and_then(serde_json::Value::as_bool) == Some(false)
            {
                candidates.insert(k.clone());
            }
        }
    }
    candidates
        .into_iter()
        .filter(|name| {
            !is_plugin_name_enabled_in_config(
                Some(root),
                scope,
                name,
                true,
                None,
                None,
            )
        })
        .collect()
}

pub fn load_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    Ok(load_plugins_with_disabled(cfg_path)?.0)
}

pub fn normalize_store_scope_spec(spec: &mut PluginSpec) {
    if spec.is_store_scope() {
        return;
    }
    let orig_scope = spec.scope.clone();
    for g in &mut spec.groups {
        if g.scope.is_none() {
            g.scope = Some(g.effective_scope(orig_scope.as_deref()).to_string());
        }
    }
    spec.scope = Some("store".to_string());
    let store_cbs: Vec<CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) == "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    let non_store_cbs: Vec<CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) != "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    spec.callbacks.retain(|cb| {
        let in_non_store = non_store_cbs.iter().any(|n| {
            n.pattern == cb.pattern && n.mode == cb.mode && n.command == cb.command
        });
        let in_store = store_cbs.iter().any(|s| {
            s.pattern == cb.pattern && s.mode == cb.mode && s.command == cb.command
        });
        !in_non_store || in_store
    });
    for cb in store_cbs {
        if !spec.callbacks.iter().any(|e| {
            e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command
        }) {
            spec.callbacks.push(cb);
        }
    }
}

pub fn load_store_plugins_with_disabled(
    cfg_path: Option<&Path>,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    load_scoped_plugins_with_disabled(cfg_path, true)
}

pub fn load_store_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    Ok(load_store_plugins_with_disabled(cfg_path)?.0)
}

pub fn parse_plugins_from_roots_with_policies(
    roots: &[PathBuf],
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Vec<PluginSpec>, String> {
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    for root in roots {
        let manifest_ok = if root.is_dir() {
            root.join("plugin.toml").is_file()
        } else {
            root.is_file()
        };
        if !manifest_ok {
            continue;
        }
        let (spec, _) = parse_plugin_manifest_entry(root, policies)?;
        if seen_names.insert(spec.name.clone()) {
            out.push(spec);
        }
    }
    Ok(out)
}

pub fn load_plugins_from_roots_with_policies(
    roots: &[PathBuf],
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Vec<PluginSpec>, String> {
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    for root in roots {
        let manifest_ok = if root.is_dir() {
            root.join("plugin.toml").is_file()
        } else {
            root.is_file()
        };
        if !manifest_ok {
            continue;
        }
        if let Some(spec) = load_single_manifest(root, policies)? {
            if seen_names.insert(spec.name.clone()) {
                out.push(spec);
            }
        }
    }
    Ok(out)
}

pub fn load_plugins_from_roots(roots: &[PathBuf]) -> Result<Vec<PluginSpec>, String> {
    load_plugins_from_roots_with_policies(roots, &BTreeMap::new())
}

/// Extracts a `plugin_name -> StackProvenance` map from a resolved `[[stack]]`.
pub fn stack_provenance_map(
    resolved: &ResolvedStack,
) -> BTreeMap<String, StackProvenance> {
    resolved
        .plugins
        .iter()
        .map(|(name, unit)| (name.clone(), unit.provenance.clone()))
        .collect()
}

/// Resolves bootstrap `[[stack]]` entries (CLI > `IMPROMPTU_STACK` > `cfg_path` > defaults)
/// and returns provenance metadata for every resolved plugin unit.
pub fn load_stack_provenance_from_config(
    cfg_path: Option<&Path>,
    cli_selector: Option<&str>,
    defaults: &[StackEntry],
) -> Result<BTreeMap<String, StackProvenance>, String> {
    let env_selector = std::env::var(STACK_ENV_VAR).ok();
    let entries = resolve_bootstrap_stack(
        cli_selector,
        env_selector.as_deref(),
        resolve_config_path(cfg_path).as_deref(),
        defaults,
    )?;
    let resolved = resolve_stack(&entries, &[])?;
    Ok(stack_provenance_map(&resolved))
}

/// Resolves an ordered `[[stack]]` into a [`ResolvedStack`] and a
/// [`PluginDiscoveryReport`], preserving `[plugins.<name>]` policy config from `cfg_path`.
pub fn discover_stack_plugins_tolerant(
    entries: &[StackEntry],
    embedded_base: &[EmbeddedBaseManifest],
    cfg_path: Option<&Path>,
) -> Result<(ResolvedStack, PluginDiscoveryReport), String> {
    let resolved = resolve_stack(entries, embedded_base)?;
    let mut report = PluginDiscoveryReport::default();
    for d in &resolved.diagnostics {
        report.warnings.push(d.message.clone());
    }
    let policies: BTreeMap<String, PluginPolicyConfig> = match resolve_config_path(cfg_path)
        .filter(|p| p.is_file())
    {
        Some(p) => match try_load_config_section::<PluginsConfig>(&p, "plugins")
            .and_then(|s| s.parse_policies())
        {
            Ok(parsed) => parsed,
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugins_config_invalid".into(),
                    path: Some(p),
                    message: e,
                });
                BTreeMap::new()
            }
        },
        None => BTreeMap::new(),
    };

    for (name, unit) in &resolved.plugins {
        let policy = policies.get(name).cloned().unwrap_or_default();
        let Some(ref manifest_path) = unit.manifest_path else {
            if let Some(emb) = embedded_base.iter().find(|e| e.name == *name) {
                let root = unit.path.clone().unwrap_or_default();
                match plugin_spec_from_manifest_toml(name, emb.manifest_toml, root, &policy) {
                    Ok(spec) => {
                        report.plugins.push((
                            spec,
                            unit.enabled,
                            unit.provenance.winning_label.clone(),
                        ));
                    }
                    Err(e) => report.issues.push(PluginDiscoveryIssue {
                        code: "plugin_manifest_invalid".into(),
                        path: None,
                        message: e,
                    }),
                }
            }
            continue;
        };
        let raw = match std::fs::read_to_string(manifest_path) {
            Ok(s) => s,
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_unreadable".into(),
                    path: Some(manifest_path.clone()),
                    message: format!("failed to read '{}': {e}", manifest_path.display()),
                });
                continue;
            }
        };
        let root_dir = unit.path.clone().unwrap_or_default();
        match plugin_spec_from_manifest_toml(name, &raw, root_dir, &policy) {
            Ok(spec) => {
                report
                    .plugins
                    .push((spec, unit.enabled, unit.provenance.winning_label.clone()));
            }
            Err(e) => report.issues.push(PluginDiscoveryIssue {
                code: "plugin_manifest_invalid".into(),
                path: Some(manifest_path.clone()),
                message: e,
            }),
        }
    }
    Ok((resolved, report))
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn is_named_manifest_dir(dir: &Path, plugin_name: &str) -> bool {
    let manifest_path = dir.join("plugin.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return false;
    };
    parse_config_str(Some("toml"), &raw)
        .ok()
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).ok())
        .is_some_and(|m| m.name.as_deref() == Some(plugin_name))
}

fn find_in_test_srcdir(file_name: &str, parent_filter: Option<&str>) -> Option<PathBuf> {
    let td = std::env::var_os("TEST_SRCDIR")?;
    let mut stack = vec![PathBuf::from(td)];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) != Some(file_name) {
                continue;
            }
            if let Some(par) = parent_filter {
                if p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()) != Some(par) {
                    continue;
                }
            }
            return Some(absolutize_path(p));
        }
    }
    None
}

/// Locates a built-in OOP plugin executable from an explicit env var, Cargo test bin env, or `core::plugin` resolver.
pub fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}

/// Locates `packages/<plugin_name>/` manifest directory from `CARGO_MANIFEST_DIR`, cwd, or `TEST_SRCDIR`.
pub fn find_builtin_plugin_dir(plugin_name: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    find_builtin_plugin_dir_in(plugin_name, manifest_dir.as_deref(), cwd.as_deref())
}

/// Locates `packages/<plugin_name>/` manifest directory using explicit `manifest_dir` and `cwd` hints.
pub fn find_builtin_plugin_dir_in(
    plugin_name: &str,
    manifest_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let sub = format!("packages/{plugin_name}");
    for base in [manifest_dir, cwd].into_iter().flatten() {
        if is_named_manifest_dir(base, plugin_name) {
            return Some(absolutize_path(base.to_path_buf()));
        }
        for anc in base.ancestors().take(3) {
            let cand = anc.join(&sub);
            if is_named_manifest_dir(&cand, plugin_name) {
                return Some(absolutize_path(cand));
            }
        }
    }
    find_in_test_srcdir("plugin.toml", Some(plugin_name))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| is_named_manifest_dir(d, plugin_name))
}
