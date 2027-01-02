//! Operator `[plugins.<group>]` mutation helpers and default bundle manifest materialization.

use crate::blobs::sha256_hex;
use crate::local_io::config::{load_config_json, save_config_json, state_dir, write_file_atomic};
use impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys;
use impromptu_core::contracts::EntityScope;
use impromptu_core::plugin::{PLUGIN_POLICY_KEYS, RESERVED_PLUGINS_TABLE_KEYS};
use impromptu_core::rpc::validate_json_schema;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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

fn non_empty_config_str(root: &serde_json::Map<String, Value>, path: &[&str]) -> Option<String> {
    let (&first, rest) = path.split_first()?;
    let mut cur = root.get(first)?;
    for key in rest {
        cur = cur.get(*key)?;
    }
    cur.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Returns the provider scheme prefix before the first `:` or `/` in `model` (or `model` itself).
pub fn model_scheme(model: &str) -> &str {
    match model.find([':', '/']) {
        Some(idx) if idx > 0 => &model[..idx],
        _ => model,
    }
}

/// Reads `[models].default` from a merged config root when set to a non-empty string.
pub fn read_models_default(root: &serde_json::Map<String, Value>) -> Option<String> {
    non_empty_config_str(root, &["models", "default"])
}

/// Reads the effective explicit default model from a merged config root, matching supervisor
/// precedence (`[agents.lead].model` > `[models].default` > `[agent].model` > `model`).
pub fn read_explicit_default_model(root: &serde_json::Map<String, Value>) -> Option<String> {
    for path in [
        &["agents", "lead", "model"][..],
        &["models", "default"][..],
        &["agent", "model"][..],
        &["model"][..],
    ] {
        if let Some(m) = non_empty_config_str(root, path) {
            return Some(m);
        }
    }
    None
}

/// Atomically sets or clears `[models].default` in `path`, preserving all unrelated operator
/// settings. When `update_existing_lead` is `true` and `[agents.lead].model` is already set, it is
/// updated (or removed when `model` is `None`) in the same write so the supervised `lead` agent
/// follows the newly chosen default. Returns `Ok(true)` only when the file changed.
pub fn set_default_model(
    path: &Path,
    model: Option<&str>,
    update_existing_lead: bool,
) -> Result<bool, String> {
    let existing = load_config_json(path)?;
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| "config root must be a table/object".to_string())?;
    reject_legacy_plugin_config_keys(root, Some(path))?;

    match model {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("default model must not be empty".to_string());
            }
            let models_tbl = root
                .entry("models".to_string())
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .ok_or_else(|| "[models] must be a table".to_string())?;
            models_tbl.insert("default".to_string(), Value::String(trimmed.to_string()));
            if update_existing_lead {
                if let Some(lead_tbl) = root
                    .get_mut("agents")
                    .and_then(Value::as_object_mut)
                    .and_then(|a| a.get_mut("lead"))
                    .and_then(Value::as_object_mut)
                {
                    if lead_tbl
                        .get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        lead_tbl.insert("model".to_string(), Value::String(trimmed.to_string()));
                    }
                }
            }
        }
        None => {
            let mut drop_models = false;
            if let Some(models_tbl) = root.get_mut("models").and_then(Value::as_object_mut) {
                models_tbl.remove("default");
                drop_models = models_tbl.is_empty();
            }
            if drop_models {
                root.remove("models");
            }
            if update_existing_lead {
                if let Some(lead_tbl) = root
                    .get_mut("agents")
                    .and_then(Value::as_object_mut)
                    .and_then(|a| a.get_mut("lead"))
                    .and_then(Value::as_object_mut)
                {
                    lead_tbl.remove("model");
                }
            }
        }
    }

    if next == existing {
        return Ok(false);
    }
    save_config_json(path, &next, Some(&existing))?;
    Ok(true)
}

/// Atomically sets `[models].default` in `path` only when no explicit default model is already
/// configured in `path`. Returns `Ok(true)` only when a new default was written.
pub fn ensure_default_model_if_unset(path: &Path, model: &str) -> Result<bool, String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err("default model must not be empty".to_string());
    }
    let existing = load_config_json(path)?;
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| "config root must be a table/object".to_string())?;
    if read_explicit_default_model(root).is_some() {
        return Ok(false);
    }
    reject_legacy_plugin_config_keys(root, Some(path))?;
    let models_tbl = root
        .entry("models".to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "[models] must be a table".to_string())?;
    models_tbl.insert("default".to_string(), Value::String(trimmed.to_string()));
    save_config_json(path, &next, Some(&existing))?;
    Ok(true)
}

#[derive(Debug, Clone, Copy)]
pub struct DefaultPluginEntry {
    pub name: &'static str,
    pub embedded_manifest: &'static str,
    pub oop_toml: &'static str,
}

const MATERIALIZED_MANIFESTS_DIR: &str = "plugin_manifests";
const MANIFEST_DIGEST_HEX_LEN: usize = 24;
const STALE_DIGEST_RETAIN_COUNT: usize = 16;
const STALE_DIGEST_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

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

fn write_if_changed_atomic(path: &Path, content: &str) -> Result<bool, String> {
    let needs_write = match std::fs::read(path) {
        Ok(cur) => cur.as_slice() != content.as_bytes(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if needs_write {
        write_file_atomic(path, content.as_bytes())?;
    }
    Ok(needs_write)
}

fn is_digest_dir_name(name: &str) -> bool {
    name.len() == MANIFEST_DIGEST_HEX_LEN
        && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn prune_stale_manifest_digests(
    plugin_dir: &Path,
    plugin_name: &str,
    active_digest: &str,
    now: SystemTime,
) {
    let Ok(rd) = std::fs::read_dir(plugin_dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf, SystemTime)> = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_digest_dir_name(&name) {
            continue;
        }
        let path = entry.path();
        let manifest_path = path.join("plugins").join(plugin_name).join("plugin.toml");
        let mtime = std::fs::metadata(&manifest_path)
            .and_then(|m| m.modified())
            .or_else(|_| entry.metadata().and_then(|m| m.modified()))
            .unwrap_or(now);
        entries.push((name, path, mtime));
    }
    if entries.len() <= STALE_DIGEST_RETAIN_COUNT {
        return;
    }
    entries.sort_by(|a, b| {
        let a_active = a.0 == active_digest;
        let b_active = b.0 == active_digest;
        b_active.cmp(&a_active).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0))
    });
    for (name, path, mtime) in entries.into_iter().skip(STALE_DIGEST_RETAIN_COUNT) {
        if name == active_digest {
            continue;
        }
        if now.duration_since(mtime).is_ok_and(|age| age >= STALE_DIGEST_MAX_AGE) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn materialize_fallback_manifest_in(
    base_state_dir: &Path,
    entry: &DefaultPluginEntry,
) -> Result<PathBuf, String> {
    let digest_full = sha256_hex(entry.embedded_manifest.as_bytes());
    let digest = &digest_full[..MANIFEST_DIGEST_HEX_LEN];
    let plugin_dir = base_state_dir.join(MATERIALIZED_MANIFESTS_DIR).join(entry.name);
    let dst = plugin_dir
        .join(digest)
        .join("plugins")
        .join(entry.name)
        .join("plugin.toml");
    if write_if_changed_atomic(&dst, entry.embedded_manifest)? {
        prune_stale_manifest_digests(&plugin_dir, entry.name, digest, SystemTime::now());
    }
    Ok(dst)
}

fn default_plugin_manifest_rels(name: &str) -> Vec<String> {
    match name {
        "agents" => vec!["agent/plugin.toml".to_string()],
        "store" => vec!["state/store/plugin.toml".to_string()],
        "postgres_store" => vec!["state/postgres/plugin.toml".to_string()],
        "store_http" => vec!["state/http/plugin.toml".to_string()],
        other => {
            let dir_name = if other == "rbac" { "services" } else { other };
            vec![
                format!("packages/{dir_name}/plugin.toml"),
                format!("plugins/{dir_name}/plugin.toml"),
            ]
        }
    }
}

fn resolve_default_plugin_manifest_in(
    entry: &DefaultPluginEntry,
    test_srcdir: Option<&Path>,
    current_exe: Option<&Path>,
    extra_roots: &[&Path],
    fallback_state_dir: &Path,
) -> Result<PathBuf, String> {
    let rels = default_plugin_manifest_rels(entry.name);
    if let Some(srcdir) = test_srcdir {
        for rel in &rels {
            if let Some(found) = find_rel_in_dir(srcdir, rel, 8) {
                return Ok(found);
            }
        }
    }
    if let Some(exe) = current_exe {
        for anc in exe.ancestors() {
            for rel in &rels {
                let p = anc.join(rel);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
    }
    for root in extra_roots {
        for rel in &rels {
            let p = root.join(rel);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    materialize_fallback_manifest_in(fallback_state_dir, entry)
}

fn resolve_default_plugin_manifest(
    entry: &DefaultPluginEntry,
    extra_roots: &[&Path],
) -> Result<PathBuf, String> {
    let srcdir = std::env::var("TEST_SRCDIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    resolve_default_plugin_manifest_in(
        entry,
        srcdir.as_deref(),
        exe.as_deref(),
        extra_roots,
        &state_dir(),
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_bridge::{
        is_retired_builtin_record, list_plugins, prune_retired_builtin_plugins,
        seed_plugins_into_store,
    };
    use crate::local_io::plugin_fs::discover_config_root_and_builtin_plugins_tolerant;
    use impromptu_core::state::Caller;
    use std::collections::BTreeSet;

    fn make_entry(name: &'static str, embedded_manifest: &'static str) -> DefaultPluginEntry {
        DefaultPluginEntry { name, embedded_manifest, oop_toml: "" }
    }

    #[test]
    fn mixed_version_legacy_coexistence_and_store_upgrade_stability() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let v1_toml = "name = \"sample\"\nversion = \"0.1.0\"\nallow = [\"tools\"]\n";
        let v2_toml =
            "name = \"sample\"\nversion = \"0.2.0\"\ndefault_enabled = false\nallow = [\"tools\", \"skills\"]\n";

        let p1 = materialize_fallback_manifest_in(base, &make_entry("sample", v1_toml)).unwrap();
        let p2 = materialize_fallback_manifest_in(base, &make_entry("sample", v2_toml)).unwrap();
        assert_ne!(p1, p2);
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), v1_toml);
        assert_eq!(std::fs::read_to_string(&p2).unwrap(), v2_toml);

        // Simulate legacy binary persisting state_dir()/plugins/sample in Store.
        let empty_cfg = base.join("empty.toml");
        std::fs::write(&empty_cfg, "").unwrap();
        let legacy_dir = base.join("packages/sample");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join("plugin.toml"), v1_toml).unwrap();
        let legacy_report = discover_config_root_and_builtin_plugins_tolerant(
            Some(&empty_cfg),
            &[],
            std::slice::from_ref(&legacy_dir),
        );
        assert_eq!(legacy_report.plugins.len(), 1);

        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let caller = Caller::new("human:owner");
        seed_plugins_into_store(&store, &caller, &legacy_report.plugins).unwrap();
        let initial_rows = list_plugins(&store).unwrap();
        assert_eq!(initial_rows.len(), 1);
        assert_eq!(initial_rows[0].version, 1);

        // Upgrade host to content-addressed v2 path: updates path once and is never pruned.
        let v2_root = p2.parent().unwrap().to_path_buf();
        assert_eq!(v2_root.file_name().and_then(|s| s.to_str()), Some("sample"));
        assert!(p2.ends_with(Path::new("plugins/sample/plugin.toml")));
        let builtin_roots = vec![p2.clone()];
        let v2_report = discover_config_root_and_builtin_plugins_tolerant(
            Some(&empty_cfg),
            &[],
            &builtin_roots,
        );
        assert_eq!(v2_report.plugins.len(), 1);

        seed_plugins_into_store(&store, &caller, &v2_report.plugins).unwrap();
        let pruned =
            prune_retired_builtin_plugins(&store, &caller, &v2_report.plugins, &builtin_roots)
                .unwrap();
        assert_eq!(pruned, 0);

        let upgraded = list_plugins(&store).unwrap();
        assert_eq!(upgraded.len(), 1);
        assert_eq!(upgraded[0].version, 2);
        assert_eq!(upgraded[0].path, v2_root.to_string_lossy());
        assert!(!is_retired_builtin_record(
            &upgraded[0].record,
            &BTreeSet::from(["sample".to_string()]),
            &builtin_roots,
        ));
        assert!(!is_retired_builtin_record(&upgraded[0].record, &BTreeSet::new(), &builtin_roots));

        // Legacy binary overwrites state_dir()/plugins/sample/plugin.toml with older manifest;
        // content-addressed v2 manifest is untouched and re-seeding produces 0 extra table_puts.
        std::fs::write(legacy_dir.join("plugin.toml"), "name = \"sample\"\nallow = [\"tools\"]\n")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&p2).unwrap(), v2_toml);

        let v2_report_again = discover_config_root_and_builtin_plugins_tolerant(
            Some(&empty_cfg),
            &[],
            &builtin_roots,
        );
        seed_plugins_into_store(&store, &caller, &v2_report_again.plugins).unwrap();
        let pruned_again = prune_retired_builtin_plugins(
            &store,
            &caller,
            &v2_report_again.plugins,
            &builtin_roots,
        )
        .unwrap();
        assert_eq!(pruned_again, 0);

        let final_rows = list_plugins(&store).unwrap();
        assert_eq!(final_rows.len(), 1);
        assert_eq!(final_rows[0].version, 2, "legacy overwrite must not trigger table_put churn");
    }

    #[test]
    fn idempotent_hit_and_atomic_corruption_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let body = "name = \"repairable\"\nversion = \"0.1.0\"\n";
        let entry = make_entry("repairable", body);

        let p = materialize_fallback_manifest_in(base, &entry).unwrap();
        let meta_before = std::fs::metadata(&p).unwrap();

        // Identical bytes: no rewrite (mtime & inode preserved, zero temp leftovers).
        let p_again = materialize_fallback_manifest_in(base, &entry).unwrap();
        assert_eq!(p_again, p);
        let meta_after = std::fs::metadata(&p).unwrap();
        assert_eq!(meta_after.modified().unwrap(), meta_before.modified().unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(meta_after.ino(), meta_before.ino());
        }

        // Truncate/corrupt on disk -> repaired atomically on next materialization.
        std::fs::write(&p, b"").unwrap();
        let p_fixed = materialize_fallback_manifest_in(base, &entry).unwrap();
        assert_eq!(p_fixed, p);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), body);

        // Non-UTF8 corruption -> repaired atomically without returning a read error.
        std::fs::write(&p, [0xff_u8, 0xfe, 0x00]).unwrap();
        materialize_fallback_manifest_in(base, &entry).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), body);

        let leftovers: Vec<_> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn stale_digest_pruning_respects_count_age_active_and_legacy_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let plugin_name = "prunable";
        let plugin_dir = base.join(MATERIALIZED_MANIFESTS_DIR).join(plugin_name);
        let legacy_file = base.join("plugins").join(plugin_name).join("plugin.toml");
        let legacy_skill = base.join("plugins").join(plugin_name).join("skills/note.md");
        std::fs::create_dir_all(legacy_skill.parent().unwrap()).unwrap();
        std::fs::write(&legacy_file, "legacy").unwrap();
        std::fs::write(&legacy_skill, "skill").unwrap();

        // Create 18 digest directories plus one non-digest sibling directory.
        let mut digests = Vec::new();
        for i in 0..18u32 {
            let body = format!("name = \"{plugin_name}\"\nversion = \"0.1.{i}\"\n");
            let d = sha256_hex(body.as_bytes())[..MANIFEST_DIGEST_HEX_LEN].to_string();
            let mp = plugin_dir
                .join(&d)
                .join("plugins")
                .join(plugin_name)
                .join("plugin.toml");
            write_file_atomic(&mp, body.as_bytes()).unwrap();
            digests.push(d);
        }
        let non_digest = plugin_dir.join("keep-custom");
        std::fs::create_dir_all(&non_digest).unwrap();

        // 1. Fresh entries (age < 14 days): nothing pruned even though 18 > 16.
        let now = SystemTime::now();
        prune_stale_manifest_digests(&plugin_dir, plugin_name, &digests[17], now);
        for d in &digests {
            assert!(plugin_dir.join(d).is_dir(), "fresh digest {d} must not be pruned");
        }

        // 2. Simulate 15 days passing: keep 16 (including active digest) and prune 2 oldest.
        let future = now + STALE_DIGEST_MAX_AGE + Duration::from_secs(60);
        // Pin digests[0] as active so even if it has the oldest mtime it is never deleted.
        let active = &digests[0];
        prune_stale_manifest_digests(&plugin_dir, plugin_name, active, future);
        assert!(plugin_dir.join(active).is_dir(), "active digest must never be deleted");
        let remaining: Vec<_> = digests.iter().filter(|d| plugin_dir.join(d).is_dir()).collect();
        assert_eq!(remaining.len(), STALE_DIGEST_RETAIN_COUNT);

        // 3. Re-running when <= 16 digests remain deletes nothing even when all are > 14 days old.
        prune_stale_manifest_digests(&plugin_dir, plugin_name, active, future);
        let remaining_after: Vec<_> =
            digests.iter().filter(|d| plugin_dir.join(d).is_dir()).collect();
        assert_eq!(remaining_after.len(), STALE_DIGEST_RETAIN_COUNT);

        // 4. Non-digest siblings and state_dir()/plugins/ remain untouched.
        assert!(non_digest.is_dir());
        assert_eq!(std::fs::read_to_string(&legacy_file).unwrap(), "legacy");
        assert_eq!(std::fs::read_to_string(&legacy_skill).unwrap(), "skill");
    }

    #[test]
    fn resolve_default_plugin_manifest_finds_relocated_agent_and_state_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let fallback = tmp.path().join("state_fallback");
        let cases = [
            ("agents", "agent/plugin.toml"),
            ("store", "state/store/plugin.toml"),
            ("postgres_store", "state/postgres/plugin.toml"),
            ("store_http", "state/http/plugin.toml"),
            ("rbac", "packages/services/plugin.toml"),
            ("fs", "packages/fs/plugin.toml"),
        ];
        for (name, rel) in cases {
            let path = repo.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("name = \"{name}\"\nversion = \"0.1.0\"\n")).unwrap();
            let entry = make_entry(name, "name = \"fallback\"\nversion = \"0.1.0\"\n");
            let got = resolve_default_plugin_manifest_in(
                &entry,
                None,
                None,
                &[repo.as_path()],
                &fallback,
            )
            .unwrap();
            assert_eq!(got, path, "expected {name} to resolve to {rel}");
        }
        assert!(!fallback.exists(), "on-disk manifests must not trigger fallback materialization");

        // TEST_SRCDIR discovery also locates nested agent/plugin.toml.
        let agents_entry = make_entry("agents", "name = \"agents\"\nversion = \"0.1.0\"\n");
        let via_srcdir = resolve_default_plugin_manifest_in(
            &agents_entry,
            Some(tmp.path()),
            None,
            &[],
            &fallback,
        )
        .unwrap();
        assert_eq!(via_srcdir, repo.join("agent/plugin.toml"));

        // Missing on-disk manifest still materializes into the fallback state dir.
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let via_fallback = resolve_default_plugin_manifest_in(
            &agents_entry,
            None,
            None,
            &[empty.as_path()],
            &fallback,
        )
        .unwrap();
        assert!(via_fallback.starts_with(&fallback));
    }
}
