//! Pure TOML / JSON5 config-loading, path-resolution, and secret-redaction utilities.

pub mod assets;
pub mod guard;
pub mod patch;
pub mod redact;
mod resolve;
pub mod settings;
pub mod watch;

pub use crate::rpc::validate_json_schema;
pub use assets::{
    asset_allowed, asset_matches_patterns, canonical_root_check, discover_assets_from_paths,
    has_ext_ci, is_manifest_doc, resolve_asset_path, DiscoveredAsset,
};
pub use patch::{
    is_bundle_default_config_path, is_user_config_writable, parse_user_config_toml,
    patch_user_config_toml, read_user_config_raw, redact_user_config_toml, resolve_symlink_target,
    sha256_hex, PatchOptions, RawUserConfigFile, SettingDiagnostic, SettingsErrorCode,
    SettingsPatchError, SettingsPatchOp, SettingsPatchOutcome, SettingsPatchRequest,
    EMPTY_CONFIG_SHA256, MAX_SECRET_VALUE_BYTES, MAX_SETTINGS_PATCH_OPS, MAX_USER_CONFIG_BYTES,
};
pub use redact::{is_sensitive_key_name, redact_json, redact_json_with_extra_keys, redact_secrets};
pub use resolve::{fold_lex_path, resolve_path};
pub use settings::{
    build_config_provenance, build_settings_snapshot, canonical_value_eq, format_setting_segment,
    insert_segments, is_secret_setting_key, join_setting_path, lookup_segments,
    scrub_nested_secrets, split_setting_path, BootSettingsSnapshot, CliSettingsOverrides,
    ConfigProvenance,
    ProvenanceLayerKind, ReloadMode, ResolvedFieldProvenance, ResolvedSettingTarget, SecretSource,
    SecretState, SettingControlKind, SettingDoor, SettingFieldSpec, SettingFieldView, SettingOwner,
    SettingOwnerKind, SettingSource, SettingsCatalog, SettingsCategory, SettingsFileView,
    SettingsLayerInput, SettingsSectionSpec, SettingsSectionView, SettingsSnapshot,
    SnapshotBuildParams,
};
pub use watch::{
    combine_stat_keys, file_stat_key, ConfigWatch, FileStatKey, WatchEvent, DEFAULT_WATCH_DEBOUNCE,
};

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub const TRUSTED_CONFIG_PATH: &str = "config_path";
pub const TRUSTED_TIMEOUT_SECS: &str = "timeout_secs";
pub const TRUSTED_TRACE_ID: &str = "trace_id";
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;

pub fn config_path(trusted: &BTreeMap<String, Value>) -> Option<PathBuf> {
    trusted.get(TRUSTED_CONFIG_PATH).and_then(Value::as_str).map(PathBuf::from)
}
pub fn timeout_secs(trusted: &BTreeMap<String, Value>) -> u64 {
    trusted.get(TRUSTED_TIMEOUT_SECS).and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_SECS)
}
pub fn trace_id(trusted: &BTreeMap<String, Value>) -> Option<&str> {
    trusted.get(TRUSTED_TRACE_ID).and_then(Value::as_str)
}

pub fn resolve_path_with_roots(raw: &str, roots: &[(&str, &Path)]) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let Some(p) = roots.iter().find_map(|&(pfx, r)| s.strip_prefix(pfx).map(|t| r.join(t))) {
        return Some(p);
    }
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}
fn is_json_ext(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "json" || e == "jsonc")
}
fn parse_cfg<T: DeserializeOwned>(p: &Path, raw: &str) -> Result<T, String> {
    if is_json_ext(p) {
        json5::from_str(raw).map_err(|e| format!("invalid JSON5 in {}: {e}", p.display()))
    } else {
        toml::from_str(raw).map_err(|e| format!("invalid TOML in {}: {e}", p.display()))
    }
}
pub fn parse_config_str(format: Option<&str>, raw: &str) -> Result<Value, String> {
    let val: Value = match format.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("json" | "jsonc") => json5::from_str(raw).map_err(|e| format!("invalid JSON5: {e}"))?,
        _ => toml::from_str(raw).map_err(|e| format!("invalid TOML: {e}"))?,
    };
    if !val.is_object() {
        return Err("config root must be a table/object".into());
    }
    Ok(val)
}
pub fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let val: Value = parse_cfg(path, &raw)?;
    if !val.is_object() {
        return Err(format!("config root in {} must be a table/object", path.display()));
    }
    Ok(val)
}
fn strip_json_nulls(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if !v.is_null() {
                    out.insert(k.clone(), strip_json_nulls(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_json_nulls).collect()),
        other => other.clone(),
    }
}
pub fn render_config_toml(val: &Value) -> Result<String, String> {
    if !val.is_object() {
        return Err("config root must be a table/object".into());
    }
    let clean = strip_json_nulls(val);
    toml::to_string_pretty(&clean).map_err(|e| format!("TOML serialization error: {e}"))
}
fn is_redacted_placeholder(s: &str) -> bool {
    s == "[REDACTED]" || s == "[REDACTED_PRIVATE_KEY]"
}
pub fn find_unresolved_redacted(val: &Value, path: &str) -> Option<String> {
    match val {
        Value::String(s) if is_redacted_placeholder(s) => {
            Some(if path.is_empty() { "<root>".into() } else { path.into() })
        }
        Value::Object(map) => {
            for (k, v) in map {
                let next_path = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                if let Some(hit) = find_unresolved_redacted(v, &next_path) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(items) => {
            for (idx, v) in items.iter().enumerate() {
                let next_path = format!("{path}[{idx}]");
                if let Some(hit) = find_unresolved_redacted(v, &next_path) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}
pub fn restore_redacted_secrets(next: &Value, existing: &Value) -> Value {
    match (next, existing) {
        (Value::String(s), Value::String(_)) if is_redacted_placeholder(s) => existing.clone(),
        (Value::Object(nm), Value::Object(em)) => {
            let mut out = serde_json::Map::with_capacity(nm.len());
            for (k, nv) in nm {
                let resolved = match em.get(k) {
                    Some(ev) => restore_redacted_secrets(nv, ev),
                    None => nv.clone(),
                };
                out.insert(k.clone(), resolved);
            }
            Value::Object(out)
        }
        (Value::Array(na), Value::Array(ea)) => Value::Array(
            na.iter()
                .enumerate()
                .map(|(i, nv)| match ea.get(i) {
                    Some(ev) => restore_redacted_secrets(nv, ev),
                    None => nv.clone(),
                })
                .collect(),
        ),
        _ => next.clone(),
    }
}
pub fn save_config_json(
    path: &Path,
    next: &Value,
    existing: Option<&Value>,
) -> Result<Value, String> {
    if !next.is_object() {
        return Err("config root must be a table/object".into());
    }
    let disk_existing = match existing {
        Some(v) => v.clone(),
        None => load_config_json(path).unwrap_or_else(|_| Value::Object(serde_json::Map::new())),
    };
    let merged = strip_json_nulls(&restore_redacted_secrets(next, &disk_existing));
    if let Some(bad_path) = find_unresolved_redacted(&merged, "") {
        return Err(format!(
            "unresolved [REDACTED] placeholder at '{bad_path}': enter a real value or remove the key"
        ));
    }
    let rendered = if is_json_ext(path) {
        serde_json::to_string_pretty(&merged)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .map_err(|e| format!("JSON serialization error: {e}"))?
    } else {
        render_config_toml(&merged)?
    };
    write_file_atomic(path, rendered.as_bytes())?;
    Ok(merged)
}

fn validate_group_config_key(raw: &str) -> Result<&str, String> {
    let g = raw.trim();
    if g.is_empty() {
        return Err("plugin group name must not be empty".to_string());
    }
    if crate::plugin::RESERVED_PLUGINS_TABLE_KEYS.contains(&g) {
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

/// Rejects legacy `[plugins.oop]`, `[store.plugins]`, and `[stores.<alias>.plugins.oop]`
/// sections with an actionable migration message pointing to the unified `[plugins]` table.
pub fn reject_legacy_plugin_config_keys(
    root: &serde_json::Map<String, Value>,
    path: Option<&Path>,
) -> Result<(), String> {
    let in_path = path.map(|p| format!(" in {}", p.display())).unwrap_or_default();
    if root
        .get("plugins")
        .and_then(Value::as_object)
        .and_then(|p| p.get("oop"))
        .is_some_and(|v| !v.is_null())
    {
        return Err(format!(
            "legacy [plugins.oop] section is no longer supported{in_path}; move entries directly under [plugins.<name>]"
        ));
    }
    if root
        .get("store")
        .and_then(Value::as_object)
        .and_then(|s| s.get("plugins"))
        .is_some_and(|v| !v.is_null())
    {
        return Err(format!(
            "legacy [store.plugins] section is no longer supported{in_path}; move entries under [plugins] (routed automatically by plugin.toml scope)"
        ));
    }
    if let Some(stores) = root.get("stores").and_then(Value::as_object) {
        for (alias, st) in stores {
            if st
                .get("plugins")
                .and_then(Value::as_object)
                .and_then(|p| p.get("oop"))
                .is_some_and(|v| !v.is_null())
            {
                return Err(format!(
                    "legacy [stores.{alias}.plugins.oop] section is no longer supported{in_path}; move entries under [stores.{alias}.plugins.<name>]"
                ));
            }
        }
    }
    Ok(())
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
    _scope: crate::plugin::EntityScope,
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
    scope: crate::plugin::EntityScope,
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
        if crate::plugin::PLUGIN_POLICY_KEYS.contains(&key.as_str()) {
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
    for key in crate::plugin::PLUGIN_POLICY_KEYS {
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

/// Writes `content` to `path` atomically via a unique sibling temp file, `sync_all`, and rename.
pub fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, content, false)
}

pub(crate) fn write_file_atomic_mode(
    path: &Path,
    content: &[u8],
    force_0600: bool,
) -> Result<(), String> {
    use std::io::Write as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    let target_mode: u32 = {
        use std::os::unix::fs::PermissionsExt;
        if force_0600 {
            0o600
        } else {
            std::fs::metadata(path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o600)
        }
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    if let Err(e) = (|| -> std::io::Result<()> {
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(target_mode))?;
        }
        file.sync_all()?;
        Ok(())
    })() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}
pub fn parse_toml_str<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    toml::from_str(raw).map_err(|e| format!("invalid TOML: {e}"))
}

pub fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_cfg(path, &raw)
}
pub fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let root = parse_cfg::<Value>(path, &raw)?;
    let found = root
        .get(key)
        .or_else(|| key.split('.').try_fold(&root, |cur, seg| cur.get(seg)));
    match found {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}
fn xdg(env: &str, fb: Option<PathBuf>, def: &str, sub: &str) -> PathBuf {
    std::env::var_os(env)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fb)
        .unwrap_or_else(|| PathBuf::from(def))
        .join(sub)
}
pub fn default_config_path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml")
}
pub fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| Some(default_config_path()).filter(|p| p.exists()))
}
pub fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg("XDG_STATE_HOME", fb, "/tmp", "impromptu")
}
/// Resolves the sibling `traces.db` path adjacent to a Store file path.
pub fn traces_db_path_for_store(store_path: &Path) -> PathBuf {
    sibling_db_path_for_store(store_path, "traces.db")
}
/// Resolves a sibling SQLite database path adjacent to a Store file path.
pub fn sibling_db_path_for_store(store_path: &Path, filename: &str) -> PathBuf {
    match store_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(filename),
        _ if store_path.as_os_str().is_empty() => state_dir().join(filename),
        _ => PathBuf::from(filename),
    }
}
pub fn append_system_prompt(sys: &mut String, extra: impl AsRef<str>) {
    let s = extra.as_ref().trim();
    if !s.is_empty() {
        if !sys.trim().is_empty() {
            sys.push_str("\n\n");
        }
        sys.push_str(s);
    }
}

pub fn opt_trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn is_child_agent_process(trusted: &BTreeMap<String, Value>) -> bool {
    trusted.contains_key("spawn_id")
        || std::env::var("IMP_PARENT_AGENT_ID").ok().and_then(|s| opt_trimmed(Some(&s))).is_some()
        || std::env::var("IMP_SPAWN_DEPTH")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .is_some_and(|d| d > 0)
}

pub fn match_role_iter<'a, I, T>(entries: I, role: Option<&str>) -> Option<&'a T>
where
    I: IntoIterator<Item = (&'a String, &'a T)>,
{
    let rk = role.map(str::trim).filter(|s| !s.is_empty())?;
    let mut ci_match = None;
    for (k, v) in entries {
        if k == rk {
            return Some(v);
        }
        if ci_match.is_none() && k.eq_ignore_ascii_case(rk) {
            ci_match = Some(v);
        }
    }
    ci_match
}

pub fn match_role_entry<'a, T>(
    roles: &'a BTreeMap<String, T>,
    role: Option<&str>,
) -> Option<&'a T> {
    match_role_iter(roles.iter(), role)
}

pub fn resolve_role_and_swarm_models(
    root: &Value,
    path: &Path,
    role: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let check = |lbl: &str, v: Option<&str>| match v {
        Some(s) if s.trim().is_empty() => {
            Err(format!("invalid {lbl} in {}: must not be empty", path.display()))
        }
        Some(s) => Ok(Some(s.trim().to_string())),
        None => Ok(None),
    };
    let swarm_m = check("swarm.model", root.get("swarm").and_then(|s| s["model"].as_str()))?;
    let mut role_m = None;
    if let Some(rmap) = root.get("roles").and_then(Value::as_object) {
        let mut exact = None;
        let mut ci = None;
        let rk = role.map(str::trim).filter(|s| !s.is_empty());
        for (n, rc) in rmap {
            let m = check(&format!("model for roles.{n}"), rc["model"].as_str())?;
            if let Some(k) = rk {
                if n == k {
                    exact = Some(m);
                } else if ci.is_none() && n.eq_ignore_ascii_case(k) {
                    ci = Some(m);
                }
            }
        }
        role_m = exact.or(ci).flatten();
    }
    Ok((role_m, swarm_m))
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

/// Returns `true` when `manifest_toml` declares `scope = "store"` either at top-level or on any
/// `[[groups]]` entry.
pub fn manifest_declares_store_scope(manifest_toml: &str) -> bool {
    let Ok(v) = toml::from_str::<toml::Value>(manifest_toml) else {
        return false;
    };
    if v.get("scope")
        .and_then(toml::Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
    {
        return true;
    }
    v.get("groups")
        .and_then(toml::Value::as_array)
        .is_some_and(|groups| {
            groups.iter().any(|g| {
                g.get("scope")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
            })
        })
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


pub fn strip_brackets(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = strip_brackets(host);
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub fn is_loopback_addr(addr: &str) -> bool {
    let t = addr.trim();
    t.parse::<std::net::SocketAddr>().is_ok_and(|sa| sa.ip().is_loopback())
        || t.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && is_loopback_host(h))
}
