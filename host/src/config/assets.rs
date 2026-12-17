//! Shared explicit-root directory, single-file, and JSON5/TOML manifest asset discovery.

use super::{resolve_path_with_roots, try_load_config};
use crate::plugin::WidgetDecl;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const MAX_DIR_DEPTH: usize = 3;
const PANE_MANIFEST_NAMES: &[&str] = &["pane.json", "pane.jsonc", "pane.toml", "widget.json"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAsset {
    pub path: PathBuf,
    pub root: PathBuf,
    pub include_only: Vec<String>,
    pub exclude: Vec<String>,
}

pub fn resolve_asset_path(
    raw: &str,
    cfg_dir: Option<&Path>,
    roots: &[(&str, &Path)],
) -> Option<PathBuf> {
    let p = resolve_path_with_roots(raw, roots)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            return Some(base.join(p));
        }
    }
    Some(p)
}

pub fn canonical_root_check(path: &Path, root: &Path) -> Result<PathBuf, String> {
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

pub fn asset_matches_patterns(patterns: &[String], id: &str, path: &Path) -> bool {
    let stem_raw = path.with_extension("");
    let stem = stem_raw.to_string_lossy();
    let stem = stem.trim_end_matches("/SKILL");
    patterns.iter().any(|raw| {
        let k = raw.trim().trim_matches('/');
        !k.is_empty() && (id == k || stem == k || stem.ends_with(&format!("/{k}")))
    })
}

pub fn asset_allowed(
    include_only: &[String],
    exclude: &[String],
    id: &str,
    path: &Path,
) -> bool {
    (include_only.is_empty() || asset_matches_patterns(include_only, id, path))
        && !asset_matches_patterns(exclude, id, path)
}

pub fn is_manifest_doc(val: &Value, kind_key: &str) -> bool {
    let Some(obj) = val.as_object() else { return false };
    obj.get("inherits").is_some_and(Value::is_array)
        || obj.get("entries").is_some_and(Value::is_array)
        || obj.get(kind_key).is_some_and(Value::is_array)
}

pub fn str_list(val: &Value) -> Vec<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn has_ext_ci(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_pane_script_file(p: &Path) -> bool {
    has_ext_ci(p, &["js", "mjs", "html", "htm"])
}

pub fn is_pane_iframe_file(p: &Path) -> bool {
    has_ext_ci(p, &["html", "htm"])
}

pub fn is_pane_decl_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
}

pub fn is_pane_asset_file(p: &Path) -> bool {
    is_pane_script_file(p) || is_pane_decl_file(p)
}

pub fn is_window_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["tmux", "json", "jsonc"])
}

pub fn default_pane_kind(path: &Path) -> String {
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

pub fn parse_pane_decl_file<F>(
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

pub fn dedup_pane_decls(
    primary: impl IntoIterator<Item = (WidgetDecl, Option<PathBuf>)>,
    secondary: impl IntoIterator<Item = (WidgetDecl, Option<PathBuf>)>,
) -> Vec<WidgetDecl> {
    let (mut out, mut seen_kinds, mut seen_entries) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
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
        let Ok(rd) = std::fs::read_dir(root_dir.join(sub)) else { continue };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        out.extend(entries.into_iter().map(|p| (sub, p)));
    }
    out
}

pub fn discover_colocated_panes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Result<Vec<(WidgetDecl, Option<PathBuf>)>, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    let mut resolve = |ep: &Path, parent: Option<&Path>| {
        let base = parent.filter(|d| !ep.is_absolute() && d.join(ep).exists()).unwrap_or(root_dir);
        fold_path(ep, Some(base)).map(Some)
    };
    for (sub, p) in sorted_subdir_entries(root_dir, &["panes", "widgets"]) {
        if p.is_dir() {
            if let Some(mp) = PANE_MANIFEST_NAMES.iter().map(|m| p.join(m)).find(|m| m.is_file()) {
                out.push(parse_pane_decl_file(&mp, &mut resolve)?);
            }
        } else if p.is_file() && is_pane_script_file(&p) {
            let Ok(abs) = fold_path(&p, Some(root_dir)) else { continue };
            let kind = p.file_stem().and_then(|s| s.to_str()).unwrap_or("pane").to_string();
            let rel = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((WidgetDecl { kind, entry: Some(rel), ..WidgetDecl::default() }, Some(abs)));
        } else if p.is_file() && is_pane_decl_file(&p) {
            out.push(parse_pane_decl_file(&p, &mut resolve)?);
        }
    }
    Ok(out)
}

pub fn is_theme_asset_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("css"))
}

pub fn discover_colocated_themes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["themes"]) {
        if p.is_file() && is_theme_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else { continue };
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("theme").to_string();
            let rel_path = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((id, rel_path, abs_path));
        }
    }
    out
}

pub fn discover_colocated_windows<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["windows", "layouts"]) {
        if p.is_file() && is_window_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else { continue };
            let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("window").to_string();
            let rel_path = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((name, rel_path, abs_path));
        }
    }
    out
}

fn collect_dir_files(
    dir: &Path,
    root: &Path,
    depth: usize,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DIR_DEPTH || check_root(dir, root).is_err() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if depth < MAX_DIR_DEPTH {
                collect_dir_files(&p, root, depth + 1, check_root, is_asset, out);
            }
        } else if (p.is_file() || std::fs::symlink_metadata(&p).is_ok()) && is_asset(&p) {
            out.push(p);
        }
    }
}

struct AssetWalk<'a> {
    kind_key: &'a str,
    roots: &'a [(&'a str, &'a Path)],
    check_root: &'a dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &'a dyn Fn(&Path) -> bool,
}

fn discover_target(
    target: &Path,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    if target.is_dir() {
        let mut files = Vec::new();
        collect_dir_files(target, target, 0, walk.check_root, walk.is_asset, &mut files);
        for f in files {
            if is_pane_decl_file(&f) {
                if let Ok(doc) = try_load_config::<Value>(&f) {
                    if is_manifest_doc(&doc, walk.kind_key) {
                        expand_manifest(&f, &doc, walk, visited_manifests, out)?;
                        continue;
                    }
                }
            }
            out.push(DiscoveredAsset {
                path: f,
                root: target.to_path_buf(),
                include_only: Vec::new(),
                exclude: Vec::new(),
            });
        }
        return Ok(());
    }
    if !target.exists() && std::fs::symlink_metadata(target).is_err() {
        return Ok(());
    }
    if is_pane_decl_file(target) {
        if let Ok(doc) = try_load_config::<Value>(target) {
            if is_manifest_doc(&doc, walk.kind_key) {
                return expand_manifest(target, &doc, walk, visited_manifests, out);
            }
        }
    }
    if (walk.is_asset)(target) {
        out.push(DiscoveredAsset {
            path: target.to_path_buf(),
            root: target.to_path_buf(),
            include_only: Vec::new(),
            exclude: Vec::new(),
        });
    }
    Ok(())
}

fn expand_manifest(
    manifest_path: &Path,
    doc: &Value,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    let key = std::fs::canonicalize(manifest_path).unwrap_or_else(|_| manifest_path.to_path_buf());
    if !visited_manifests.insert(key) {
        return Ok(());
    }
    let base_dir = manifest_path.parent();
    let manifest_exclude = str_list(&doc["exclude"]);
    let items = doc[walk.kind_key].as_array().or_else(|| doc["entries"].as_array());
    for entry in doc["inherits"].as_array().into_iter().flatten().chain(items.into_iter().flatten())
    {
        let Some(raw) = entry.as_str().or_else(|| entry["path"].as_str()) else { continue };
        let Some(resolved) = resolve_asset_path(raw, base_dir, walk.roots) else { continue };
        let inc = str_list(&entry["include_only"]);
        let mut exc = str_list(&entry["exclude"]);
        exc.extend(manifest_exclude.iter().cloned());
        let mut nested = Vec::new();
        discover_target(&resolved, walk, visited_manifests, &mut nested)?;
        for mut item in nested {
            if item.include_only.is_empty() {
                item.include_only = inc.clone();
            } else if !inc.is_empty() {
                item.include_only.retain(|k| inc.contains(k));
            }
            item.exclude.extend(exc.iter().cloned());
            out.push(item);
        }
    }
    Ok(())
}

pub fn discover_assets_from_paths(
    paths: &[String],
    cfg_dir: Option<&Path>,
    roots: &[(&str, &Path)],
    kind_key: &str,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let walk = AssetWalk { kind_key, roots, check_root, is_asset };
    let mut visited_manifests = BTreeSet::new();
    let mut out = Vec::new();
    for raw in paths {
        let Some(target) = resolve_asset_path(raw, cfg_dir, roots) else { continue };
        discover_target(&target, &walk, &mut visited_manifests, &mut out)?;
    }
    Ok(out)
}
