use super::{PluginGroupDecl, PluginSpec};
use super::super::rpc::GroupConfigEntry;
use crate::config::match_role_iter;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Reserved host configuration keys under `[plugins]` that are never interpreted as plugin
/// or group names.
pub const RESERVED_PLUGINS_TABLE_KEYS: &[&str] = &[
    "paths",
    "roots",
    "dirs",
    "disabled",
    "auto_reload",
    "spawn_limits",
];

/// Host-owned lifecycle, capability, and install-provenance keys permitted under `[plugins.<name>]`.
/// Stripped from plugin-facing `spec.config` / `GroupConfigEntry.config` payloads so plugin schemas
/// with `additionalProperties = false` remain strictly isolated from host policy controls.
pub const PLUGIN_POLICY_KEYS: &[&str] = &[
    "enabled",
    "grant_manifest",
    "allow",
    "allow_in_subagent",
    "emit_allow",
    "tables_allow",
    "read_tables",
    "write_tables",
    "env",
    "cmd",
    "source",
    "rev",
];

fn merge_config_object(dst: &mut Value, src: &Map<String, Value>) {
    if src.is_empty() {
        return;
    }
    match dst {
        Value::Object(map) => {
            for (k, v) in src {
                map.insert(k.clone(), v.clone());
            }
        }
        _ => {
            *dst = Value::Object(src.clone());
        }
    }
}

fn apply_group_layer(
    entry: &mut GroupConfigEntry,
    raw: &Value,
    label: &str,
    strip_host_keys: bool,
) -> Result<(), String> {
    match raw {
        Value::Null => Ok(()),
        Value::Bool(b) => {
            entry.enabled = *b;
            Ok(())
        }
        Value::Object(obj) => {
            let mut rest = Map::new();
            for (k, v) in obj {
                if k == "enabled" {
                    let Some(b) = v.as_bool() else {
                        return Err(format!("invalid {label}.enabled: expected boolean"));
                    };
                    entry.enabled = b;
                    if !strip_host_keys {
                        rest.insert(k.clone(), v.clone());
                    }
                } else if strip_host_keys && PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                    continue;
                } else {
                    rest.insert(k.clone(), v.clone());
                }
            }
            merge_config_object(&mut entry.config, &rest);
            Ok(())
        }
        _ => Err(format!("invalid {label}: expected table or boolean")),
    }
}

fn is_in_plugins_disabled(root: &Map<String, Value>, name: &str) -> bool {
    root.get("plugins")
        .and_then(Value::as_object)
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str().map(str::trim) == Some(name)))
}

fn plugins_table_entry<'a>(root: &'a Map<String, Value>, group: &str) -> Option<&'a Value> {
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&group) {
        return None;
    }
    root.get("plugins")?.as_object()?.get(group)
}

fn scoped_overlay_entry<'a>(
    root: &'a Map<String, Value>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Option<(String, &'a Value)> {
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&group) {
        return None;
    }
    if scope.eq_ignore_ascii_case("store") {
        let alias = store_alias.map(str::trim).filter(|s| !s.is_empty())?;
        let val = root
            .get("stores")?
            .as_object()?
            .get(alias)?
            .as_object()?
            .get("plugins")?
            .as_object()?
            .get(group)?;
        Some((format!("[stores.{alias}.plugins.{group}]"), val))
    } else {
        let roles_val = root.get("roles")?.as_object()?;
        let val = match_role_iter(roles_val.iter(), role)?
            .get("plugins")?
            .as_object()?
            .get(group)?;
        let rlabel = role.unwrap_or("default");
        Some((format!("[roles.{rlabel}.plugins.{group}]"), val))
    }
}

fn apply_group_override(entry: &mut GroupConfigEntry, ov: Option<&GroupConfigEntry>) -> bool {
    let Some(ov) = ov else {
        return false;
    };
    entry.enabled = ov.enabled;
    if let Some(obj) = ov.config.as_object() {
        merge_config_object(&mut entry.config, obj);
    } else if !ov.config.is_null() {
        entry.config = ov.config.clone();
    }
    true
}

/// Resolves an operator-configured `{ enabled, config }` entry for a single `Plugin` group from a
/// parsed `config.toml` root JSON object (strictly operator-only; never reads untrusted turn state).
///
/// - Both scopes share `[plugins].disabled` and `[plugins.<group>]` (host policy keys stripped).
/// - For `scope == "agent"`, layers `[<group>]` -> `[plugins.<group>]` -> `[roles.<role>.plugins.<group>]`.
/// - For `scope == "store"`, layers `[plugins.<group>]` -> `[stores.<alias>.plugins.<group>]`
///   (never reading top-level Agent/host `[<group>]` tables).
pub fn resolve_named_plugin_group(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    default_enabled: bool,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Result<GroupConfigEntry, String> {
    let mut entry = GroupConfigEntry {
        enabled: default_enabled,
        config: Value::Null,
    };
    let Some(root) = root else {
        return Ok(entry);
    };
    crate::config::reject_legacy_plugin_config_keys(root, None)?;
    if !scope.eq_ignore_ascii_case("store")
        && !matches!(group, "plugins" | "store" | "stores" | "roles")
    {
        if let Some(top) = root.get(group).filter(|v| v.is_object()) {
            apply_group_layer(&mut entry, top, &format!("[{group}]"), true)?;
        }
    }
    if is_in_plugins_disabled(root, group) {
        entry.enabled = false;
    }
    if let Some(gval) = plugins_table_entry(root, group) {
        apply_group_layer(&mut entry, gval, &format!("[plugins.{group}]"), true)?;
    }
    if let Some((label, gval)) = scoped_overlay_entry(root, scope, group, role, store_alias) {
        apply_group_layer(&mut entry, gval, &label, true)?;
    }
    Ok(entry)
}

/// Validates every non-reserved `[plugins.<group>]` entry in `root` (and rejects legacy
/// `[plugins.oop]` / `[store.plugins]`) so malformed boolean/table values or policy fields always
/// fail closed, even for unknown/uninstalled group names.
pub fn validate_plugins_group_entries(
    root: &Map<String, Value>,
    _scope: &str,
) -> Result<(), String> {
    crate::config::reject_legacy_plugin_config_keys(root, None)?;
    if let Some(po) = root.get("plugins").and_then(Value::as_object) {
        for (k, v) in po {
            if RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                continue;
            }
            let mut dummy = GroupConfigEntry::default();
            apply_group_layer(&mut dummy, v, &format!("[plugins.{k}]"), true)?;
            if v.is_object() {
                let _: super::PluginPolicyConfig = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [plugins.{k}] policy: {e}"))?;
            }
        }
    }
    Ok(())
}

/// Computes the complete per-group `{ enabled, config }` map for groups in `spec`'s effective
/// runtime scope from operator `root` overlaid with trusted programmatic `overrides`.
///
/// Cross-scope sibling groups declared on a dual-scope manifest (e.g. `scope = "agent"` groups on
/// a `scope = "store"` manifest) are intentionally excluded so host-scope runtime handshakes
/// (`HelloParams.group_configs` / `ConfigReloadParams.group_configs`), `compute_spec_hash`, and
/// selective-group checks never receive tables belonging to another scope.
pub fn resolve_spec_group_configs(
    spec: &PluginSpec,
    root: Option<&Map<String, Value>>,
    role: Option<&str>,
    store_alias: Option<&str>,
    overrides: &BTreeMap<String, GroupConfigEntry>,
) -> Result<BTreeMap<String, GroupConfigEntry>, String> {
    if let Some(r) = root {
        validate_plugins_group_entries(r, spec.effective_scope())?;
    }
    if spec.groups.is_empty() {
        let gscope = spec.effective_scope();
        let def_en = spec.default_enabled.unwrap_or(true);
        let mut entry =
            resolve_named_plugin_group(root, gscope, &spec.name, def_en, role, store_alias)?;
        let has_override = apply_group_override(&mut entry, overrides.get(&spec.name));
        if spec.pinned
            && !entry.enabled
            && (has_override
                || def_en
                || has_explicit_group_disable(root, gscope, &spec.name, role, store_alias))
        {
            return Err(format!(
                "plugin '{}' group '{}' is pinned and cannot be disabled",
                spec.name, spec.name
            ));
        }
        // Only insert into `group_configs` when operator config or programmatic `overrides`
        // flips enabled from `def_en` or attaches scoped `[plugins.<name>]` parameters; keeps
        // `group_configs` empty on unconfigured unsplit specs (where `is_group_enabled_with`
        // falls back to `def_en`) and prevents no-op `[plugins.<name>].enabled = <def_en>`
        // toggles from changing `compute_spec_hash`, while preserving `enabled = false` when a
        // `default_enabled = false` plugin sets `[plugins.<name>]` keys without `enabled = true`.
        let explicit_group_cfg =
            has_scoped_plugin_group_config(root, gscope, &spec.name, role, store_alias);
        let mut out = BTreeMap::new();
        if has_override
            || entry.enabled != def_en
            || (explicit_group_cfg && !entry.config.is_null())
        {
            out.insert(spec.name.clone(), entry);
        }
        return Ok(out);
    }
    let mut out = BTreeMap::new();
    let eff_scope = spec.effective_scope();
    let plugin_disabled_at_pkg =
        plugin_level_disabled_in_config(spec, root, eff_scope, role, store_alias);
    for g in spec.groups_in_scope(eff_scope) {
        let mut entry = resolve_named_plugin_group(
            root,
            eff_scope,
            &g.name,
            g.is_default_enabled(),
            role,
            store_alias,
        )?;
        let has_override = apply_group_override(&mut entry, overrides.get(&g.name));
        if plugin_disabled_at_pkg
            && !has_override
            && !has_explicit_group_enable(root, eff_scope, &g.name, role, store_alias)
            && !g.pinned
        {
            entry.enabled = false;
        }
        if g.pinned && !entry.enabled {
            return Err(format!(
                "plugin '{}' group '{}' is pinned and cannot be disabled",
                spec.name, g.name
            ));
        }
        out.insert(g.name.clone(), entry);
    }
    Ok(out)
}

fn explicit_group_entry_enabled(val: &Value) -> Option<bool> {
    val.as_bool()
        .or_else(|| val.as_object()?.get("enabled")?.as_bool())
}

fn has_non_policy_keys(val: &Value) -> bool {
    val.as_object()
        .is_some_and(|obj| obj.keys().any(|k| !PLUGIN_POLICY_KEYS.contains(&k.as_str())))
}

fn explicit_group_enabled_override(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Option<bool> {
    let root = root?;
    let mut explicit = plugins_table_entry(root, group).and_then(explicit_group_entry_enabled);
    if let Some((_, val)) = scoped_overlay_entry(root, scope, group, role, store_alias) {
        if let Some(b) = explicit_group_entry_enabled(val) {
            explicit = Some(b);
        }
    }
    explicit
}

fn has_explicit_group_disable(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    explicit_group_enabled_override(root, scope, group, role, store_alias) == Some(false)
}

fn has_scoped_plugin_group_config(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    let Some(root) = root else {
        return false;
    };
    plugins_table_entry(root, group).is_some_and(has_non_policy_keys)
        || scoped_overlay_entry(root, scope, group, role, store_alias)
            .is_some_and(|(_, v)| has_non_policy_keys(v))
}

/// Returns `true` when `[plugins.<group>]` (overlaid by role/store alias) explicitly sets
/// `enabled = true` (or `= true`), overriding any `[plugins.<plugin>].enabled = false` /
/// `disabled = [...]` entry.
pub fn has_explicit_group_enable(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    explicit_group_enabled_override(root, scope, group, role, store_alias) == Some(true)
}

fn plugin_level_disabled_in_config(
    spec: &PluginSpec,
    root: Option<&Map<String, Value>>,
    scope: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    if spec.groups.iter().any(|g| g.name == spec.name) {
        return false;
    }
    match explicit_group_enabled_override(root, scope, &spec.name, role, store_alias) {
        Some(b) => !b,
        None => {
            root.is_some_and(|r| is_in_plugins_disabled(r, &spec.name))
                || spec.default_enabled == Some(false)
        }
    }
}

/// Merges any non-policy fields from `[plugins.<name>]` (and active role/store-alias override) into
/// `dst`. Host-owned policy/lifecycle keys (`enabled`, `grant_manifest`, `allow`, etc.) and boolean
/// group shorthands (`[plugins] foo = false`) are stripped so plugin `config` payloads stay
/// schema-clean and no-op toggles do not perturb `spec.config` or trigger `config/reload`.
pub fn merge_scoped_plugin_config_stripping_enabled(
    dst: &mut Value,
    root: Option<&Map<String, Value>>,
    scope: &str,
    name: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) {
    if let Some(obj) = dst.as_object_mut() {
        for key in PLUGIN_POLICY_KEYS {
            obj.remove(*key);
        }
    }
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&name) {
        return;
    }
    let Some(root) = root else {
        return;
    };
    let merge_stripped = |target: &mut Value, src: &Value| {
        let Some(obj) = src.as_object() else {
            return;
        };
        let mut filtered = Map::new();
        for (k, v) in obj {
            if !PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                filtered.insert(k.clone(), v.clone());
            }
        }
        merge_config_object(target, &filtered);
    };
    if let Some(val) = plugins_table_entry(root, name) {
        merge_stripped(dst, val);
    }
    if let Some((_, val)) = scoped_overlay_entry(root, scope, name, role, store_alias) {
        merge_stripped(dst, val);
    }
}

/// Resolves whether a single plugin/group name `(scope, name)` is enabled in operator `root`
/// config, honoring `[<name>].enabled`, `[plugins].disabled`, `[plugins.<name>]`, and active
/// role/store-alias overlays.
pub fn is_plugin_name_enabled_in_config(
    root: Option<&Map<String, Value>>,
    scope: &str,
    name: &str,
    default_enabled: bool,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    resolve_named_plugin_group(root, scope, name, default_enabled, role, store_alias)
        .map_or(default_enabled, |e| e.enabled)
}

/// Resolves whether the OOP plugin binary `spec` as a whole should be active under `root`:
/// - Unsplit manifests (`groups.is_empty()`): enabled iff `spec.name` resolves enabled.
/// - Split multi-group manifests: disabled when `[plugins.<spec.name>].enabled = false` or
///   `[plugins].disabled` contains `spec.name` (when `spec.name` is not itself a declared group,
///   unless a group in `spec.effective_scope()` has an explicit `[plugins.<g>].enabled = true`
///   override), or when every declared group in `spec.effective_scope()` resolves to `enabled = false`.
///   Disabling only the primary group `[plugins.<spec.name>].enabled = false` while a sibling group
///   remains enabled returns `true` so the binary stays running for live `group_configs`.
pub fn is_spec_enabled_in_config(
    spec: &PluginSpec,
    root: Option<&Map<String, Value>>,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    let scope = spec.effective_scope();
    let in_scope: Vec<&PluginGroupDecl> = spec.groups_in_scope(scope).collect();
    if in_scope.is_empty() {
        let def_en = spec.default_enabled.unwrap_or(true);
        return spec.group_configs.get(&spec.name).map_or_else(
            || is_plugin_name_enabled_in_config(root, scope, &spec.name, def_en, role, store_alias),
            |e| e.enabled,
        );
    }
    if plugin_level_disabled_in_config(spec, root, scope, role, store_alias)
        && !in_scope
            .iter()
            .any(|g| has_explicit_group_enable(root, scope, &g.name, role, store_alias))
    {
        return false;
    }
    in_scope.iter().any(|g| {
        spec.group_configs.get(&g.name).map_or_else(
            || {
                is_plugin_name_enabled_in_config(
                    root,
                    scope,
                    &g.name,
                    g.is_default_enabled(),
                    role,
                    store_alias,
                )
            },
            |e| e.enabled,
        )
    })
}
