//! Operator `[plugins.<group>]` mutation helpers and default bundle manifest materialization.

use impromptu_core::config::{
    load_config_json, reject_legacy_plugin_config_keys, save_config_json, state_dir,
    write_file_atomic,
};
use impromptu_core::contracts::EntityScope;
use impromptu_core::plugin::{PLUGIN_POLICY_KEYS, RESERVED_PLUGINS_TABLE_KEYS};
use impromptu_core::rpc::validate_json_schema;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn validate_group_config_key(raw: &str) -> Result<&str, String> {
    let g = raw.trim();
    if g.is_empty() {
        return Err("plugin group name must not be empty".to_string());
    }
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&g) {
        return Err(format!(
            "'{g}' is a reserved [plugins] configuration key, not a plugin group"
        ));
    }
    if g == "oop" {
        return Err(
            "legacy [plugins.oop] section is no longer supported; configure plugins directly under [plugins.<name>]"
                .to_string(),
        );
    }
    Ok(g)
}

fn plugins_table_mut(
    root: &mut serde_json::Map<String, Value>,
) -> Result<&mut serde_json::Map<String, Value>, String> {
    root.entry("plugins".to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "[plugins] must be a table".to_string())
}

/// Atomically updates `[plugins.<group>].enabled` in `config_path` across both Agent and Store
/// scopes, preserving all other operator settings and removing `group` from `[plugins].disabled`
/// when enabling.
pub fn set_plugin_groups_enabled(
    path: &Path,
    _scope: EntityScope,
    groups: &[String],
    enabled: bool,
) -> Result<Value, String> {
    let existing = load_config_json(path)?;
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| "config root must be a table/object".to_string())?;
    reject_legacy_plugin_config_keys(root, Some(path))?;
    let plugins_tbl = plugins_table_mut(root)?;

    let validated: Vec<&str> = groups
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| validate_group_config_key(s))
        .collect::<Result<_, _>>()?;

    for g in validated {
        match plugins_tbl.get_mut(g) {
            Some(Value::Object(obj)) => {
                obj.insert("enabled".to_string(), Value::Bool(enabled));
            }
            _ => {
                plugins_tbl.insert(g.to_string(), serde_json::json!({ "enabled": enabled }));
            }
        }
        if enabled {
            if let Some(arr) = plugins_tbl
                .get_mut("disabled")
                .and_then(Value::as_array_mut)
            {
                arr.retain(|v| v.as_str() != Some(g));
            }
        }
    }

    save_config_json(path, &next, Some(&existing))
}

/// Validates and atomically merges operator configuration parameters into `[plugins.<group>]`
/// across both Agent and Store scopes, preserving `enabled` and host policy keys and rejecting
/// invalid payloads against `config_schema` before touching disk. Passing `Value::Null` deletes
/// an optional parameter key.
pub fn set_plugin_group_config(
    path: &Path,
    scope: EntityScope,
    group: &str,
    patch: &serde_json::Map<String, Value>,
    config_schema: Option<&Value>,
) -> Result<Value, String> {
    let g = validate_group_config_key(group)?;
    if patch.contains_key("enabled") {
        return Err(
            "use the group toggle endpoint to change 'enabled', not config patch".to_string(),
        );
    }
    for key in patch.keys() {
        if PLUGIN_POLICY_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "use [plugins.{g}] policy configuration to change host key '{key}', not config patch"
            ));
        }
    }
    let existing = load_config_json(path)?;
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| "config root must be a table/object".to_string())?;
    reject_legacy_plugin_config_keys(root, Some(path))?;
    let plugins_tbl = plugins_table_mut(root)?;

    let mut entry = plugins_tbl
        .get(g)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut preserved_policy = serde_json::Map::new();
    for key in PLUGIN_POLICY_KEYS {
        if let Some(val) = entry.remove(*key) {
            preserved_policy.insert((*key).to_string(), val);
        }
    }
    for (k, v) in patch {
        if v.is_null() {
            entry.remove(k);
        } else {
            entry.insert(k.clone(), v.clone());
        }
    }
    let effective = Value::Object(entry.clone());
    if let Some(schema) = config_schema.filter(|s| s.is_object()) {
        validate_json_schema(schema, &effective)
            .map_err(|e| format!("invalid config for group '{g}' ({scope}): {e}"))?;
    }
    for (k, v) in preserved_policy {
        entry.insert(k, v);
    }
    plugins_tbl.insert(g.to_string(), Value::Object(entry));
    save_config_json(path, &next, Some(&existing))?;
    Ok(effective)
}

#[derive(Debug, Clone, Copy)]
pub struct DefaultPluginEntry {
    pub name: &'static str,
    pub embedded_manifest: &'static str,
    pub oop_toml: &'static str,
}

fn find_rel_in_dir(dir: &Path, rel: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(rel);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_rel_in_dir(&p, rel, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn write_if_changed_atomic(path: &Path, content: &str) -> Result<(), String> {
    let needs_write = match std::fs::read_to_string(path) {
        Ok(cur) => cur != content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if needs_write {
        write_file_atomic(path, content.as_bytes())?;
    }
    Ok(())
}

fn resolve_default_plugin_manifest(
    entry: &DefaultPluginEntry,
    extra_roots: &[&Path],
) -> Result<PathBuf, String> {
    let dir_name = match entry.name {
        "rbac" => "services",
        other => other,
    };
    let rel = format!("plugins/{dir_name}/plugin.toml");
    if let Some(srcdir) = std::env::var("TEST_SRCDIR").ok().filter(|s| !s.trim().is_empty()) {
        if let Some(found) = find_rel_in_dir(Path::new(&srcdir), &rel, 8) {
            return Ok(found);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let p = anc.join(&rel);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    for root in extra_roots {
        let p = root.join(&rel);
        if p.is_file() {
            return Ok(p);
        }
    }
    let dst = state_dir().join("plugins").join(entry.name).join("plugin.toml");
    write_if_changed_atomic(&dst, entry.embedded_manifest)?;
    Ok(dst)
}

/// Resolves or atomically materializes the manifest paths for a slice of built-in plugin entries.
pub fn resolve_default_plugin_manifests(
    entries: &[DefaultPluginEntry],
    extra_roots: &[&Path],
) -> Result<Vec<PathBuf>, String> {
    entries
        .iter()
        .map(|entry| resolve_default_plugin_manifest(entry, extra_roots))
        .collect()
}

fn toml_quote_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{s}\"")
}

/// Resolves or atomically materializes default plugin manifests and writes a unified
/// `[plugins]` bundle configuration file under `state_dir().join(filename)` (for both
/// `agent`-scoped and `store`-scoped entries, routed automatically by `plugin.toml`).
pub fn materialize_default_plugins_config(
    filename: &str,
    header: &str,
    entries: &[DefaultPluginEntry],
    extra_roots: &[&Path],
) -> Result<PathBuf, String> {
    let mut paths = Vec::with_capacity(entries.len());
    let mut sections = Vec::with_capacity(entries.len());
    for entry in entries {
        let manifest = resolve_default_plugin_manifest(entry, extra_roots)?;
        let quoted = toml_quote_path(&manifest);
        let oop = entry.oop_toml.trim();
        let oop_body = if oop.is_empty() { "grant_manifest = true" } else { oop };
        paths.push(quoted);
        sections.push(format!("[plugins.{}]\n{oop_body}", entry.name));
    }
    let body = format!(
        "{header}\n[plugins]\npaths = [{}]\n\n{}\n",
        paths.join(", "),
        sections.join("\n\n")
    );
    let cfg_path = state_dir().join(filename);
    write_if_changed_atomic(&cfg_path, &body)?;
    Ok(cfg_path)
}
