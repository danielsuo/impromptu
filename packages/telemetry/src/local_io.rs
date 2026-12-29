//! Crate-local config, path-expansion, state-dir, and env I/O helpers for
//! `impromptu_telemetry` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Reads `key` from an explicit per-plugin `env` map, falling back to `std::env::var`.
pub(crate) fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fb)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("impromptu")
}

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}

fn format_config_parse_err(path: &Path, err: String) -> String {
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
    let root =
        parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}
