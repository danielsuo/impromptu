//! Self-contained host config-file I/O, atomic writes, shell-expanded path resolution, and
//! physical/symlink path helpers (`specs/packages.md` §§2.1, 7.3 `W4.1a`).
//!
//! Pure parsing, rendering, and `[REDACTED]`-secret restoration reuse
//! [`impromptu_core::pkg::runtime`] so `imp/src/runtime/` stays free of legacy `core` I/O modules.

use super::config_provider::{current_spawn_lineage, default_config_path, default_state_dir};
use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, prepare_merged_config_for_save, ConfigFormat,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_SYMLINK_HOPS: usize = 16;

/// Expands `~` and `$VAR` / `${VAR}` in `raw`, then maps matching `roots` prefixes (or `//` via
/// `IMP_REPO_ROOT`). Returns `None` when `raw` is empty or whitespace-only.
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
    if let Some(p) = roots
        .iter()
        .find_map(|&(pfx, r)| s.strip_prefix(pfx).map(|t| r.join(t)))
    {
        return Some(p);
    }
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}

/// Expands `raw` using [`resolve_path_with_roots`] with no extra prefix roots.
pub fn resolve_path(raw: &str) -> Option<PathBuf> {
    resolve_path_with_roots(raw, &[])
}

/// Returns `explicit` when supplied, or [`default_config_path`] when it exists on disk.
pub fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| Some(default_config_path()).filter(|p| p.exists()))
}

fn parse_cfg_value(path: &Path, raw: &str) -> Result<Value, String> {
    let format = ConfigFormat::from_path(path);
    parse_config_str(Some(format.as_str()), raw).map_err(|e| format!("{}: {e}", path.display()))
}

fn parse_cfg<T: DeserializeOwned>(path: &Path, raw: &str) -> Result<T, String> {
    let format = ConfigFormat::from_path(path);
    if format.is_json() {
        let val = parse_cfg_value(path, raw)?;
        serde_json::from_value(val)
            .map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))
    } else {
        toml::from_str(raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))
    }
}

/// Loads a TOML or JSON/JSONC config file into a JSON object, returning `{}` when missing or
/// whitespace-only.
pub fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    parse_cfg_value(path, &raw)
}

/// Validates `next`, restores `[REDACTED]` placeholders against `existing` (or the existing file
/// on disk, failing closed if it is unreadable or corrupt), and writes atomically to `path`.
pub fn save_config_json(
    path: &Path,
    next: &Value,
    existing: Option<&Value>,
) -> Result<Value, String> {
    let format = ConfigFormat::from_path(path);
    let loaded_existing;
    let base = match existing {
        Some(v) => v,
        None => {
            loaded_existing = load_config_json(path).map_err(|e| {
                format!(
                    "failed to load existing config {} before save: {e}",
                    path.display()
                )
            })?;
            &loaded_existing
        }
    };
    let (merged, rendered) = prepare_merged_config_for_save(next, base, format)?;
    write_file_atomic(path, rendered.as_bytes())?;
    Ok(merged)
}

/// Writes `content` to `path` atomically via a unique sibling temp file, `sync_all`, and rename.
pub fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, content, false)
}

/// Writes `content` to `path` atomically via a unique sibling temp file, `sync_all`, and rename,
/// optionally forcing mode `0o600` on Unix (otherwise preserving an existing file's mode bits and
/// defaulting new files to `0o600`).
pub fn write_file_atomic_mode(
    path: &Path,
    content: &[u8],
    force_0600: bool,
) -> Result<(), String> {
    let raw_name = path.file_name().ok_or_else(|| {
        format!(
            "cannot atomically write path without a file name: '{}'",
            path.display()
        )
    })?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
    }
    let file_name = raw_name.to_str().unwrap_or("file");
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
    #[cfg(not(unix))]
    let _ = force_0600;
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

/// Reads and deserializes a TOML or JSON/JSONC object config file into `T`.
pub fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_cfg(path, &raw)
}

/// Reads and deserializes a single top-level or dotted `key` section from `path`, returning
/// `T::default()` when `path` does not exist or `key` is absent.
pub fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let root = parse_cfg_value(path, &raw)?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

/// Resolves the sibling `traces.db` path adjacent to a Store file path.
pub fn traces_db_path_for_store(store_path: &Path) -> PathBuf {
    sibling_db_path_for_store(store_path, "traces.db")
}

/// Resolves a sibling database path adjacent to a Store file path.
pub fn sibling_db_path_for_store(store_path: &Path, filename: &str) -> PathBuf {
    match store_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(filename),
        _ if store_path.as_os_str().is_empty() => default_state_dir().join(filename),
        _ => PathBuf::from(filename),
    }
}

/// Returns `true` when `trusted` or the current process environment indicates a spawned child
/// agent process.
pub fn is_child_agent_process(trusted: &BTreeMap<String, Value>) -> bool {
    current_spawn_lineage().is_child(trusted)
}

/// Deep-merges `overlay` onto `base` (recursive JSON object merge; scalars and arrays replace).
pub fn merge_config_overlay(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(dst), Value::Object(src)) => {
            for (k, v) in src {
                match dst.get_mut(&k) {
                    Some(slot) => merge_config_overlay(slot, v),
                    None => {
                        dst.insert(k, v);
                    }
                }
            }
        }
        (dst, src) => *dst = src,
    }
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
            (
                path.strip_prefix(r)
                    .or_else(|_| path.strip_prefix(cr))
                    .unwrap_or(path),
                cr.clone(),
            )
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
                            cur =
                                std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                            if cr.as_ref().is_some_and(|root| !cur.starts_with(root)) {
                                return Err(esc());
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::NotFound => miss = true,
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

/// Follows symlinks on `path` (even when the final target does not exist yet), failing closed
/// after `MAX_SYMLINK_HOPS` (16) hops.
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
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(cur),
            Err(e) => {
                return Err(format!("failed to stat config path {}: {e}", cur.display()));
            }
        }
    }
    Err(format!("too many symlink levels resolving {}", path.display()))
}

/// Returns `true` when `path` is an auto-generated `*.default.toml` bundle default under
/// [`default_state_dir`] (or matches an explicitly protected bundle-default path).
pub fn is_bundle_default_config_path(path: &Path, extra_protected: &[PathBuf]) -> bool {
    let sd_norm = normalize_physical_path(&default_state_dir());
    let protected_norm: Vec<PathBuf> = extra_protected
        .iter()
        .map(|p| normalize_physical_path(p))
        .collect();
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
