//! Crate-private config loading/saving, XDG/path resolution, jailed path folding,
//! atomic file writes, and bundle-default detection built atop `impromptu_core::pkg::runtime`.

use impromptu_core::pkg::runtime::{
    fold_lexical_path, lookup_config_value, parse_config_str, prepare_merged_config_for_save,
    ConfigFormat,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_SYMLINK_HOPS: usize = 16;

pub(crate) fn resolve_path_with_roots(raw: &str, roots: &[(&str, &Path)]) -> Option<PathBuf> {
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

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    resolve_path_with_roots(raw, &[])
}

pub(crate) fn format_config_parse_err(path: &Path, err: String) -> String {
    for prefix in ["invalid TOML: ", "invalid JSON5: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            let kind = prefix.trim_end_matches(": ");
            return format!("{kind} in {}: {rest}", path.display());
        }
    }
    if err == "config root must be a table/object" {
        return format!("config root in {} must be a table/object", path.display());
    }
    format!("{}: {err}", path.display())
}

pub(crate) fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))
}

pub(crate) fn save_config_json(
    path: &Path,
    next: &Value,
    existing: Option<&Value>,
) -> Result<Value, String> {
    let disk_existing;
    let base = match existing {
        Some(v) => v,
        None => {
            disk_existing =
                load_config_json(path).unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
            &disk_existing
        }
    };
    let (merged, rendered) =
        prepare_merged_config_for_save(next, base, ConfigFormat::from_path(path))?;
    write_file_atomic(path, rendered.as_bytes())?;
    Ok(merged)
}

pub(crate) fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let fmt = ConfigFormat::from_path(path);
    if !fmt.is_json() {
        return toml::from_str(&raw)
            .map_err(|e| format!("invalid TOML in {}: {e}", path.display()));
    }
    let val = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format_config_parse_err(path, e))?;
    serde_json::from_value(val).map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))
}

pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format_config_parse_err(path, e))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

/// Writes `content` to `path` atomically via a unique sibling temp file, `sync_all`, and rename.
pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, content, false)
}

pub(crate) fn write_file_atomic_mode(
    path: &Path,
    content: &[u8],
    force_0600: bool,
) -> Result<(), String> {
    use std::io::Write as _;
    #[cfg(not(unix))]
    let _ = force_0600;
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
    let mut file =
        opts.open(&tmp).map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    if let Err(e) = (|| -> io::Result<()> {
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

fn xdg(env: &str, fallback: Option<PathBuf>, def: &str, sub: &str) -> PathBuf {
    std::env::var_os(env)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from(def))
        .join(sub)
}

pub(crate) fn default_config_path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml")
}

pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| Some(default_config_path()).filter(|p| p.exists()))
}

pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg("XDG_STATE_HOME", fb, "/tmp", "impromptu")
}

/// Folds `path` lexically and, when `jail_root` is `Some(root)`, confines traversal inside
/// canonical `root` (canonicalizing existing prefixes and rejecting escaping symlinks or `..`).
pub(crate) fn fold_lex_path(path: &Path, jail_root: Option<&Path>) -> Result<PathBuf, String> {
    let Some(r) = jail_root else {
        return Ok(fold_lexical_path(path));
    };
    let cr = std::fs::canonicalize(r).map_err(|e| format!("root: {e}"))?;
    let raw = path.to_string_lossy();
    let esc = || format!("Path '{raw}' escapes root");
    if path.is_absolute() && !path.starts_with(r) && !path.starts_with(&cr) {
        return Err(esc());
    }
    let rel = path.strip_prefix(r).or_else(|_| path.strip_prefix(&cr)).unwrap_or(path);
    let mut cur = cr.clone();
    let mut miss = false;
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if miss || cur == cr {
                    return Err(esc());
                }
                cur.pop();
            }
            Component::Normal(s) => {
                cur.push(s);
                if !miss {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(_) => {
                            cur =
                                std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                            if !cur.starts_with(&cr) {
                                return Err(esc());
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => miss = true,
                        Err(e) => return Err(format!("{raw}: {e}")),
                    }
                }
            }
            _ => {}
        }
    }
    if !cur.starts_with(&cr) {
        return Err(esc());
    }
    Ok(cur)
}

/// Normalizes `path` for physical identity comparison even when the final file or intermediate
/// directories do not exist yet.
pub(crate) fn normalize_physical_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let abs = fold_lexical_path(path);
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
            return fold_lexical_path(&rebuilt);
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cur),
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
    for candidate in
        [Some(path.to_path_buf()), resolve_symlink_target(path).ok()].into_iter().flatten()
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
