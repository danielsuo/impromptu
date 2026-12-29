//! Crate-local config-file loading, atomic writes, and `[[stack]]` layer resolution built on
//! pure [`impromptu_core::pkg::runtime`] parsers (`specs/packages.md` §7.3 `W4.1a`).

use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const STACK_ENV_VAR: &str = "IMPROMPTU_STACK";

const MAX_STACK_LABEL_LEN: usize = 64;
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn parse_config_file(path: &Path, raw: &str) -> Result<Value, String> {
    let format = ConfigFormat::from_path(path);
    parse_config_str(Some(format.as_str()), raw)
}

/// Reads and parses a TOML or JSON/JSONC config file into a root JSON object.
pub(crate) fn try_load_config_value(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_config_file(path, &raw)
}

/// Reads and parses a TOML or JSON/JSONC config file into a root JSON object, returning `{}` when
/// the file does not exist or is whitespace-only.
pub(crate) fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    parse_config_file(path, &raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes `content` to `path` atomically via a `create_new` sibling temp file (`0600` default on
/// Unix, preserving an existing file's permissions), `sync_all`, and rename.
pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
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
        std::fs::metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600)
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

/// A single labeled directory layer in `[[stack]]` (ordered bottom -> top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StackEntry {
    pub label: String,
    pub path: Option<PathBuf>,
}

fn resolve_stack_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let expanded = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(repo), Some(tail)) = (std::env::var("IMP_REPO_ROOT"), expanded.strip_prefix("//")) {
        return Some(Path::new(&repo).join(tail));
    }
    Some(PathBuf::from(expanded.as_ref()))
}

fn validate_stack_label(label: &str) -> Result<(), String> {
    let trimmed = label.trim();
    if trimmed.len() > MAX_STACK_LABEL_LEN {
        return Err(format!(
            "stack entry label '{trimmed}' exceeds {MAX_STACK_LABEL_LEN} characters"
        ));
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("stack entry label must not be empty".into());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "stack entry label '{trimmed}' must start with a lowercase ASCII letter or digit"
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(format!(
            "stack entry label '{trimmed}' must contain only lowercase ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

fn validate_stack_entries(entries: &[StackEntry]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("stack must contain at least one [[stack]] entry".into());
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        validate_stack_label(&entry.label)?;
        if !seen.insert(entry.label.as_str()) {
            return Err(format!("duplicate [[stack]] label '{}'", entry.label));
        }
    }
    Ok(())
}

/// Parses top-level `[[stack]]` entries from a decoded TOML/JSON config value.
pub(crate) fn parse_stack_entries(
    val: &Value,
    cfg_dir: Option<&Path>,
) -> Result<Vec<StackEntry>, String> {
    let Some(raw_stack) = val.get("stack") else {
        return Ok(Vec::new());
    };
    let arr = raw_stack
        .as_array()
        .ok_or_else(|| "config key 'stack' must be an array of [[stack]] tables".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            format!("stack[{idx}] must be a table with 'label' and optional 'path'")
        })?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| format!("stack[{idx}] missing string 'label'"))?
            .to_string();
        validate_stack_label(&label)?;
        let path = match obj.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let resolved = resolve_stack_path(raw)
                    .ok_or_else(|| format!("stack[{idx}] ('{label}') has invalid path '{raw}'"))?;
                let full = if resolved.is_relative() {
                    match cfg_dir {
                        Some(base) => base.join(resolved),
                        None => resolved,
                    }
                } else {
                    resolved
                };
                Some(full)
            }
            Some(_) => {
                return Err(format!(
                    "stack[{idx}] ('{label}') field 'path' must be a string"
                ));
            }
        };
        out.push(StackEntry { label, path });
    }
    if !out.is_empty() {
        validate_stack_entries(&out)?;
    }
    Ok(out)
}

fn looks_like_path_token(tok: &str) -> bool {
    tok.starts_with('/') || tok.starts_with('~') || tok.starts_with('.') || tok.contains('/')
}

fn derive_path_label(path: &Path, fallback_idx: usize) -> String {
    let raw = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches(|c| c == '-' || c == '_').to_string();
    if slug.is_empty() || !slug.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        format!("layer-{fallback_idx}")
    } else if slug.len() > MAX_STACK_LABEL_LEN {
        slug[..MAX_STACK_LABEL_LEN].to_string()
    } else {
        slug
    }
}

fn filter_stack_by_labels(entries: &[StackEntry], selector: &str) -> Result<Vec<StackEntry>, String> {
    let requested: Vec<&str> = selector
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if requested.is_empty() {
        return Ok(entries.to_vec());
    }
    let known: BTreeSet<&str> = entries.iter().map(|e| e.label.as_str()).collect();
    for label in &requested {
        if !known.contains(label) {
            let avail: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
            return Err(format!(
                "unknown stack label '{label}' (configured labels: {})",
                avail.join(", ")
            ));
        }
    }
    let wanted: BTreeSet<&str> = requested.into_iter().collect();
    Ok(entries
        .iter()
        .filter(|e| wanted.contains(e.label.as_str()))
        .cloned()
        .collect())
}

/// Resolves bootstrap stack entries applying optional `env_selector` (`IMPROMPTU_STACK`) over
/// `defaults` while preserving bottom -> top layer ordering.
pub(crate) fn resolve_bootstrap_stack(
    env_selector: Option<&str>,
    defaults: &[StackEntry],
) -> Result<Vec<StackEntry>, String> {
    let Some(raw) = env_selector.map(str::trim).filter(|s| !s.is_empty()) else {
        validate_stack_entries(defaults)?;
        return Ok(defaults.to_vec());
    };
    let tokens: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.iter().any(|t| looks_like_path_token(t)) {
        let mut out = Vec::with_capacity(tokens.len());
        let mut used = BTreeSet::new();
        for (idx, tok) in tokens.iter().enumerate() {
            let resolved = resolve_stack_path(tok)
                .ok_or_else(|| format!("invalid stack path '{tok}'"))?;
            let mut label = derive_path_label(&resolved, idx);
            if used.contains(&label) {
                label = format!("{label}-{idx}");
            }
            used.insert(label.clone());
            out.push(StackEntry {
                label,
                path: Some(resolved),
            });
        }
        validate_stack_entries(&out)?;
        return Ok(out);
    }
    filter_stack_by_labels(defaults, raw)
}

/// Recursively merges dotted leaf keys (`overlay` over `base`); tables merge recursively while
/// scalars and arrays overwrite.
pub(crate) fn merge_config_leaf_keys(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(ov_map)) => {
            for (k, v) in ov_map {
                if let Some(existing) = base_map.get_mut(k) {
                    merge_config_leaf_keys(existing, v);
                } else {
                    base_map.insert(k.clone(), v.clone());
                }
            }
        }
        (dst, src) => {
            *dst = src.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_loading_and_atomic_write_preserve_format_and_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert_eq!(load_config_json(&missing).unwrap(), json!({}));
        assert!(try_load_config_value(&missing).is_err());

        let blank = tmp.path().join("blank.toml");
        write_file_atomic(&blank, b"   \n").unwrap();
        assert_eq!(load_config_json(&blank).unwrap(), json!({}));
        assert_eq!(try_load_config_value(&blank).unwrap(), json!({}));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&blank).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            std::fs::set_permissions(&blank, std::fs::Permissions::from_mode(0o640)).unwrap();
            write_file_atomic(&blank, b"[flywheel]\nenabled = false\n").unwrap();
            let preserved = std::fs::metadata(&blank).unwrap().permissions().mode() & 0o777;
            assert_eq!(preserved, 0o640);
        }
        assert_eq!(
            try_load_config_value(&blank).unwrap(),
            json!({ "flywheel": { "enabled": false } })
        );

        let jsonc = tmp.path().join("cfg.jsonc");
        write_file_atomic(&jsonc, b"// comment\n{ \"flywheel\": { \"enabled\": true, } }\n").unwrap();
        assert_eq!(
            load_config_json(&jsonc).unwrap(),
            json!({ "flywheel": { "enabled": true } })
        );

        let leftover_tmps: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover_tmps.is_empty(), "leftover tmp files: {leftover_tmps:?}");
    }

    #[test]
    fn stack_parsing_bootstrap_selection_and_leaf_merge_match_contract() {
        let base_dir = Path::new("/etc/impromptu");
        let root = json!({
            "stack": [
                { "label": "oss", "path": "layers/oss" },
                { "label": "team", "path": "/opt/team" },
                { "label": "embedded-base", "embedded": true }
            ]
        });
        let entries = parse_stack_entries(&root, Some(base_dir)).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path.as_deref(), Some(Path::new("/etc/impromptu/layers/oss")));
        assert_eq!(entries[1].path.as_deref(), Some(Path::new("/opt/team")));
        assert_eq!(entries[2].path, None);

        // Label filtering preserves bottom -> top stack order and rejects unknown labels.
        let filtered = resolve_bootstrap_stack(Some("team, oss"), &entries).unwrap();
        let labels: Vec<&str> = filtered.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["oss", "team"]);
        assert!(resolve_bootstrap_stack(Some("nope"), &entries)
            .unwrap_err()
            .contains("unknown stack label 'nope'"));

        // Path tokens derive unique normalized labels.
        let by_path = resolve_bootstrap_stack(Some("/a/layer, /b/layer"), &[]).unwrap();
        assert_eq!(by_path[0].label, "layer");
        assert_eq!(by_path[1].label, "layer-1");

        // Duplicate labels fail closed.
        let dup = json!({ "stack": [{ "label": "a" }, { "label": "a" }] });
        assert!(parse_stack_entries(&dup, None)
            .unwrap_err()
            .contains("duplicate [[stack]] label 'a'"));

        let mut base = json!({ "a": { "x": 1, "y": 2 }, "arr": [1, 2] });
        merge_config_leaf_keys(&mut base, &json!({ "a": { "y": 9, "z": 3 }, "arr": [3] }));
        assert_eq!(base, json!({ "a": { "x": 1, "y": 9, "z": 3 }, "arr": [3] }));
    }
}
