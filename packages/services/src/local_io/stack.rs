//! Crate-private trimmed `[[stack]]` config-layer merging, canonical root confinement,
//! and colocated plugin pane/window/theme discovery.

use super::config::{load_config_json, resolve_path_with_roots, try_load_config};
use impromptu_core::plugin::WidgetDecl;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const MAX_STACK_LABEL_LEN: usize = 64;
const PANE_MANIFEST_NAMES: &[&str] = &["pane.json", "pane.jsonc", "pane.toml", "widget.json"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StackEntry {
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
}

fn validate_stack_label(label: &str) -> Result<(), String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("stack entry label must not be empty".into());
    }
    if trimmed.len() > MAX_STACK_LABEL_LEN {
        return Err(format!(
            "stack entry label '{trimmed}' exceeds {MAX_STACK_LABEL_LEN} characters"
        ));
    }
    let mut chars = trimmed.chars();
    let first = chars.next().expect("non-empty checked above");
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
                let resolved = resolve_path_with_roots(raw, &[])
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
                return Err(format!("stack[{idx}] ('{label}') field 'path' must be a string"));
            }
        };
        out.push(StackEntry { label, path });
    }
    if !out.is_empty() {
        validate_stack_entries(&out)?;
    }
    Ok(out)
}

/// Recursively merges dotted leaf keys (`overlay` over `base`). Tables merge recursively;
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

/// Resolves bottom -> top `[[stack]]` layer `config.toml` files into a merged config document,
/// stripping nested `stack` keys and skipping missing/embedded layers.
pub(crate) fn resolve_stack_config(entries: &[StackEntry]) -> Result<Value, String> {
    validate_stack_entries(entries)?;
    let mut merged_cfg = Value::Object(Map::new());
    for entry in entries {
        let Some(ref root) = entry.path else {
            continue;
        };
        if !root.is_dir() {
            continue;
        }
        let cfg_path = root.join("config.toml");
        if cfg_path.is_file() {
            let mut layer_cfg = load_config_json(&cfg_path)?;
            if let Some(obj) = layer_cfg.as_object_mut() {
                obj.remove("stack");
            }
            merge_config_leaf_keys(&mut merged_cfg, &layer_cfg);
        }
    }
    Ok(merged_cfg)
}

pub(crate) fn canonical_root_check(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("cannot canonicalize asset root '{}': {e}", root.display()))?;
    let canon_path = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize asset '{}': {e}", path.display()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!(
            "asset '{}' escapes configured root '{}'",
            path.display(),
            root.display()
        ));
    }
    Ok(canon_path)
}

fn has_ext_ci(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_pane_decl_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
}

fn is_pane_script_file(p: &Path) -> bool {
    has_ext_ci(p, &["js", "mjs", "ts", "mts", "html", "htm"])
}

fn is_window_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["tmux", "json", "jsonc"])
}

fn is_theme_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["css"])
}

pub(crate) fn default_pane_kind(path: &Path) -> String {
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let parent_name = path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str());
    let kind = if PANE_MANIFEST_NAMES.contains(&fname)
        && !matches!(parent_name, Some("panes" | "widgets") | None)
    {
        parent_name
    } else {
        path.file_stem().and_then(|s| s.to_str())
    };
    kind.unwrap_or("pane").to_string()
}

pub(crate) fn parse_pane_decl_file<F>(
    decl_path: &Path,
    mut resolve_entry: F,
) -> Result<(WidgetDecl, Option<PathBuf>), String>
where
    F: FnMut(&Path, Option<&Path>) -> Result<Option<PathBuf>, String>,
{
    let mut decl: WidgetDecl = try_load_config(decl_path)?;
    if decl.kind.trim().is_empty() {
        decl.kind = default_pane_kind(decl_path);
    }
    let entry_abs = match decl.entry.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => resolve_entry(Path::new(raw), decl_path.parent())?.inspect(|abs| {
            decl.entry = Some(abs.display().to_string());
        }),
        None => None,
    };
    Ok((decl, entry_abs))
}

pub(crate) fn dedup_pane_decls(
    primary: impl IntoIterator<Item = (WidgetDecl, Option<PathBuf>)>,
    secondary: impl IntoIterator<Item = (WidgetDecl, Option<PathBuf>)>,
) -> Vec<WidgetDecl> {
    let (mut out, mut seen_kinds, mut seen_entries) =
        (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for (decl, abs) in primary {
        if seen_kinds.insert(decl.kind.clone()) {
            if let Some(p) = abs.or_else(|| decl.entry.as_deref().map(PathBuf::from)) {
                seen_entries.insert(p);
            }
            out.push(decl);
        }
    }
    for (decl, abs) in secondary {
        let entry_new = abs.as_ref().is_none_or(|p| !seen_entries.contains(p));
        if entry_new && seen_kinds.insert(decl.kind.clone()) {
            if let Some(p) = abs {
                seen_entries.insert(p);
            }
            out.push(decl);
        }
    }
    out
}

fn sorted_subdir_entries(root_dir: &Path, subs: &[&'static str]) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for &sub in subs {
        let Ok(rd) = std::fs::read_dir(root_dir.join(sub)) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        out.extend(entries.into_iter().map(|p| (sub, p)));
    }
    out
}

pub(crate) fn discover_colocated_panes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Result<Vec<(WidgetDecl, Option<PathBuf>)>, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    let mut resolve = |ep: &Path, parent: Option<&Path>| {
        let base =
            parent.filter(|d| !ep.is_absolute() && d.join(ep).exists()).unwrap_or(root_dir);
        fold_path(ep, Some(base)).map(Some)
    };
    for (sub, p) in sorted_subdir_entries(root_dir, &["panes", "widgets"]) {
        if p.is_dir() {
            if let Some(mp) = PANE_MANIFEST_NAMES.iter().map(|m| p.join(m)).find(|m| m.is_file()) {
                out.push(parse_pane_decl_file(&mp, &mut resolve)?);
            }
        } else if p.is_file() && is_pane_script_file(&p) {
            let Ok(abs) = fold_path(&p, Some(root_dir)) else {
                continue;
            };
            let kind = p.file_stem().and_then(|s| s.to_str()).unwrap_or("pane").to_string();
            let rel = format!("{sub}/{}", p.file_name().unwrap_or_default().to_string_lossy());
            out.push((
                WidgetDecl { kind, entry: Some(rel), ..WidgetDecl::default() },
                Some(abs),
            ));
        } else if p.is_file() && is_pane_decl_file(&p) {
            out.push(parse_pane_decl_file(&p, &mut resolve)?);
        }
    }
    Ok(out)
}

pub(crate) fn discover_colocated_themes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["themes"]) {
        if p.is_file() && is_theme_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else {
                continue;
            };
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("theme").to_string();
            let rel_path =
                format!("{sub}/{}", p.file_name().unwrap_or_default().to_string_lossy());
            out.push((id, rel_path, abs_path));
        }
    }
    out
}

pub(crate) fn discover_colocated_windows<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["windows", "layouts"]) {
        if p.is_file() && is_window_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else {
                continue;
            };
            let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("window").to_string();
            let rel_path =
                format!("{sub}/{}", p.file_name().unwrap_or_default().to_string_lossy());
            out.push((name, rel_path, abs_path));
        }
    }
    out
}
