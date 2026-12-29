//! Crate-private config, state-dir, sibling-DB path, and env I/O helpers for `impromptu_tape`,
//! built atop pure [`impromptu_core::pkg::runtime`].

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, ConfigFormat, RuntimePaths,
};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Reads `key` from an explicit per-plugin `env` map, falling back to `std::env::var`.
pub(crate) fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

fn state_dir_from(xdg_state_home: Option<OsString>, fallback: Option<PathBuf>) -> PathBuf {
    xdg_state_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("impromptu")
}

/// Resolves the default Impromptu state directory (`XDG_STATE_HOME` -> OS state dir ->
/// `$HOME/.local/state` -> `/tmp`, joined with `impromptu`).
pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    state_dir_from(std::env::var_os("XDG_STATE_HOME"), fb)
}

/// Resolves a sibling database path adjacent to `store_path`, lazily falling back to
/// [`state_dir`] when `store_path` is empty.
pub(crate) fn sibling_db_path_for_store(store_path: &Path, filename: &str) -> PathBuf {
    let base = if store_path.as_os_str().is_empty() { state_dir() } else { PathBuf::new() };
    RuntimePaths::from_roots(PathBuf::new(), base).sibling_db_path_for_store(store_path, filename)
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

/// Deserializes top-level or dotted section `key` from `path`, returning `T::default()` when
/// `path` does not exist or omits `key`, and propagating all read, parse, and schema errors.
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use tempfile::TempDir;

    #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct SampleSection {
        max_age_secs: u64,
    }

    #[test]
    fn state_dir_from_and_sibling_db_path_precedence() {
        assert_eq!(
            state_dir_from(Some(OsString::from("/xdg")), Some(PathBuf::from("/fb"))),
            PathBuf::from("/xdg/impromptu")
        );
        assert_eq!(
            state_dir_from(Some(OsString::new()), Some(PathBuf::from("/fb"))),
            PathBuf::from("/fb/impromptu")
        );
        assert_eq!(state_dir_from(None, None), PathBuf::from("/tmp/impromptu"));

        assert_eq!(
            sibling_db_path_for_store(Path::new(""), "traces.db"),
            state_dir().join("traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("store.db"), "traces.db"),
            PathBuf::from("traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("/a/b/store.db"), "traces.db"),
            PathBuf::from("/a/b/traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("/"), "traces.db"),
            PathBuf::from("traces.db")
        );
    }

    #[test]
    fn env_or_process_prefers_explicit_entry_including_empty() {
        let mut env = BTreeMap::new();
        env.insert("PATH".into(), String::new());
        assert_eq!(env_or_process(&env, "PATH"), Some(String::new()));
        assert_eq!(
            env_or_process(&BTreeMap::new(), "IMP_TAPE_LOCAL_IO_DEFINITELY_UNSET"),
            None
        );
    }

    #[test]
    fn try_load_config_section_formats_and_fail_closed_errors() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert_eq!(
            try_load_config_section::<SampleSection>(&missing, "tape").unwrap(),
            SampleSection::default()
        );

        let dir_err = try_load_config_section::<SampleSection>(tmp.path(), "tape").unwrap_err();
        assert!(dir_err.contains("failed to read"), "{dir_err}");

        let empty_toml = tmp.path().join("empty.toml");
        std::fs::write(&empty_toml, "").unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(&empty_toml, "tape").unwrap(),
            SampleSection::default()
        );

        let not_a_dir = empty_toml.join("child.toml");
        let nad_err = try_load_config_section::<SampleSection>(&not_a_dir, "tape").unwrap_err();
        assert!(nad_err.contains("failed to read"), "{nad_err}");

        let toml_cfg = tmp.path().join("config.toml");
        std::fs::write(&toml_cfg, "[tape]\nmax_age_secs = 42\n").unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(&toml_cfg, "tape").unwrap(),
            SampleSection { max_age_secs: 42 }
        );
        assert_eq!(
            try_load_config_section::<SampleSection>(&toml_cfg, "other").unwrap(),
            SampleSection::default()
        );

        let jsonc_cfg = tmp.path().join("config.JSONC");
        std::fs::write(
            &jsonc_cfg,
            "// comment\n{ \"a.b\": { \"max_age_secs\": 7 }, \"a\": { \"b\": { \"max_age_secs\": 9 }, \"c\": { \"max_age_secs\": 11 } }, }\n",
        )
        .unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(&jsonc_cfg, "a.b").unwrap(),
            SampleSection { max_age_secs: 7 }
        );
        assert_eq!(
            try_load_config_section::<SampleSection>(&jsonc_cfg, "a.c").unwrap(),
            SampleSection { max_age_secs: 11 }
        );

        let bad_root = tmp.path().join("array.JSON");
        std::fs::write(&bad_root, "[1, 2, 3]").unwrap();
        let root_err = try_load_config_section::<SampleSection>(&bad_root, "tape").unwrap_err();
        assert!(root_err.contains("must be a table/object"), "{root_err}");

        let bad_toml = tmp.path().join("bad.toml");
        std::fs::write(&bad_toml, "[tape\n").unwrap();
        let toml_err = try_load_config_section::<SampleSection>(&bad_toml, "tape").unwrap_err();
        assert!(toml_err.contains("invalid TOML in"), "{toml_err}");

        let bad_json = tmp.path().join("bad.json");
        std::fs::write(&bad_json, "").unwrap();
        let json_err = try_load_config_section::<SampleSection>(&bad_json, "tape").unwrap_err();
        assert!(json_err.contains("invalid JSON5 in"), "{json_err}");

        let bad_schema = tmp.path().join("schema.toml");
        std::fs::write(&bad_schema, "[tape]\nunknown = true\n").unwrap();
        let schema_err = try_load_config_section::<SampleSection>(&bad_schema, "tape").unwrap_err();
        assert!(schema_err.contains("invalid [tape] in"), "{schema_err}");
    }
}
