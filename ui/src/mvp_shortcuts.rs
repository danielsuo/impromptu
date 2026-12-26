//! UI-side `[[ui.shortcuts]]` provenance filtering, deterministic cross-plugin
//! collision resolution, and `[ui.shortcuts.plugins.<name>]` Settings catalog,
//! sparse-patch normalization, validation, and legacy read-projection helpers
//! (`specs/keyboard-shortcuts.md`).

use crate::api_settings::deep_merge_json_value;
use crate::asset_pack::MvpPluginBundle;
use crate::mvp_pages::MvpPluginPageDecl;
use crate::shortcuts::{ShortcutsConfig, SHORTCUT_PRESETS, SHORTCUT_SCHEMA_KEYS};
use crate::{EmbeddedPluginAssetPack, ServerConfig};
use impromptu_core::plugin::{
    collect_disabled_group_names, is_spec_enabled_in_config, is_valid_plugin_ident,
    parse_plugin_manifest_str, PluginSpec,
};
use impromptu_core::redact::REDACTED;
use impromptu_services::blocks::{BlockKindDecl, TrustRing};
use impromptu_services::settings::{
    join_setting_path, split_setting_path, ConfigProvenance, ProvenanceLayerKind, SettingOwner,
    SettingsCatalog, SettingsSnapshot,
};
use impromptu_services::settings_patch::{SettingDiagnostic, SettingsPatchOp};
pub(crate) use impromptu_services::shortcuts::{
    extract_ui_command_doors, parse_plugin_shortcuts_isolated, record_strictest_door,
    MvpPluginShortcutDecl, ShortcutDoor,
};
#[cfg(test)]
pub(crate) use impromptu_services::shortcuts::parse_plugin_shortcuts_checked;
use impromptu_services::shortcuts::{
    canonical_to_legacy_command, map_legacy_command, migrate_legacy_shortcuts,
    override_matches_default, parse_shortcut_override, plugin_precedence_key,
    plugin_shortcut_table_schema, resolve_plugin_shortcut_sets, shortcut_plugin_path, validate_owned_command_id,
    validate_plugin_shortcut_overrides, when_entails_own_scope, KeymapPresetId, PluginShortcutSet, ShortcutOverride,
    ShortcutOverrideValidationInput, DEFAULT_CHORD_TIMEOUT_MS, MAX_CHORD_TIMEOUT_MS,
    MIN_CHORD_TIMEOUT_MS,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(crate) const PLUGIN_SHORTCUTS_SECTION: &str = "ui.shortcuts.plugins";

/// Server-derived trust-ring context for filtering one plugin's `[[ui.shortcuts]]`.
pub(crate) struct ShortcutProvenance<'a> {
    pub plugin: &'a str,
    pub source: &'a str,
    pub first_party: bool,
    pub widgets_granted: bool,
    pub declarative_only: bool,
    pub pages: &'a [MvpPluginPageDecl],
    pub blocks: &'a [BlockKindDecl],
}

/// Enforces server-derived trust-ring gating on parsed `[[ui.shortcuts]]`:
/// - `Ring3b` / tainted (`declarative_only`): all shortcuts stripped fail-closed.
/// - First-party (`Ring1a` / `Ring1b`): full global and scoped shortcuts permitted.
/// - Non-first-party (`Ring2` / `Ring3a`): requires effective `Capability::Widgets` and a
///   declared `when` that logically entails the plugin's own surviving `view.id` or `pane.kind`.
pub(crate) fn filter_shortcuts_for_provenance(
    prov: &ShortcutProvenance<'_>,
    shortcuts: Vec<MvpPluginShortcutDecl>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginShortcutDecl> {
    if shortcuts.is_empty() {
        return shortcuts;
    }
    if prov.declarative_only {
        for sc in &shortcuts {
            warnings.push(format!(
                "[impromptu-ui] warning: plugin '{}' [[ui.shortcuts]] command '{}' in {} ignored: shortcuts are disallowed for tainted ring3b plugins",
                prov.plugin, sc.command, prov.source
            ));
        }
        return Vec::new();
    }
    if prov.first_party {
        return shortcuts;
    }
    if !prov.widgets_granted {
        return Vec::new();
    }
    let own_pages: BTreeSet<String> = prov.pages.iter().map(|p| p.id.clone()).collect();
    let own_blocks: BTreeSet<String> = prov.blocks.iter().map(|b| b.kind.clone()).collect();
    let mut out = Vec::with_capacity(shortcuts.len());
    for sc in shortcuts {
        if when_entails_own_scope(sc.declared_when(), &own_pages, &own_blocks) {
            out.push(sc);
        } else {
            warnings.push(format!(
                "[impromptu-ui] warning: plugin '{}' [[ui.shortcuts]] command '{}' in {} ignored: non-first-party shortcuts must scope 'when' to an owned view.id or pane.kind",
                prov.plugin, sc.command, prov.source
            ));
        }
    }
    out
}

/// Re-checks trust-ring `when` entailment against each bundle's surviving `pages` and `blocks`
/// (after `bind_pages_to_tree`, `deduplicate_bundle_block_kinds`, and `resolve_mvp_plugin_pages`),
/// then deterministically resolves intra- and cross-plugin `[[ui.shortcuts]]` default collisions
/// (`workbench` > first-party > ascending lexical plugin name > declaration order).
pub(crate) fn resolve_mvp_plugin_shortcuts(bundles: &mut [MvpPluginBundle]) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut sets = Vec::with_capacity(bundles.len());
    for bundle in bundles.iter_mut() {
        let declarative_only = bundle.is_tainted() || bundle.trust_ring() == TrustRing::Ring3b;
        let raw = std::mem::take(&mut bundle.shortcuts);
        let filtered = filter_shortcuts_for_provenance(
            &ShortcutProvenance {
                plugin: &bundle.name,
                source: "plugin.toml",
                first_party: bundle.is_first_party(),
                widgets_granted: bundle.widgets_granted(),
                declarative_only,
                pages: &bundle.pages,
                blocks: &bundle.blocks,
            },
            raw,
            &mut warnings,
        );
        sets.push(PluginShortcutSet {
            plugin: bundle.name.clone(),
            first_party: bundle.is_first_party(),
            shortcuts: filtered,
        });
    }
    for diag in resolve_plugin_shortcut_sets(&mut sets) {
        let loser = diag.plugin.as_deref().unwrap_or("");
        let chord = diag.chord.as_deref().unwrap_or("");
        let cmd = diag.command.as_deref().unwrap_or("");
        let winner = diag.existing_plugin.as_deref().unwrap_or("");
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{loser}' [[ui.shortcuts]] chord '{chord}' for '{cmd}' ignored (owned by '{winner}'): {}",
            diag.code.as_str()
        ));
    }
    for (bundle, set) in bundles.iter_mut().zip(sets) {
        bundle.shortcuts = set.shortcuts;
    }
    warnings
}

/// Registers the core `[ui.shortcuts]` and `[ui.shortcuts.plugins]` sections in `SettingsCatalog`.
pub(crate) fn register_shortcut_sections(catalog: &mut SettingsCatalog) {
    let sc_defaults =
        serde_json::to_value(ShortcutsConfig::default()).unwrap_or_else(|_| json!({}));
    let mut sc_props = Map::new();
    sc_props.insert(
        "preset".to_string(),
        json!({
            "type": "string",
            "enum": SHORTCUT_PRESETS,
            "default": sc_defaults.get("preset").and_then(Value::as_str).unwrap_or("minimal"),
            "title": "Shortcut preset",
            "description": "Default keymap preset (`minimal` binds `Mod+1..9` nav view slots, `Mod+Shift+f` Feedback, `Mod+Shift+p` Omnibox palette, and `Mod+p` Omnibox input).",
            "x-reload": "hot"
        }),
    );
    sc_props.insert(
        "chord_timeout_ms".to_string(),
        json!({
            "anyOf": [
                { "type": "integer", "minimum": MIN_CHORD_TIMEOUT_MS, "maximum": MAX_CHORD_TIMEOUT_MS },
                { "type": "string", "enum": ["none"] }
            ],
            "default": DEFAULT_CHORD_TIMEOUT_MS,
            "title": "Chord timeout (ms)",
            "description": "Multi-stroke shortcut prefix timeout in milliseconds (100-15000), or \"none\" for unlimited timing.",
            "x-control": "integer",
            "x-reload": "hot",
            "x-advanced": true
        }),
    );
    sc_props.insert(
        "bindings".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "default": {},
            "title": "Shortcut bindings",
            "description": "Command-to-chord map (e.g. `\"workbench.view.settings\" = \"Mod+,\"`, `\"layout.switch_view_1\" = \"Alt+1\"`, `\"layout.switch_view\" = \"\"` to unbind all view slots; empty string disables a binding).",
            "x-reload": "hot"
        }),
    );
    for &(key, fallback_default, desc) in SHORTCUT_SCHEMA_KEYS {
        let def = sc_defaults
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback_default);
        sc_props.insert(
            key.to_string(),
            json!({
                "type": "string",
                "default": def,
                "description": desc,
                "x-control": "chord",
                "x-reload": "hot"
            }),
        );
    }
    sc_props.insert(
        "custom".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "default": {},
            "title": "Custom shortcuts",
            "description": "Custom command-to-chord bindings (empty string disables a binding).",
            "x-reload": "hot",
            "x-advanced": true
        }),
    );
    catalog.add_section_schema(
        SettingOwner::core("ui.shortcuts"),
        "ui.shortcuts",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "ui.shortcuts",
            "x-category": "appearance",
            "x-title": "Keyboard Shortcuts",
            "x-description": "Global keyboard chords (`Mod` maps to Cmd on macOS and Ctrl elsewhere; empty string unbinds).",
            "x-order": 20,
            "properties": sc_props
        }),
    );
    catalog.add_section_schema(
        SettingOwner::core(PLUGIN_SHORTCUTS_SECTION),
        PLUGIN_SHORTCUTS_SECTION,
        None,
        None,
        &json!({
            "type": "object",
            "x-section": PLUGIN_SHORTCUTS_SECTION,
            "x-category": "appearance",
            "x-title": "Plugin Shortcuts",
            "x-description": "Per-plugin sparse keyboard shortcut overrides keyed by owning plugin (`[ui.shortcuts.plugins.<name>]`).",
            "x-order": 21,
            "properties": {}
        }),
    );
}

/// Mounts one `SettingOwner::plugin`-owned `RecordMap` field `ui.shortcuts.plugins.<name>` for
/// each discovered [`PluginSpec`].
pub(crate) fn register_plugin_shortcut_fields(
    catalog: &mut SettingsCatalog,
    plugin_specs: &[PluginSpec],
) {
    for spec in plugin_specs {
        if !is_valid_plugin_ident(&spec.name) {
            continue;
        }
        let owner = SettingOwner::plugin(
            spec.name.clone(),
            spec.kind,
            Some(spec.effective_scope().to_string()),
            spec.pinned,
        );
        catalog.add_owned_field(
            PLUGIN_SHORTCUTS_SECTION,
            owner,
            &spec.name,
            &plugin_shortcut_table_schema(&spec.name),
        );
    }
}

/// Mounts `ui.shortcuts.plugins.<name>` for any compiled-in embedded plugin pack absent from
/// `plugin_specs` (without synthesizing unrelated `[plugins.<name>]` sections).
pub(crate) fn register_embedded_plugin_shortcut_fields(
    catalog: &mut SettingsCatalog,
    packs: &[EmbeddedPluginAssetPack],
) {
    for pack in packs {
        if !is_valid_plugin_ident(pack.plugin) {
            continue;
        }
        if catalog.field(&shortcut_plugin_path(pack.plugin)).is_some() {
            continue;
        }
        let owner = match parse_embedded_spec(pack) {
            Some(spec) => SettingOwner::plugin(
                pack.plugin,
                spec.kind,
                Some(spec.effective_scope().to_string()),
                spec.pinned,
            ),
            None => SettingOwner::plugin(pack.plugin, None, Some("agent".to_string()), false),
        };
        catalog.add_owned_field(
            PLUGIN_SHORTCUTS_SECTION,
            owner,
            pack.plugin,
            &plugin_shortcut_table_schema(pack.plugin),
        );
    }
}

fn parse_embedded_spec(pack: &EmbeddedPluginAssetPack) -> Option<PluginSpec> {
    let raw = pack
        .assets
        .iter()
        .find(|(k, _)| *k == "plugin.toml")
        .and_then(|(_, b)| std::str::from_utf8(b).ok())
        .or_else(|| crate::plugins::builtin_manifest_toml(pack.plugin))?;
    parse_plugin_manifest_str(pack.plugin, Path::new(""), raw, None)
        .ok()
        .map(|(s, _)| s)
}

/// Provenance-filtered `[[ui.shortcuts]]` and command-door metadata for one installed plugin.
#[derive(Clone, Debug)]
pub(crate) struct DiscoveredPluginShortcuts {
    pub plugin: String,
    pub first_party: bool,
    pub page_ids: BTreeSet<String>,
    pub block_kinds: BTreeSet<String>,
    pub shortcuts: Vec<MvpPluginShortcutDecl>,
    pub command_doors: BTreeMap<String, ShortcutDoor>,
}

/// Snapshot of installed plugin specs and discovered `[[ui.shortcuts]]` metadata used by
/// `GET /api/settings` and `PATCH /api/settings`.
#[derive(Clone, Debug)]
pub(crate) struct ShortcutSettingsContext {
    installed: BTreeSet<String>,
    specs: BTreeMap<String, PluginSpec>,
    discovered: Vec<DiscoveredPluginShortcuts>,
    command_doors: BTreeMap<String, ShortcutDoor>,
    active_role: Option<String>,
}

impl ShortcutSettingsContext {
    pub(crate) fn load(
        cfg: &ServerConfig,
        plugin_specs: &[PluginSpec],
        effective_cfg_path: Option<&Path>,
    ) -> Self {
        let mut installed = BTreeSet::new();
        let mut specs = BTreeMap::new();
        for spec in plugin_specs {
            if !is_valid_plugin_ident(&spec.name) {
                continue;
            }
            installed.insert(spec.name.clone());
            // Clear live pre-patch `group_configs` so candidate `config.toml` toggles win.
            let mut clean = spec.clone();
            clean.group_configs.clear();
            specs.insert(spec.name.clone(), clean);
        }
        for pack in &cfg.embedded_plugin_assets {
            if !is_valid_plugin_ident(pack.plugin) {
                continue;
            }
            installed.insert(pack.plugin.to_string());
            if !specs.contains_key(pack.plugin) {
                if let Some(mut spec) = parse_embedded_spec(pack) {
                    spec.group_configs.clear();
                    specs.insert(pack.plugin.to_string(), spec);
                }
            }
        }
        let discovered = crate::asset_pack::collect_plugin_shortcut_catalog(
            cfg,
            plugin_specs,
            effective_cfg_path,
        );
        let mut command_doors = BTreeMap::new();
        for entry in &discovered {
            for (cmd, &door) in &entry.command_doors {
                if validate_owned_command_id(&entry.plugin, cmd).is_ok() {
                    record_strictest_door(&mut command_doors, cmd, door);
                }
            }
            for sc in &entry.shortcuts {
                if let Some(door) = sc.door {
                    record_strictest_door(&mut command_doors, &sc.command, door);
                }
            }
        }
        Self {
            installed,
            specs,
            discovered,
            command_doors,
            active_role: cfg.active_role.clone(),
        }
    }

    fn disabled_plugins(&self, raw_cfg: &Value) -> BTreeSet<String> {
        let root_obj = raw_cfg.as_object();
        let cfg_disabled = collect_disabled_group_names(root_obj, "agent");
        let role = self.active_role.as_deref();
        let mut out = BTreeSet::new();
        for name in &self.installed {
            let disabled = match self.specs.get(name) {
                Some(spec) => !is_spec_enabled_in_config(spec, root_obj, role, None),
                None => cfg_disabled.contains(name),
            };
            if disabled {
                out.insert(name.clone());
            }
        }
        out
    }

    fn active_defaults(
        &self,
        disabled: &BTreeSet<String>,
    ) -> BTreeMap<String, Vec<MvpPluginShortcutDecl>> {
        let mut enabled: Vec<&DiscoveredPluginShortcuts> = self
            .discovered
            .iter()
            .filter(|d| !disabled.contains(&d.plugin))
            .collect();
        enabled.sort_by(|a, b| {
            plugin_precedence_key(&a.plugin, a.first_party)
                .cmp(&plugin_precedence_key(&b.plugin, b.first_party))
        });
        let mut claimed_pages = BTreeSet::new();
        let mut claimed_blocks = BTreeSet::new();
        let mut sets = Vec::new();
        for d in enabled {
            let own_pages: BTreeSet<String> = d
                .page_ids
                .iter()
                .filter(|id| claimed_pages.insert((*id).clone()))
                .cloned()
                .collect();
            let own_blocks: BTreeSet<String> = d
                .block_kinds
                .iter()
                .filter(|k| claimed_blocks.insert((*k).clone()))
                .cloned()
                .collect();
            if d.shortcuts.is_empty() {
                continue;
            }
            let shortcuts: Vec<MvpPluginShortcutDecl> = if d.first_party {
                d.shortcuts.clone()
            } else {
                d.shortcuts
                    .iter()
                    .filter(|sc| when_entails_own_scope(sc.declared_when(), &own_pages, &own_blocks))
                    .cloned()
                    .collect()
            };
            if !shortcuts.is_empty() {
                sets.push(PluginShortcutSet {
                    plugin: d.plugin.clone(),
                    first_party: d.first_party,
                    shortcuts,
                });
            }
        }
        let _ = resolve_plugin_shortcut_sets(&mut sets);
        sets.into_iter()
            .map(|s| (s.plugin, s.shortcuts))
            .collect()
    }
}

/// Merges `bundle_default` + `user_config` WITHOUT schema defaults so `[plugins].disabled` is not
/// masked by default `plugins.<name>.enabled = true` and untouched legacy flat defaults are not
/// mistaken for explicit user overrides.
fn effective_raw_config(provenance: &ConfigProvenance, user_config: &Value) -> Value {
    let mut base = provenance
        .layer(ProvenanceLayerKind::BundleDefault)
        .map_or_else(|| Value::Object(Map::new()), |l| l.values.clone());
    deep_merge_json_value(&mut base, user_config.clone());
    base
}

fn shortcuts_map(root: &Value) -> Option<&Map<String, Value>> {
    root.get("ui")?.get("shortcuts")?.as_object()
}

fn preset_from_config(root: &Value) -> KeymapPresetId {
    shortcuts_map(root)
        .and_then(|m| m.get("preset"))
        .and_then(Value::as_str)
        .and_then(KeymapPresetId::parse)
        .unwrap_or(KeymapPresetId::Minimal)
}

fn target_preset_for_ops(
    provenance: &ConfigProvenance,
    raw_cfg: &Value,
    ops: &[SettingsPatchOp],
) -> KeymapPresetId {
    let mut preset = preset_from_config(raw_cfg);
    for op in ops {
        match op {
            SettingsPatchOp::Set { path, value } if path == "ui.shortcuts.preset" => {
                if let Some(p) = value.as_str().and_then(KeymapPresetId::parse) {
                    preset = p;
                }
            }
            SettingsPatchOp::Unset { path } if path == "ui.shortcuts.preset" => {
                let segs = ["ui".into(), "shortcuts".into(), "preset".into()];
                preset = provenance
                    .bundle_default_for_segments(&segs)
                    .and_then(Value::as_str)
                    .and_then(KeymapPresetId::parse)
                    .unwrap_or(KeymapPresetId::Minimal);
            }
            _ => {}
        }
    }
    preset
}

fn value_contains_redacted(val: &Value) -> bool {
    match val {
        Value::String(s) => s == REDACTED,
        Value::Array(arr) => arr.iter().any(value_contains_redacted),
        Value::Object(map) => map.values().any(value_contains_redacted),
        _ => false,
    }
}

fn plugin_shortcut_segments(path: &str) -> Option<Vec<String>> {
    let segs = split_setting_path(path).ok()?;
    (segs.len() >= 4 && segs[0] == "ui" && segs[1] == "shortcuts" && segs[2] == "plugins")
        .then_some(segs)
}

fn wholesale_slot_prefix(cmd: &str) -> Option<&str> {
    let (prefix, slot) = cmd.rsplit_once('_')?;
    let valid_slot = matches!(
        slot,
        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "10"
    );
    (valid_slot && prefix.ends_with(".switch_slot")).then_some(prefix)
}

fn is_wholesale_unbind(ov: &ShortcutOverride) -> bool {
    let is_unscoped_empty = |e: &impromptu_services::shortcuts::StructuredShortcutOverride| {
        e.chord.is_empty() && e.when.as_deref().is_none_or(str::is_empty) && e.args.is_none()
    };
    match ov {
        ShortcutOverride::Single(s) => s.is_empty(),
        ShortcutOverride::Chords(cs) => cs.is_empty(),
        ShortcutOverride::Structured(e) => is_unscoped_empty(e),
        ShortcutOverride::StructuredList(es) => es.is_empty() || es.iter().any(is_unscoped_empty),
    }
}

fn apply_shortcut_op_preview(root: &mut Value, op: &SettingsPatchOp) {
    let Ok(segs) = split_setting_path(op.path()) else {
        return;
    };
    if segs.len() < 2 || segs[0] != "ui" || segs[1] != "shortcuts" {
        return;
    }
    let Some((last, parents)) = segs.split_last() else {
        return;
    };
    match op {
        SettingsPatchOp::Set { value, .. } => {
            let mut cur = root;
            for seg in parents {
                if !cur.is_object() {
                    *cur = Value::Object(Map::new());
                }
                let Some(map) = cur.as_object_mut() else {
                    return;
                };
                cur = map
                    .entry(seg.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
            }
            if !cur.is_object() {
                *cur = Value::Object(Map::new());
            }
            if let Some(map) = cur.as_object_mut() {
                map.insert(last.clone(), value.clone());
            }
        }
        SettingsPatchOp::Unset { .. } => {
            let mut cur = root;
            for seg in parents {
                let Some(next) = cur.as_object_mut().and_then(|m| m.get_mut(seg)) else {
                    return;
                };
                cur = next;
            }
            if let Some(map) = cur.as_object_mut() {
                map.remove(last);
            }
        }
    }
}

/// Returns the set of plugin names whose `[ui.shortcuts.plugins.<p>]` table is written (`op: set`)
/// by `ops`, and canonicalizes valid overrides (pruning overrides that equal an enabled plugin's
/// effective lower-layer default when unlocked, un-bundled, and not shadowing a legacy entry or an
/// active wholesale `<plugin>.switch_slot` unbind).
pub(crate) fn prepare_shortcut_patch_ops(
    ops: &mut [SettingsPatchOp],
    sc_ctx: &ShortcutSettingsContext,
    catalog: &SettingsCatalog,
    provenance: &ConfigProvenance,
    user_config: &Value,
) -> BTreeSet<String> {
    let mut written = BTreeSet::new();
    let raw_cfg = effective_raw_config(provenance, user_config);
    let preset = target_preset_for_ops(provenance, &raw_cfg, ops);
    let disabled = sc_ctx.disabled_plugins(&raw_cfg);
    let defaults = sc_ctx.active_defaults(&disabled);
    let mut preview_user = user_config.clone();
    for op in ops.iter() {
        apply_shortcut_op_preview(&mut preview_user, op);
    }
    let preview_cfg = effective_raw_config(provenance, &preview_user);
    let mut legacy_cmds: BTreeSet<(String, String)> = BTreeSet::new();
    let mut wholesale_unbinds: BTreeSet<(String, String)> = BTreeSet::new();
    if let Some(sc_map) = shortcuts_map(&preview_cfg) {
        let mut explicit_wholesale: BTreeSet<(String, String)> = BTreeSet::new();
        if let Some(plugin_tables) = sc_map.get("plugins").and_then(Value::as_object) {
            for (p, raw_tbl) in plugin_tables {
                let Some(tbl) = raw_tbl.as_object() else {
                    continue;
                };
                for (cmd, val) in tbl {
                    if !cmd.ends_with(".switch_slot") {
                        continue;
                    }
                    if let Ok(ov) = parse_shortcut_override(p, val) {
                        let key = (p.clone(), cmd.clone());
                        explicit_wholesale.insert(key.clone());
                        if is_wholesale_unbind(&ov) {
                            wholesale_unbinds.insert(key);
                        }
                    }
                }
            }
        }
        let mig = migrate_legacy_shortcuts(sc_map, &sc_ctx.installed);
        for (p, cmds) in mig.plugins {
            for (cmd, (chord, _)) in cmds {
                let key = (p.clone(), cmd);
                if key.1.ends_with(".switch_slot")
                    && chord.is_empty()
                    && !explicit_wholesale.contains(&key)
                {
                    wholesale_unbinds.insert(key.clone());
                }
                legacy_cmds.insert(key);
            }
        }
    }
    let is_shadowed = |plugin: &str, cmd: &str, ov: &ShortcutOverride| {
        if legacy_cmds.contains(&(plugin.to_string(), cmd.to_string())) {
            return true;
        }
        let is_empty = matches!(ov, ShortcutOverride::Single(s) if s.is_empty());
        !is_empty
            && wholesale_slot_prefix(cmd)
                .is_some_and(|pfx| wholesale_unbinds.contains(&(plugin.to_string(), pfx.to_string())))
    };

    for op in ops.iter_mut() {
        let SettingsPatchOp::Set { path, value } = op else {
            continue;
        };
        let Some(segs) = plugin_shortcut_segments(path) else {
            continue;
        };
        let plugin = segs[3].clone();
        written.insert(plugin.clone());
        if catalog.field(&shortcut_plugin_path(&plugin)).is_none()
            || value_contains_redacted(value)
        {
            continue;
        }
        let canon_path = join_setting_path(&segs);
        if provenance
            .immutable_lock_for_segments(&canon_path, &segs)
            .is_some()
        {
            continue;
        }
        let plugin_defaults = defaults.get(&plugin).map(Vec::as_slice).unwrap_or(&[]);
        if segs.len() == 5 {
            let cmd = &segs[4];
            let Ok(ov) = parse_shortcut_override(&plugin, value) else {
                continue;
            };
            let can_prune = !disabled.contains(&plugin)
                && provenance.bundle_default_for_segments(&segs).is_none()
                && !is_shadowed(&plugin, cmd, &ov)
                && override_matches_default(&ov, cmd, preset, plugin_defaults);
            if can_prune {
                *op = SettingsPatchOp::Unset { path: path.clone() };
            } else {
                *value = ov.to_json();
            }
        } else if segs.len() == 4 {
            let Some(obj) = value.as_object_mut() else {
                continue;
            };
            let mut to_remove = Vec::new();
            for (cmd, entry_val) in obj.iter_mut() {
                let Ok(ov) = parse_shortcut_override(&plugin, entry_val) else {
                    continue;
                };
                let mut entry_segs = segs.clone();
                entry_segs.push(cmd.clone());
                let can_prune = !disabled.contains(&plugin)
                    && provenance.bundle_default_for_segments(&entry_segs).is_none()
                    && !is_shadowed(&plugin, cmd, &ov)
                    && override_matches_default(&ov, cmd, preset, plugin_defaults);
                if can_prune {
                    to_remove.push(cmd.clone());
                } else {
                    *entry_val = ov.to_json();
                }
            }
            for cmd in to_remove {
                obj.remove(&cmd);
            }
        }
    }
    written
}

/// Validates candidate `[ui.shortcuts.plugins.*]` overrides during `PATCH /api/settings`
/// (including `validateOnly: true`), returning structured `E_SETTING_INVALID` diagnostics.
pub(crate) fn validate_settings_shortcuts(
    sc_ctx: &ShortcutSettingsContext,
    provenance: &ConfigProvenance,
    candidate_user: &Value,
    written_plugins: &BTreeSet<String>,
) -> Result<(), Vec<SettingDiagnostic>> {
    let raw_cfg = effective_raw_config(provenance, candidate_user);
    let Some(sc_map) = shortcuts_map(&raw_cfg) else {
        return Ok(());
    };
    let Some(plugin_tables) = sc_map.get("plugins").and_then(Value::as_object) else {
        return Ok(());
    };
    let preset = preset_from_config(&raw_cfg);
    let disabled = sc_ctx.disabled_plugins(&raw_cfg);
    let active_defaults = sc_ctx.active_defaults(&disabled);
    let legacy = migrate_legacy_shortcuts(sc_map, &sc_ctx.installed);
    let report = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset,
        plugin_tables,
        installed_plugins: Some(&sc_ctx.installed),
        disabled_plugins: &disabled,
        explicitly_written_plugins: written_plugins,
        active_defaults: &active_defaults,
        command_doors: &sc_ctx.command_doors,
        legacy_overrides: &legacy.plugins,
    });
    if report.errors.is_empty() {
        Ok(())
    } else {
        Err(report
            .errors
            .into_iter()
            .map(SettingDiagnostic::from_shortcut)
            .collect())
    }
}

/// Populates `warnings`, `inactiveShortcutOverrides`, and non-destructive bidirectional legacy
/// `[ui.shortcuts]` <-> `[ui.shortcuts.plugins.<plugin>]` `effectiveValue` projections on a
/// [`SettingsSnapshot`] (keeping `userValue`, `source`, `modified`, and `?view=schema` untouched).
pub(crate) fn enrich_settings_snapshot(
    snap: &mut SettingsSnapshot,
    sc_ctx: &ShortcutSettingsContext,
    provenance: &ConfigProvenance,
    user_config: &Value,
) {
    let raw_cfg = effective_raw_config(provenance, user_config);
    let Some(sc_map) = shortcuts_map(&raw_cfg) else {
        return;
    };
    let preset = preset_from_config(&raw_cfg);
    let disabled = sc_ctx.disabled_plugins(&raw_cfg);
    let active_defaults = sc_ctx.active_defaults(&disabled);
    let legacy = migrate_legacy_shortcuts(sc_map, &sc_ctx.installed);
    let user_legacy_warnings = match shortcuts_map(user_config) {
        Some(m) => migrate_legacy_shortcuts(m, &sc_ctx.installed).warnings,
        None => Vec::new(),
    };

    let empty_map = Map::new();
    let plugin_tables = sc_map
        .get("plugins")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    let empty_written = BTreeSet::new();
    let report = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset,
        plugin_tables,
        installed_plugins: Some(&sc_ctx.installed),
        disabled_plugins: &disabled,
        explicitly_written_plugins: &empty_written,
        active_defaults: &active_defaults,
        command_doors: &sc_ctx.command_doors,
        legacy_overrides: &legacy.plugins,
    });

    let errored_cmds: BTreeSet<(String, String)> = report
        .errors
        .iter()
        .filter_map(|d| Some((d.plugin.clone()?, d.command.clone()?)))
        .collect();

    // 1. Project legacy overrides into enabled `ui.shortcuts.plugins.<p>.effectiveValue`
    //    without overwriting explicit per-plugin entries.
    if !legacy.plugins.is_empty() {
        if let Some(sec) = snap
            .sections
            .iter_mut()
            .find(|s| s.id == PLUGIN_SHORTCUTS_SECTION)
        {
            for field in &mut sec.fields {
                if disabled.contains(&field.key) {
                    continue;
                }
                let Some(leg_cmds) = legacy.plugins.get(&field.key) else {
                    continue;
                };
                let Some(Value::Object(eff)) = field.effective_value.as_mut() else {
                    continue;
                };
                for (cmd, (chord, _)) in leg_cmds {
                    eff.entry(cmd.clone())
                        .or_insert_with(|| Value::String(chord.clone()));
                }
            }
        }
    }

    // 2. Project valid plain-string overrides from enabled `[ui.shortcuts.plugins.<p>]` back into
    //    `ui.shortcuts.bindings.effectiveValue` for pre-K2 frontend callers.
    if !plugin_tables.is_empty() {
        let mut back_proj: BTreeMap<String, String> = BTreeMap::new();
        let mut superseded: BTreeSet<(String, String)> = BTreeSet::new();
        for (plugin, raw_tbl) in plugin_tables {
            if !sc_ctx.installed.contains(plugin) || disabled.contains(plugin) {
                continue;
            }
            let Some(tbl) = raw_tbl.as_object() else {
                continue;
            };
            for (cmd, val) in tbl {
                if errored_cmds.contains(&(plugin.clone(), cmd.clone())) {
                    continue;
                }
                if let Ok(ShortcutOverride::Single(chord)) = parse_shortcut_override(plugin, val) {
                    superseded.insert((plugin.clone(), cmd.clone()));
                    back_proj.insert(canonical_to_legacy_command(cmd), chord);
                }
            }
        }
        if !back_proj.is_empty() {
            if let Some(field) = snap
                .sections
                .iter_mut()
                .find(|s| s.id == "ui.shortcuts")
                .and_then(|s| s.fields.iter_mut().find(|f| f.key == "bindings"))
            {
                if let Some(Value::Object(eff)) = field.effective_value.as_mut() {
                    eff.retain(|k, _| {
                        !map_legacy_command(k, &sc_ctx.installed)
                            .is_some_and(|m| superseded.contains(&m))
                    });
                    for (legacy_cmd, chord) in back_proj {
                        eff.insert(legacy_cmd, Value::String(chord));
                    }
                }
            }
        }
    }

    snap.inactive_shortcut_overrides = report.inactive;
    snap.warnings.extend(report.errors);
    snap.warnings.extend(report.warnings);
    snap.warnings.extend(user_legacy_warnings);
}
