//! Crate-local config-file loading and default config-path resolution for
//! `impromptu_gemini` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};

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

pub(crate) fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let fmt = ConfigFormat::from_path(path);
    let val =
        parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))?;
    let kind = if fmt.is_json() { "JSON5" } else { "TOML" };
    serde_json::from_value(val).map_err(|e| format!("invalid {kind} in {}: {e}", path.display()))
}

pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let p = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("impromptu/config.toml");
        p.exists().then_some(p)
    })
}
