//! Pure TOML / JSON5 config-loading, path-resolution, atomic write, and loopback utilities.

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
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

/// Writes `content` to `path` atomically via a unique sibling temp file, `sync_all`, and rename.
pub fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, content, false)
}

pub fn write_file_atomic_mode(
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

pub fn resolve_path(raw: &str) -> Option<PathBuf> {
    resolve_path_with_roots(raw, &[])
}

/// Lexically folds `.` and `..` components on `path`.
///
/// When `jail_root` is `Some(root)`, confines traversal inside canonical `root`, canonicalizing
/// existing prefixes and rejecting `..` past `root` or after a missing segment.
pub fn fold_lex_path(path: &Path, jail_root: Option<&Path>) -> Result<PathBuf, String> {
    let cr = jail_root
        .map(|r| std::fs::canonicalize(r).map_err(|e| format!("root: {e}")))
        .transpose()?;
    let raw = path.to_string_lossy();
    let esc = || format!("Path '{raw}' escapes root");
    let (rel, mut cur) = match (&cr, jail_root) {
        (Some(cr), Some(r)) => {
            if path.is_absolute() && !path.starts_with(r) && !path.starts_with(cr) {
                return Err(esc());
            }
            (path.strip_prefix(r).or_else(|_| path.strip_prefix(cr)).unwrap_or(path), cr.clone())
        }
        _ => (path, PathBuf::new()),
    };
    let mut miss = cr.is_none();
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(root) = &cr {
                    if miss || &cur == root {
                        return Err(esc());
                    }
                    cur.pop();
                } else if cur
                    .components()
                    .next_back()
                    .is_some_and(|x| matches!(x, Component::Normal(_)))
                {
                    cur.pop();
                } else {
                    cur.push(c);
                }
            }
            Component::Normal(s) => {
                cur.push(s);
                if !miss {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(_) => {
                            cur = std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                            if cr.as_ref().is_some_and(|root| !cur.starts_with(root)) {
                                return Err(esc());
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => miss = true,
                        Err(e) => return Err(format!("{raw}: {e}")),
                    }
                }
            }
            _ if cr.is_some() => {}
            _ => cur.push(c),
        }
    }
    if cr.as_ref().is_some_and(|root| !cur.starts_with(root)) {
        return Err(esc());
    }
    Ok(cur)
}


pub use crate::plugin::manifest::reject_legacy_plugin_config_keys;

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

const MAX_SYMLINK_HOPS: usize = 16;

/// Normalizes `path` for physical identity comparison even when the final file or intermediate
/// directories do not exist yet.
pub fn normalize_physical_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let abs = fold_lex_path(path, None).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for seg in tail.into_iter().rev() {
                rebuilt.push(seg);
            }
            return fold_lex_path(&rebuilt, None).unwrap_or(rebuilt);
        }
        cur = parent;
    }
    abs
}

/// Follows symlinks on `path` (even when the final target does not exist yet).
pub fn resolve_symlink_target(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&cur)
                    .map_err(|e| format!("failed to read symlink {}: {e}", cur.display()))?;
                cur = if link.is_absolute() {
                    link
                } else {
                    cur.parent().unwrap_or_else(|| Path::new(".")).join(link)
                };
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => {
                return Err(format!("failed to stat config path {}: {e}", cur.display()));
            }
        }
    }
    Err(format!("too many symlink levels resolving {}", path.display()))
}

/// Returns `true` when `path` is an auto-generated `*.default.toml` bundle default under
/// `state_dir()` (or matches an explicitly protected bundle-default path).
pub fn is_bundle_default_config_path(path: &Path, extra_protected: &[PathBuf]) -> bool {
    let sd_norm = normalize_physical_path(&state_dir());
    let protected_norm: Vec<PathBuf> =
        extra_protected.iter().map(|p| normalize_physical_path(p)).collect();
    for candidate in [Some(path.to_path_buf()), resolve_symlink_target(path).ok()]
        .into_iter()
        .flatten()
    {
        let cand_norm = normalize_physical_path(&candidate);
        let is_default = cand_norm
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".default.toml"));
        if is_default && cand_norm.starts_with(&sd_norm) {
            return true;
        }
        if protected_norm.iter().any(|p| p == &cand_norm) {
            return true;
        }
    }
    false
}
