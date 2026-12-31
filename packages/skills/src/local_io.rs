//! Crate-local config, path-expansion, asset-discovery, and plugin-binary I/O
//! helpers for `impromptu_skills` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
use impromptu_core::plugin::PLUGIN_BIN_DIR_ENV;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

const MAX_DIR_DEPTH: usize = 3;

/// Expands `~` and `$VAR` in `raw`, then maps matching prefix `roots` or `//` via `IMP_REPO_ROOT`.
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

/// Expands `raw` using [`resolve_path_with_roots`] with no extra prefix roots.
pub fn resolve_path(raw: &str) -> Option<PathBuf> {
    resolve_path_with_roots(raw, &[])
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

fn parse_config_file_str(path: &Path, raw: &str) -> Result<Value, String> {
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), raw).map_err(|e| format_config_parse_err(path, e))
}

fn try_load_config_value(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_config_file_str(path, &raw)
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
    parse_config_file_str(path, &raw)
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
    let root = parse_config_file_str(path, &raw)?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredAsset {
    pub(crate) path: PathBuf,
    pub(crate) include_only: Vec<String>,
    pub(crate) exclude: Vec<String>,
}

fn resolve_asset_path(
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

fn asset_matches_patterns(patterns: &[String], id: &str, path: &Path) -> bool {
    let stem_raw = path.with_extension("");
    let stem = stem_raw.to_string_lossy();
    let stem = stem.trim_end_matches("/SKILL");
    patterns.iter().any(|raw| {
        let k = raw.trim().trim_matches('/');
        !k.is_empty() && (id == k || stem == k || stem.ends_with(&format!("/{k}")))
    })
}

pub(crate) fn asset_allowed(
    include_only: &[String],
    exclude: &[String],
    id: &str,
    path: &Path,
) -> bool {
    (include_only.is_empty() || asset_matches_patterns(include_only, id, path))
        && !asset_matches_patterns(exclude, id, path)
}

fn is_manifest_doc(val: &Value, kind_key: &str) -> bool {
    let Some(obj) = val.as_object() else { return false };
    obj.get("inherits").is_some_and(Value::is_array)
        || obj.get("entries").is_some_and(Value::is_array)
        || obj.get(kind_key).is_some_and(Value::is_array)
}

fn str_list(val: &Value) -> Vec<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn has_ext_ci(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_decl_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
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
            if is_decl_file(&f) {
                if let Ok(doc) = try_load_config_value(&f) {
                    if is_manifest_doc(&doc, walk.kind_key) {
                        expand_manifest(&f, &doc, walk, visited_manifests, out)?;
                        continue;
                    }
                }
            }
            out.push(DiscoveredAsset {
                path: f,
                include_only: Vec::new(),
                exclude: Vec::new(),
            });
        }
        return Ok(());
    }
    if !target.exists() && std::fs::symlink_metadata(target).is_err() {
        return Ok(());
    }
    if is_decl_file(target) {
        if let Ok(doc) = try_load_config_value(target) {
            if is_manifest_doc(&doc, walk.kind_key) {
                return expand_manifest(target, &doc, walk, visited_manifests, out);
            }
        }
    }
    if (walk.is_asset)(target) {
        out.push(DiscoveredAsset {
            path: target.to_path_buf(),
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
    for entry in doc["inherits"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(items.into_iter().flatten())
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

pub(crate) fn discover_assets_from_paths(
    paths: &[String],
    cfg_dir: Option<&Path>,
    roots: &[(&str, &Path)],
    kind_key: &str,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let walk = AssetWalk {
        kind_key,
        roots,
        check_root,
        is_asset,
    };
    let mut visited_manifests = BTreeSet::new();
    let mut out = Vec::new();
    for raw in paths {
        let Some(target) = resolve_asset_path(raw, cfg_dir, roots) else { continue };
        discover_target(&target, &walk, &mut visited_manifests, &mut out)?;
    }
    Ok(out)
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}
