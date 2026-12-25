//! Server-stamped Unified Blocks trust-ring derivation, `Capability::Widgets`
//! gating, and Stage-A `[[ui.blocks]]` + legacy `[[widgets]]` resolution for
//! `GET /api/mvp/plugins`, inline `#imp-mvp-plugins`, and `/plugin-assets/*`
//! (`specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`).

use super::{
    file_meta_stamp, is_racy_mtime, read_confined_file, EmbeddedPluginAssetPack, FileMetaStamp,
    MvpPluginLayoutDecl, MvpPluginOmniboxManifest, MAX_CACHED_PLUGIN_DIRS, MAX_PLUGIN_ASSET_BYTES,
};
use impromptu_core::config::{
    default_config_path, is_bundle_default_config_path, load_config_json,
    reject_legacy_plugin_config_keys, try_load_config_section,
};
use impromptu_core::plugin::{
    is_valid_plugin_ident, plugin_spec_from_manifest_toml, Capability, PluginPolicyConfig,
    PluginSpec, PluginsConfig, RESERVED_PLUGINS_TABLE_KEYS,
};
use impromptu_services::blocks::{
    adapt_legacy_widgets, filter_block_stage_a, parse_ui_blocks_toml, BlockKindDecl, BrowserTrust,
    StageAFilter, TrustRing,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Immutable server-derived plugin provenance and effective UI capability state.
/// Never self-asserted by `plugin.toml` (`specs/blocks.md` §6.1, `OD-5(A)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PluginProvenance {
    pub ring: TrustRing,
    pub trust: BrowserTrust,
    pub tainted: bool,
    pub widgets_granted: bool,
}

impl PluginProvenance {
    pub(super) const fn from_ring(ring: TrustRing, widgets_granted: bool) -> Self {
        let trust = ring.browser_trust();
        let tainted = ring.is_tainted_by_default();
        Self {
            ring,
            trust,
            tainted,
            widgets_granted,
        }
    }

    pub(super) const fn is_first_party(self) -> bool {
        matches!(self.trust, BrowserTrust::FirstParty) && self.ring.is_first_party_plugin()
    }

    /// Returns `true` when this plugin may expose non-1P Stage-A `blocks` and non-1P assets.
    pub(super) const fn allows_sandboxed_ui(self) -> bool {
        !self.is_first_party() && self.widgets_granted
    }

    /// Checks whether a plugin asset at `rel_segs` may be served (`for_frame = true` for
    /// `POST /api/frame` and `/plugin-assets/<plugin>/<sha16>/<cap>/*`, `false` for uncapped
    /// authenticated `/plugin-assets/<plugin>/<sha16>/*`).
    pub(super) fn check_asset_access(
        self,
        rel_segs: &[String],
        for_frame: bool,
    ) -> Result<(), &'static str> {
        if self.is_first_party() {
            return Ok(());
        }
        if !self.widgets_granted {
            return Err("plugin lacks effective widgets capability");
        }
        if self.tainted || self.ring == TrustRing::Ring3b {
            if for_frame {
                return Err("tainted ring3b plugin cannot mint or serve frame assets");
            }
            let leaf = rel_segs.last().map(String::as_str).unwrap_or("");
            if is_executable_plugin_asset(leaf) {
                return Err("tainted ring3b plugin cannot serve executable script assets");
            }
        }
        Ok(())
    }
}

fn is_executable_plugin_asset(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".wasm")
}

/// Per-plugin host policy flags loaded from `config.toml` (including Ring 3a `replace = true`
/// and `[[stack]]` `cmd_overridden` provenance).
#[derive(Clone, Debug, Default)]
pub(super) struct ConfigPolicySnapshot {
    policies: BTreeMap<String, PluginPolicyConfig>,
    replaced: BTreeSet<String>,
    cmd_overridden: BTreeSet<String>,
}

impl ConfigPolicySnapshot {
    pub(super) fn load(cfg_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = cfg_path else {
            return Ok(Self::default());
        };
        if !cp.exists() {
            return Ok(Self::default());
        }
        let root_val = load_config_json(cp)?;
        let Some(root_obj) = root_val.as_object() else {
            return Err(format!("invalid config in {}: expected table", cp.display()));
        };
        reject_legacy_plugin_config_keys(root_obj, Some(cp))?;

        let mut snap = Self::default();
        if let Some(plugins_obj) = root_obj.get("plugins").and_then(Value::as_object) {
            collect_policy_overrides(plugins_obj, cp, &mut snap.replaced, &mut snap.cmd_overridden)?;
        }
        let section: PluginsConfig = try_load_config_section(cp, "plugins")?;
        snap.policies = section.parse_policies()?;
        for (name, pol) in &snap.policies {
            if pol.cmd.is_some() {
                snap.cmd_overridden.insert(name.clone());
            }
        }
        if let Ok(entries) = impromptu_core::stack::parse_stack_entries(&root_val, cp.parent()) {
            if !entries.is_empty() {
                if let Ok(resolved) = impromptu_core::stack::resolve_stack(&entries, &[]) {
                    for (name, unit) in resolved.plugins {
                        if unit.provenance.cmd_overridden {
                            snap.cmd_overridden.insert(name);
                        }
                    }
                }
            }
        }
        Ok(snap)
    }

    pub(super) fn is_replaced(&self, plugin: &str) -> bool {
        self.replaced.contains(plugin)
    }

    pub(super) fn is_cmd_overridden(&self, plugin: &str) -> bool {
        self.cmd_overridden.contains(plugin)
    }

    pub(super) fn is_downgraded(&self, plugin: &str) -> bool {
        self.is_replaced(plugin) || self.is_cmd_overridden(plugin)
    }

    pub(super) fn policy_for(&self, plugin: &str, default_grant: bool) -> PluginPolicyConfig {
        self.policies
            .get(plugin)
            .cloned()
            .unwrap_or_else(|| PluginPolicyConfig {
                grant_manifest: default_grant,
                ..Default::default()
            })
    }
}

fn collect_policy_overrides(
    plugins_obj: &Map<String, Value>,
    cp: &Path,
    replaced: &mut BTreeSet<String>,
    cmd_overridden: &mut BTreeSet<String>,
) -> Result<(), String> {
    for (name, val) in plugins_obj {
        if RESERVED_PLUGINS_TABLE_KEYS.contains(&name.as_str()) {
            continue;
        }
        let Some(tbl) = val.as_object() else {
            continue;
        };
        if let Some(rep_val) = tbl.get("replace") {
            match rep_val.as_bool() {
                Some(true) => {
                    replaced.insert(name.clone());
                }
                Some(false) => {}
                None => {
                    return Err(format!(
                        "invalid [plugins.{name}].replace in {}: expected boolean",
                        cp.display()
                    ));
                }
            }
        }
        if tbl.get("cmd").is_some_and(|v| !v.is_null()) {
            cmd_overridden.insert(name.clone());
        }
    }
    Ok(())
}

#[derive(Default, Deserialize)]
struct TomlDistributionHint {
    #[serde(default)]
    distribution: Option<String>,
}

fn manifest_is_external_only(raw_toml: &str) -> bool {
    impromptu_core::config::parse_toml_str::<TomlDistributionHint>(raw_toml)
        .ok()
        .and_then(|h| h.distribution)
        .is_some_and(|d| d.trim() == "external-only")
}

fn canon_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Returns `true` when `path` (raw or canonicalized) traverses a repo-local `.impromptu/` dir.
pub(super) fn is_repo_local_dot_impromptu(path: &Path) -> bool {
    let has_seg = |p: &Path| {
        p.components()
            .any(|c| matches!(c, Component::Normal(s) if s == OsStr::new(".impromptu")))
    };
    has_seg(path)
        || std::fs::canonicalize(path)
            .ok()
            .is_some_and(|c| has_seg(&c))
}

fn has_dot_config_impromptu(path: &Path) -> bool {
    let mut prev_dot_config = false;
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            if prev_dot_config && seg == OsStr::new("impromptu") {
                return true;
            }
            prev_dot_config = seg == OsStr::new(".config");
        } else {
            prev_dot_config = false;
        }
    }
    false
}

/// Returns `true` when `plugin_dir` lives inside the operator's Ring 3a config directory.
///
/// Handles both dedicated operator config directories (`~/.config/impromptu`,
/// `$XDG_CONFIG_HOME/impromptu`, or any explicit `--config <cfg_dir>/config.toml` distinct from
/// `store_path`'s parent) and co-located `<cfg_dir>/ui/*` directories without misclassifying
/// sibling external plugin roots when a test places `store.db` and `config.toml` in one scratch dir.
pub(super) fn is_operator_config_plugin_dir(
    plugin_dir: &Path,
    cfg_path: Option<&Path>,
    store_path: &Path,
) -> bool {
    let canon_plugin = canon_or_self(plugin_dir);
    if has_dot_config_impromptu(plugin_dir) || has_dot_config_impromptu(&canon_plugin) {
        return true;
    }
    let default_cfg = default_config_path();
    let default_cfg_dir = default_cfg
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(canon_or_self);

    if let Some(cp) = cfg_path.filter(|p| !is_bundle_default_config_path(p, &[])) {
        if let Some(raw_cfg_dir) = cp.parent().filter(|d| !d.as_os_str().is_empty()) {
            let canon_cfg_dir = canon_or_self(raw_cfg_dir);
            let store_dir = store_path
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(canon_or_self);
            let is_default_dir = default_cfg_dir
                .as_ref()
                .is_some_and(|d| d == &canon_cfg_dir)
                || has_dot_config_impromptu(&canon_cfg_dir);
            let shares_store_tree = store_dir
                .as_ref()
                .is_some_and(|sd| sd.starts_with(&canon_cfg_dir));
            if is_default_dir || !shares_store_tree {
                if canon_plugin.starts_with(&canon_cfg_dir) {
                    return true;
                }
            } else if canon_plugin.starts_with(canon_cfg_dir.join("ui")) {
                return true;
            }
        }
    }
    if let Some(def_dir) = default_cfg_dir {
        if canon_plugin.starts_with(&def_dir) {
            return true;
        }
    }
    false
}

/// Normalizes one entry in `ServerConfig::builtin_plugin_roots` into `(match_dir, container_dir, exact_plugin)`.
fn normalize_builtin_root(root: &Path) -> Option<(PathBuf, PathBuf, bool)> {
    if root.as_os_str().is_empty() {
        return None;
    }
    if root.file_name() == Some(OsStr::new("plugin.toml")) {
        let pdir = canon_or_self(root.parent()?);
        let container = pdir.parent().map(Path::to_path_buf).unwrap_or_else(|| pdir.clone());
        return Some((pdir, container, true));
    }
    let canon = canon_or_self(root);
    if canon.join("plugin.toml").is_file() {
        let container = canon
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| canon.clone());
        Some((canon, container, true))
    } else {
        Some((canon.clone(), canon, false))
    }
}

/// Classifies `plugin_dir` against `builtin_roots`: returns `Some(Ring1a)` for the primary OSS
/// builtin container root, `Some(Ring1b)` for secondary distribution builtin roots, or `None` when
/// `plugin_dir` is outside `builtin_roots`.
pub(super) fn classify_builtin_root_ring(
    plugin_dir: &Path,
    builtin_roots: &[PathBuf],
) -> Option<TrustRing> {
    let normalized: Vec<(PathBuf, PathBuf, bool)> = builtin_roots
        .iter()
        .filter_map(|r| normalize_builtin_root(r))
        .collect();
    let primary_container = &normalized.first()?.1;
    let canon_plugin = canon_or_self(plugin_dir);
    for (match_dir, container, exact) in &normalized {
        let matched = if *exact {
            canon_plugin == *match_dir
        } else {
            canon_plugin.starts_with(match_dir)
        };
        if matched {
            return Some(if container == primary_container {
                TrustRing::Ring1a
            } else {
                TrustRing::Ring1b
            });
        }
    }
    None
}

/// Derives server-assigned [`TrustRing`] for an on-disk plugin directory.
pub(super) fn derive_disk_plugin_ring(
    plugin: &str,
    plugin_dir: &Path,
    record_source: &str,
    raw_toml: Option<&str>,
    has_embedded_pack: bool,
    ctx: &DiskVerifyContext<'_>,
) -> TrustRing {
    // Untrusted repo-local `.impromptu/` is unconditionally Ring 3b (never promoted).
    if is_repo_local_dot_impromptu(plugin_dir) {
        return TrustRing::Ring3b;
    }
    // A plugin marked `distribution = "external-only"` (not bundled in the default `imp` binary)
    // stays Ring 2/3a unless this host explicitly compiled it into `embedded_plugin_assets` and
    // it still passes the `builtin_roots` / `!is_replaced` / `!is_cmd_overridden` checks below.
    if !has_embedded_pack && raw_toml.is_some_and(manifest_is_external_only) {
        return if is_operator_config_plugin_dir(plugin_dir, ctx.cfg_path, ctx.store_path) {
            TrustRing::Ring3a
        } else {
            TrustRing::Ring2
        };
    }

    let builtin_ring = classify_builtin_root_ring(plugin_dir, ctx.builtin_roots).or_else(|| {
        // When `builtin_roots` is unset (embedded-pack-only host with `[plugins].paths` pointing
        // at workspace source dirs), preserve `Ring1a` strictly when not from external
        // `plugin_roots`, not inside the operator's Ring 3a config dir, and not downgraded.
        (ctx.builtin_roots.is_empty()
            && has_embedded_pack
            && record_source != "root"
            && !is_operator_config_plugin_dir(plugin_dir, ctx.cfg_path, ctx.store_path))
        .then_some(TrustRing::Ring1a)
    });

    if let Some(ring1) = builtin_ring {
        if ctx.cfg_snap.is_replaced(plugin) {
            return TrustRing::Ring3a;
        }
        if ctx.cfg_snap.is_cmd_overridden(plugin) {
            return TrustRing::Ring2;
        }
        return if has_embedded_pack {
            TrustRing::Ring1a
        } else {
            ring1
        };
    }

    if is_operator_config_plugin_dir(plugin_dir, ctx.cfg_path, ctx.store_path) {
        TrustRing::Ring3a
    } else {
        TrustRing::Ring2
    }
}

/// Derives server-assigned [`PluginProvenance`] for a compile-time embedded plugin pack
/// (accepting an optional fallback `plugin.toml` for builtin packs like `speech2text` that embed
/// compiled UI assets only while loading their manifest from `builtin_roots` / builtin registry).
pub(super) fn derive_embedded_provenance(
    pack: &EmbeddedPluginAssetPack,
    fallback_toml: Option<&str>,
    cfg_snap: &ConfigPolicySnapshot,
) -> PluginProvenance {
    let ring = if cfg_snap.is_replaced(pack.plugin) {
        TrustRing::Ring3a
    } else if cfg_snap.is_cmd_overridden(pack.plugin) {
        TrustRing::Ring2
    } else {
        TrustRing::Ring1a
    };
    let default_grant = ring.is_first_party_plugin();
    let policy = cfg_snap.policy_for(pack.plugin, default_grant);
    let widgets_granted = embedded_pack_raw_toml(pack)
        .or(fallback_toml)
        .and_then(|raw| {
            plugin_spec_from_manifest_toml(pack.plugin, raw, PathBuf::new(), &policy).ok()
        })
        .map(|spec| spec.allowed.allows(Capability::Widgets))
        .unwrap_or_else(|| {
            policy
                .allow
                .as_ref()
                .is_some_and(|list| list.iter().any(|c| c.trim() == "widgets"))
        });
    PluginProvenance::from_ring(ring, widgets_granted)
}

pub(super) fn embedded_pack_raw_toml(pack: &EmbeddedPluginAssetPack) -> Option<&str> {
    pack.assets
        .iter()
        .find(|(k, _)| *k == "plugin.toml")
        .and_then(|(_, b)| std::str::from_utf8(b).ok())
}

/// Resolves and verifies an on-disk `plugin.toml` alongside its server-stamped [`PluginProvenance`].
pub(super) struct VerifiedDiskPlugin {
    pub provenance: PluginProvenance,
    pub spec: PluginSpec,
    pub raw_toml: String,
    pub manifest_stamp: FileMetaStamp,
}

pub(super) struct DiskVerifyContext<'a> {
    pub builtin_roots: &'a [PathBuf],
    pub cfg_path: Option<&'a Path>,
    pub store_path: &'a Path,
    pub disabled: &'a BTreeSet<String>,
    pub cfg_snap: &'a ConfigPolicySnapshot,
}

#[derive(Default, Deserialize)]
struct TomlDeclaredWidgets {
    #[serde(default)]
    widgets: Vec<impromptu_core::plugin::WidgetDecl>,
}

/// Drops targetless `<slug>.view` entries synthesized by `core`'s colocated pane scan from
/// `widgets/<slug>.view.json` when a plugin also declares `[[widgets]]`, so declarative
/// `imp.view@1` specs (projected separately by the Views catalog) never poison
/// `adapt_legacy_widgets` while explicit invalid `[[widgets]]` entries stay rejected.
fn strip_colocated_view_spec_stubs(
    plugin_dir: &Path,
    raw_toml: &str,
    widgets: &mut Vec<impromptu_core::plugin::WidgetDecl>,
) {
    if !widgets.iter().any(|w| !w.has_target() && w.kind.ends_with(".view")) {
        return;
    }
    let declared: BTreeSet<String> =
        match impromptu_core::config::parse_toml_str::<TomlDeclaredWidgets>(raw_toml) {
            Ok(parsed) => parsed
                .widgets
                .into_iter()
                .map(|w| w.kind.trim().to_string())
                .collect(),
            Err(_) => return,
        };
    let widgets_dir = plugin_dir.join("widgets");
    widgets.retain(|w| {
        if w.has_target() || declared.contains(w.kind.trim()) {
            return true;
        }
        let Some(stem) = w.kind.strip_suffix(".view") else {
            return true;
        };
        if stem.is_empty() || stem.contains(['/', '\\', '\0']) {
            return true;
        }
        std::fs::symlink_metadata(widgets_dir.join(format!("{stem}.view.json"))).is_err()
    });
}

pub(super) fn verify_disk_plugin_dir(
    plugin_dir: &Path,
    plugin: &str,
    record_source: &str,
    has_embedded_pack: bool,
    ctx: &DiskVerifyContext<'_>,
) -> Option<VerifiedDiskPlugin> {
    if ctx.disabled.contains(plugin) || !is_valid_plugin_ident(plugin) {
        return None;
    }
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return None;
    }
    let manifest_path = plugin_dir.join("plugin.toml");
    let meta = std::fs::symlink_metadata(&manifest_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let manifest_stamp = file_meta_stamp(&meta);
    let bytes = read_confined_file(plugin_dir, &["plugin.toml"], MAX_PLUGIN_ASSET_BYTES)?;
    let raw_toml = String::from_utf8(bytes).ok()?;
    let fallback_name = plugin_dir
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(plugin);
    let (declared, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        fallback_name,
        plugin_dir,
        &raw_toml,
        None,
    )
    .ok()?;
    if declared.name != plugin || ctx.disabled.contains(&declared.name) {
        return None;
    }

    let ring = derive_disk_plugin_ring(
        plugin,
        plugin_dir,
        record_source,
        Some(&raw_toml),
        has_embedded_pack,
        ctx,
    );
    let default_grant = ring.is_first_party_plugin();
    let policy = ctx.cfg_snap.policy_for(plugin, default_grant);
    let mut spec =
        plugin_spec_from_manifest_toml(plugin, &raw_toml, plugin_dir.to_path_buf(), &policy)
            .ok()?;
    if spec.name != plugin || ctx.disabled.contains(&spec.name) {
        return None;
    }
    strip_colocated_view_spec_stubs(plugin_dir, &raw_toml, &mut spec.widgets);
    let manifest_cmd_overridden = impromptu_core::plugin::lookup_builtin_plugin(plugin)
        .is_some_and(|entry| !spec.cmd.is_empty() && !entry.matches_cmd(&spec.cmd));
    let effective_ring =
        if (spec.cmd_overridden || manifest_cmd_overridden) && ring.is_first_party_plugin() {
            TrustRing::Ring2
        } else {
            ring
        };
    let widgets_granted = if effective_ring != ring {
        let downgraded_pol = ctx.cfg_snap.policy_for(plugin, false);
        plugin_spec_from_manifest_toml(
            plugin,
            &raw_toml,
            plugin_dir.to_path_buf(),
            &downgraded_pol,
        )
        .ok()?
        .allowed
        .allows(Capability::Widgets)
    } else {
        spec.allowed.allows(Capability::Widgets)
    };
    Some(VerifiedDiskPlugin {
        provenance: PluginProvenance::from_ring(effective_ring, widgets_granted),
        spec,
        raw_toml,
        manifest_stamp,
    })
}

/// Returns `true` when `overlay.root.is_some()` should isolate an embedded plugin from un-staged
/// on-disk `[plugins].paths` entries (never isolating an explicit operator `replace = true` or
/// `cmd` override, nor shadowing an explicit Ring 3a/3b override directory).
pub(super) fn should_isolate_embedded_from_disk(
    overlay_active: bool,
    has_embedded_pack: bool,
    plugin: &str,
    plugin_dir: Option<&Path>,
    cfg_path: Option<&Path>,
    store_path: &Path,
    cfg_snap: &ConfigPolicySnapshot,
) -> bool {
    if !overlay_active || !has_embedded_pack || cfg_snap.is_downgraded(plugin) {
        return false;
    }
    if let Some(dir) = plugin_dir {
        if is_repo_local_dot_impromptu(dir)
            || is_operator_config_plugin_dir(dir, cfg_path, store_path)
        {
            return false;
        }
    }
    true
}

/// Complete parsed manifest metadata for one MVP plugin (`[ui.omnibox]`, `[[ui.layouts]]`,
/// G1-filtered `[[ui.pages]]`, and Stage-A-filtered `[[ui.blocks]]` + adapted legacy `[[widgets]]`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MvpPluginManifestMeta {
    pub omnibox: MvpPluginOmniboxManifest,
    pub layouts: Vec<MvpPluginLayoutDecl>,
    pub pages: Vec<crate::mvp_pages::MvpPluginPageDecl>,
    pub blocks: Vec<BlockKindDecl>,
    pub shortcuts: Vec<crate::mvp_shortcuts::MvpPluginShortcutDecl>,
    pub command_doors: BTreeMap<String, crate::mvp_shortcuts::ShortcutDoor>,
}

/// Parses and Stage-A-filters `[[ui.blocks]]` plus legacy `[[widgets]]` under server-assigned
/// `provenance`, enforcing `Capability::Widgets` on all non-1P plugins (and legacy `[[widgets]]`).
pub(super) fn parse_stage_a_blocks_logged(
    plugin: &str,
    source: &str,
    raw_toml: &str,
    legacy_widgets: &[impromptu_core::plugin::WidgetDecl],
    provenance: PluginProvenance,
) -> Vec<BlockKindDecl> {
    if !provenance.ring.allows_domain_blocks() {
        return Vec::new();
    }
    if !provenance.is_first_party() && !provenance.widgets_granted {
        return Vec::new();
    }

    let filter = StageAFilter::for_ring(provenance.ring);
    let mut out = Vec::new();
    let mut seen_kinds = BTreeSet::new();

    match parse_ui_blocks_toml(plugin, raw_toml, provenance.ring) {
        Ok(decls) => {
            for decl in &decls {
                let had_reps = !decl.representations.is_empty();
                let filtered = filter_block_stage_a(decl, &filter);
                // Drop blocks whose declared representations were all stripped by Stage-A
                // (e.g. a non-1P `imp.module@1`-only block or a Ring 3b `imp.frame@1`-only block),
                // while preserving intentionally headless method-only blocks (`had_reps == false`).
                if had_reps && filtered.representations.is_empty() {
                    continue;
                }
                if seen_kinds.insert(filtered.kind.clone()) {
                    out.push(filtered);
                }
            }
        }
        Err(errs) => {
            let summary = errs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            eprintln!(
                "[impromptu-ui] warning: rejecting invalid [[ui.blocks]] in {source}: {summary}"
            );
        }
    }

    if !legacy_widgets.is_empty() && provenance.widgets_granted {
        match adapt_legacy_widgets(plugin, legacy_widgets, provenance.ring) {
            Ok(adapted) => {
                for decl in adapted {
                    if decl.representations.is_empty() {
                        continue;
                    }
                    if seen_kinds.insert(decl.kind.clone()) {
                        out.push(decl);
                    }
                }
            }
            Err(errs) => {
                let summary = errs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                eprintln!(
                    "[impromptu-ui] warning: rejecting invalid legacy [[widgets]] in {source}: {summary}"
                );
            }
        }
    }

    out
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct MetaCacheKey {
    source_key: String,
    ring: TrustRing,
    widgets_granted: bool,
}

#[derive(Clone)]
struct CachedManifestMeta {
    stamp: FileMetaStamp,
    meta: MvpPluginManifestMeta,
}

fn manifest_meta_cache() -> &'static Mutex<HashMap<MetaCacheKey, CachedManifestMeta>> {
    static CACHE: OnceLock<Mutex<HashMap<MetaCacheKey, CachedManifestMeta>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn cached_disk_manifest_meta(
    plugin: &str,
    plugin_dir: &Path,
    verified: &VerifiedDiskPlugin,
) -> MvpPluginManifestMeta {
    let manifest_path = plugin_dir.join("plugin.toml");
    let key = MetaCacheKey {
        source_key: format!("disk:{plugin}:{}", manifest_path.display()),
        ring: verified.provenance.ring,
        widgets_granted: verified.provenance.widgets_granted,
    };
    if !is_racy_mtime(verified.manifest_stamp) {
        if let Ok(guard) = manifest_meta_cache().lock() {
            if let Some(hit) = guard.get(&key) {
                if hit.stamp == verified.manifest_stamp {
                    return hit.meta.clone();
                }
            }
        }
    }
    let source = manifest_path.display().to_string();
    let meta = build_manifest_meta(
        plugin,
        &source,
        &verified.raw_toml,
        &verified.spec.widgets,
        verified.provenance,
    );
    if let Ok(mut guard) = manifest_meta_cache().lock() {
        if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(
            key,
            CachedManifestMeta {
                stamp: verified.manifest_stamp,
                meta: meta.clone(),
            },
        );
    }
    meta
}

pub(super) fn cached_embedded_manifest_meta(
    pack: &EmbeddedPluginAssetPack,
    fallback_toml: Option<&str>,
    provenance: PluginProvenance,
) -> MvpPluginManifestMeta {
    let pack_toml = embedded_pack_raw_toml(pack);
    let fallback_tag = if pack_toml.is_none() {
        fallback_toml.map(manifest_sha16).unwrap_or_default()
    } else {
        String::new()
    };
    let key = MetaCacheKey {
        source_key: format!(
            "embedded:{}:{:x}:{}:{fallback_tag}",
            pack.plugin,
            pack.assets.as_ptr() as usize,
            pack.assets.len()
        ),
        ring: provenance.ring,
        widgets_granted: provenance.widgets_granted,
    };
    let stamp: FileMetaStamp = (pack.assets.len() as u64, 1, pack.assets.as_ptr() as u64);
    if let Ok(guard) = manifest_meta_cache().lock() {
        if let Some(hit) = guard.get(&key) {
            if hit.stamp == stamp {
                return hit.meta.clone();
            }
        }
    }
    let has_raw_pack_toml = pack.assets.iter().any(|(k, _)| *k == "plugin.toml");
    let resolved_raw = if has_raw_pack_toml {
        if pack_toml.is_none() {
            eprintln!(
                "[impromptu-ui] warning: non-UTF8 embedded plugin.toml for {}",
                pack.plugin
            );
        }
        pack_toml
    } else {
        fallback_toml
    };
    let meta = match resolved_raw {
        Some(raw) => {
            let source = format!("embedded:{}/plugin.toml", pack.plugin);
            let legacy_widgets = impromptu_core::plugin::parse_plugin_manifest_str(
                pack.plugin,
                Path::new(""),
                raw,
                None,
            )
            .map(|(s, _)| s.widgets)
            .unwrap_or_default();
            build_manifest_meta(pack.plugin, &source, raw, &legacy_widgets, provenance)
        }
        None => MvpPluginManifestMeta::default(),
    };
    if let Ok(mut guard) = manifest_meta_cache().lock() {
        if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, CachedManifestMeta { stamp, meta: meta.clone() });
    }
    meta
}

/// Parses an overlay plugin directory's `plugin.toml` while enforcing the underlying plugin's
/// immutable `base_provenance` (an overlay can NEVER promote a non-1P plugin to `first-party`).
pub(super) fn resolve_overlay_manifest_meta(
    overlay_dir: &Path,
    plugin: &str,
    base_provenance: PluginProvenance,
    disabled: &BTreeSet<String>,
    fallback: Option<MvpPluginManifestMeta>,
) -> Option<MvpPluginManifestMeta> {
    if disabled.contains(plugin) {
        return None;
    }
    let manifest_path = overlay_dir.join("plugin.toml");
    match std::fs::symlink_metadata(&manifest_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            let bytes = read_confined_file(overlay_dir, &["plugin.toml"], MAX_PLUGIN_ASSET_BYTES)?;
            let raw = String::from_utf8(bytes).ok()?;
            let fallback_name = overlay_dir
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or(plugin);
            let (mut declared, _) = impromptu_core::plugin::parse_plugin_manifest_str(
                fallback_name,
                overlay_dir,
                &raw,
                None,
            )
            .ok()?;
            if declared.name != plugin || disabled.contains(&declared.name) {
                return None;
            }
            strip_colocated_view_spec_stubs(overlay_dir, &raw, &mut declared.widgets);
            let source = manifest_path.display().to_string();
            Some(build_manifest_meta(
                plugin,
                &source,
                &raw,
                &declared.widgets,
                base_provenance,
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fallback.map(|meta| sanitize_meta_for_provenance(plugin, "overlay-fallback", meta, base_provenance))
        }
        Err(_) => None,
    }
}

fn build_manifest_meta(
    plugin: &str,
    source: &str,
    raw_toml: &str,
    legacy_widgets: &[impromptu_core::plugin::WidgetDecl],
    provenance: PluginProvenance,
) -> MvpPluginManifestMeta {
    let parsed = super::parse_mvp_plugin_toml_meta_logged(plugin, source, raw_toml);
    let blocks = parse_stage_a_blocks_logged(plugin, source, raw_toml, legacy_widgets, provenance);
    sanitize_meta_for_provenance(
        plugin,
        source,
        MvpPluginManifestMeta {
            omnibox: parsed.omnibox,
            layouts: parsed.layouts,
            pages: parsed.pages,
            blocks,
            shortcuts: parsed.shortcuts,
            command_doors: parsed.command_doors,
        },
        provenance,
    )
}

fn sanitize_meta_for_provenance(
    plugin: &str,
    source: &str,
    mut meta: MvpPluginManifestMeta,
    provenance: PluginProvenance,
) -> MvpPluginManifestMeta {
    let declarative_only = provenance.tainted || provenance.ring == TrustRing::Ring3b;
    let mut warnings = Vec::new();
    meta.pages = crate::mvp_pages::filter_pages_for_provenance(
        plugin,
        source,
        meta.pages,
        provenance.is_first_party(),
        provenance.widgets_granted,
        declarative_only,
        &mut warnings,
    );
    crate::mvp_pages::stamp_page_aux_provenance(
        &mut meta.pages,
        &meta.blocks,
        provenance.is_first_party() && !declarative_only,
        declarative_only,
    );
    meta.shortcuts = crate::mvp_shortcuts::filter_shortcuts_for_provenance(
        &crate::mvp_shortcuts::ShortcutProvenance {
            plugin,
            source,
            first_party: provenance.is_first_party(),
            widgets_granted: provenance.widgets_granted,
            declarative_only,
            pages: &meta.pages,
            blocks: &meta.blocks,
        },
        meta.shortcuts,
        &mut warnings,
    );
    for w in warnings {
        eprintln!("{w}");
    }
    if !provenance.is_first_party() {
        meta.layouts.clear();
        if declarative_only || !provenance.widgets_granted {
            meta.omnibox = MvpPluginOmniboxManifest::default();
        }
    }
    meta
}

/// Deterministic 16-hex SHA-256 stamp for a declarative-only plugin without an on-disk asset tree.
pub(super) fn manifest_sha16(raw_toml: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-plugin-manifest-v1\0");
    h.update(raw_toml.as_bytes());
    hex::encode(&h.finalize()[..8])
}

/// Deduplicates `blocks[].kind` across enabled plugins, guaranteeing first-party plugins always
/// win ownership over sandboxed plugins (and deterministic lexical order within each tier).
pub(super) fn deduplicate_bundle_block_kinds(bundles: &mut [super::MvpPluginBundle]) {
    let mut seen = BTreeSet::new();
    for pass_first_party in [true, false] {
        for bundle in bundles.iter_mut() {
            if bundle.is_first_party() != pass_first_party {
                continue;
            }
            bundle.blocks.retain(|b| {
                if seen.insert(b.kind.clone()) {
                    true
                } else {
                    eprintln!(
                        "[impromptu-ui] warning: dropping duplicate [[ui.blocks]] kind '{}' from plugin '{}'",
                        b.kind, bundle.name
                    );
                    false
                }
            });
        }
    }
}
