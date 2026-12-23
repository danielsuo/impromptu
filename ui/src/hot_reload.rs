//! Unified `--hot-reload` discovery, `.ts`/`.tsx`/asset watching, and binary replacement monitor.

use crate::asset_pack::{
    file_meta_stamp, is_racy_mtime, read_confined_file_checked, strict_asset_mime,
    EmbeddedPluginAssetPack, FileMetaStamp, UiAssetOverlay,
};
use impromptu_core::config::{resolve_path, try_load_config};
use impromptu_core::plugin::load_spec_from_path;
pub(crate) use impromptu_services::auto_update::{read_binary_stamp, wait_for_binary_update};
use impromptu_services::plugin_bridge::emit_plugin_event;
use impromptu_store::Store;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{mpsc, watch, Notify};
use tokio_util::sync::CancellationToken;

type FileStamp = (u64, u128);

const TS_DEBOUNCE: Duration = Duration::from_millis(120);
const TS_BUILD_TIMEOUT: Duration = Duration::from_secs(60);

const ASSETS: &[(&str, &str, &str, &[u8])] = &[(
    "/manifest.webmanifest",
    "manifest.webmanifest",
    "application/manifest+json; charset=utf-8",
    include_bytes!("../static/manifest.webmanifest"),
)];

const MAX_FE_ASSET_BYTES: u64 = 1024 * 1024;
const MAX_FP_FILE_CACHE: usize = 4096;

/// Reads an allowlisted top-level frontend asset (e.g. `manifest.webmanifest`) without following
/// symlinks beneath `fe`. Returns `None` when a candidate is a symlink or fails confinement.
fn read_fe_checked(fe: Option<&Path>, file: &str, fb: &'static [u8]) -> Option<Cow<'static, [u8]>> {
    let cands: &[&[&str]] = match file {
        "manifest.webmanifest" => &[&["manifest.webmanifest"], &["static", "manifest.webmanifest"]],
        _ => &[&[file]],
    };
    if let Some(dir) = fe {
        for segs in cands {
            match read_confined_file_checked(dir, segs, MAX_FE_ASSET_BYTES) {
                Ok(Some(bytes)) if !bytes.is_empty() => return Some(Cow::Owned(bytes)),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }
    Some(Cow::Borrowed(fb))
}

/// Deterministic 16-hex SHA-256 UI build fingerprint split into CSS vs non-CSS channels so the
/// client can swap stylesheets in-place for CSS/theme-only edits and auto-reload for JS/HTML/binary
/// or `[[stack]]` UI changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UiBuildFingerprint {
    pub ui_build_id: String,
    pub css_build_id: String,
    pub non_css_build_id: String,
}

#[derive(Clone, Default)]
pub(crate) struct UiWatchScope {
    pub frontend_dir: Option<PathBuf>,
    pub ui_assets_root: Option<PathBuf>,
    pub ui_assets_plugin_subdirs: Vec<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub embedded_plugin_assets: Vec<EmbeddedPluginAssetPack>,
}

impl UiWatchScope {
    pub(crate) fn from_server_config(cfg: &crate::ServerConfig) -> Self {
        Self {
            frontend_dir: cfg.frontend_dir.clone(),
            ui_assets_root: cfg.ui_assets_root.clone(),
            ui_assets_plugin_subdirs: cfg.ui_assets_plugin_subdirs.clone(),
            config_path: cfg.config_path.clone(),
            plugin_roots: cfg.plugin_roots.clone(),
            builtin_plugin_roots: cfg.builtin_plugin_roots.clone(),
            embedded_plugin_assets: cfg.embedded_plugin_assets.clone(),
        }
    }

    pub(crate) fn overlay(&self) -> UiAssetOverlay {
        UiAssetOverlay {
            root: self.ui_assets_root.clone(),
            plugin_subdirs: self.ui_assets_plugin_subdirs.clone(),
            frontend_dir: self.frontend_dir.clone(),
        }
    }

    pub(crate) fn has_watch_targets(&self) -> bool {
        self.ui_assets_root.is_some()
            || self.frontend_dir.is_some()
            || !self.plugin_roots.is_empty()
            || !self.builtin_plugin_roots.is_empty()
            || self.config_path.is_some()
    }
}

fn sha16_digest(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

/// Deterministic process-startup binary fingerprint (`IMP_BUILD_ID` + crate version + executable
/// stamp). Stable across restarts of an identical binary, rotates on binary replacement/redeploy.
pub(crate) fn binary_startup_fingerprint() -> &'static str {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(|| {
        let mut h = Sha256::new();
        h.update(b"imp-bin-v1\0");
        h.update(option_env!("IMP_BUILD_ID").unwrap_or("").as_bytes());
        h.update(b"\0");
        h.update(env!("CARGO_PKG_VERSION").as_bytes());
        h.update(b"\0");
        if let Some((dev, ino, len, mtime_ns)) = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(read_binary_stamp)
        {
            h.update(dev.to_le_bytes());
            h.update(ino.to_le_bytes());
            h.update(len.to_le_bytes());
            h.update(mtime_ns.to_le_bytes());
        }
        sha16_digest(h)
    })
}

fn cached_file_sha256(path: &Path, meta: &std::fs::Metadata) -> Option<(u64, [u8; 32])> {
    type FileDigestCache = HashMap<PathBuf, (FileMetaStamp, [u8; 32])>;
    static CACHE: OnceLock<Mutex<FileDigestCache>> = OnceLock::new();
    let stamp = file_meta_stamp(meta);
    let lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if !is_racy_mtime(stamp) {
        if let Ok(guard) = lock.lock() {
            if let Some((cached_stamp, digest)) = guard.get(path) {
                if *cached_stamp == stamp {
                    return Some((stamp.0, *digest));
                }
            }
        }
    }
    let bytes = std::fs::read(path).ok()?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let len = bytes.len() as u64;
    if let Ok(mut guard) = lock.lock() {
        if guard.len() >= MAX_FP_FILE_CACHE && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), ((len, stamp.1, stamp.2), digest));
    }
    Some((len, digest))
}

fn cached_embedded_pack_digests(pack: &EmbeddedPluginAssetPack) -> ([u8; 32], [u8; 32]) {
    type PackKey = (&'static str, usize, usize);
    type PackDigestCache = HashMap<PackKey, ([u8; 32], [u8; 32])>;
    static CACHE: OnceLock<Mutex<PackDigestCache>> = OnceLock::new();
    let key: PackKey = (pack.plugin, pack.assets.as_ptr() as usize, pack.assets.len());
    let lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = lock.lock() {
        if let Some(hit) = guard.get(&key) {
            return *hit;
        }
    }
    let mut css_h = Sha256::new();
    let mut non_css_h = Sha256::new();
    let mut files: Vec<(&str, &[u8])> = pack.assets.to_vec();
    files.sort_by_key(|(rel, _)| *rel);
    for (rel, bytes) in files {
        let target = if rel.ends_with(".css") {
            &mut css_h
        } else {
            &mut non_css_h
        };
        target.update(b"emb:");
        target.update(pack.plugin.as_bytes());
        target.update(b":");
        target.update(rel.as_bytes());
        target.update(b"\0");
        target.update((bytes.len() as u64).to_le_bytes());
        target.update(bytes);
        target.update(b"\0");
    }
    let pair = (css_h.finalize().into(), non_css_h.finalize().into());
    if let Ok(mut guard) = lock.lock() {
        guard.insert(key, pair);
    }
    pair
}

fn scan_ext_files_into(dir: &Path, ext: &str, h: &mut Sha256) {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<(PathBuf, std::fs::Metadata)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            if p.extension() != Some(OsStr::new(ext)) {
                return None;
            }
            let meta = std::fs::symlink_metadata(&p).ok()?;
            (!meta.file_type().is_symlink() && meta.is_file()).then_some((p, meta))
        })
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    for (p, meta) in paths {
        hash_regular_file_into(&p, &meta, h);
    }
}

fn hash_regular_file_into(p: &Path, meta: &std::fs::Metadata, h: &mut Sha256) {
    if let Some((len, digest)) = cached_file_sha256(p, meta) {
        if let Some(name) = p.file_name().and_then(OsStr::to_str) {
            h.update(name.as_bytes());
        }
        h.update(b"\0");
        h.update(len.to_le_bytes());
        h.update(digest);
        h.update(b"\0");
    }
}

fn scan_named_file_into(dir: &Path, file_name: &str, h: &mut Sha256) {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
        return;
    }
    let p = dir.join(file_name);
    let Ok(meta) = std::fs::symlink_metadata(&p) else {
        return;
    };
    if !meta.file_type().is_symlink() && meta.is_file() {
        hash_regular_file_into(&p, &meta, h);
    }
}

fn manifest_declares_ui_or_widgets(dir: &Path) -> bool {
    let manifest = dir.join("plugin.toml");
    if !std::fs::symlink_metadata(&manifest)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() <= 2 * 1024 * 1024)
    {
        return false;
    }
    std::fs::read_to_string(&manifest).is_ok_and(|raw| {
        raw.lines().any(|line| {
            let t = line.trim();
            t == "[ui]"
                || t.starts_with("[ui.")
                || t.starts_with("[[ui.")
                || t.starts_with("[[widgets]]")
        })
    })
}

fn push_plugin_dir_if_ui(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    if dir.join("ui").is_dir()
        || dir.join("assets").is_dir()
        || manifest_declares_ui_or_widgets(dir)
    {
        out.insert(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
    }
}

fn collect_plugin_ui_dirs(
    fe: Option<&Path>,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    for root in plugin_roots.iter().chain(builtin_roots.iter()) {
        push_plugin_dir_if_ui(root, &mut dirs);
        if let Ok(rd) = std::fs::read_dir(root) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    push_plugin_dir_if_ui(&p, &mut dirs);
                }
            }
        }
    }
    if let Some(cp) = cfg_path.filter(|p| p.is_file()) {
        if let Ok(val) = try_load_config::<Value>(cp) {
            if let Ok(entries) = impromptu_core::stack::parse_stack_entries(&val, cp.parent()) {
                if !entries.is_empty() {
                    let sel = std::env::var(impromptu_core::stack::STACK_ENV_VAR)
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let active = match sel.as_deref() {
                        Some(s) => impromptu_core::stack::resolve_bootstrap_stack(
                            Some(s),
                            None,
                            Some(cp),
                            &entries,
                        )
                        .unwrap_or(entries),
                        None => entries,
                    };
                    if let Ok(resolved) = impromptu_core::stack::resolve_stack(&active, &[]) {
                        for unit in resolved.plugins.values() {
                            if let Some(pdir) =
                                unit.manifest_path.as_deref().and_then(Path::parent)
                            {
                                push_plugin_dir_if_ui(pdir, &mut dirs);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(dir) = fe {
        if dir.file_name() == Some(OsStr::new("ui")) {
            if let Some(repo_dir) = dir.parent() {
                if let Ok(rd) = std::fs::read_dir(repo_dir.join("plugins")) {
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if p.is_dir() {
                            push_plugin_dir_if_ui(&p, &mut dirs);
                        }
                    }
                }
            }
        }
    }
    dirs.into_iter().collect()
}

fn scan_plugin_ui_files_split(
    plugin_dir: &Path,
    css_h: &mut Sha256,
    non_css_h: &mut Sha256,
) {
    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    for subdir in ["ui", "assets"] {
        let root = plugin_dir.join(subdir);
        if std::fs::symlink_metadata(&root)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            stack.push((root, subdir.to_string()));
        }
    }
    let mut files: Vec<(String, PathBuf, std::fs::Metadata)> = Vec::new();
    let manifest_path = plugin_dir.join("plugin.toml");
    if let Ok(meta) = std::fs::symlink_metadata(&manifest_path) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            files.push(("plugin.toml".to_string(), manifest_path, meta));
        }
    }
    while let Some((dir, rel_prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let name_os = ent.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name == "tests" || name == "node_modules" || name.starts_with('.') {
                continue;
            }
            let p = ent.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = format!("{rel_prefix}/{name}");
            if meta.is_dir() {
                stack.push((p, rel));
            } else if meta.is_file() {
                let ext = p.extension().and_then(OsStr::to_str).unwrap_or("");
                if strict_asset_mime(name).is_some() || matches!(ext, "ts" | "mts" | "html") {
                    files.push((rel, p, meta));
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let label = plugin_dir
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("plugin");
    for (rel, path, meta) in files {
        let Some((len, digest)) = cached_file_sha256(&path, &meta) else {
            continue;
        };
        let target = if rel.ends_with(".css") {
            &mut *css_h
        } else {
            &mut *non_css_h
        };
        target.update(label.as_bytes());
        target.update(b":");
        target.update(rel.as_bytes());
        target.update(b"\0");
        target.update(len.to_le_bytes());
        target.update(digest);
        target.update(b"\0");
    }
}

fn compute_ui_build_fingerprint_with_overlay(
    overlay: &UiAssetOverlay,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    embedded_packs: &[EmbeddedPluginAssetPack],
) -> UiBuildFingerprint {
    let mut css_h = Sha256::new();
    let mut non_css_h = Sha256::new();
    css_h.update(b"imp-ui-css-v1\0");
    non_css_h.update(b"imp-ui-noncss-v1\0");
    non_css_h.update(binary_startup_fingerprint().as_bytes());
    non_css_h.update(b"\0");

    let effective_ui = overlay.effective_ui_dir();
    let fe = effective_ui.as_deref();

    match crate::asset_pack::load_asset_manifest_for_overlay(overlay) {
        Ok(m) => {
            for (k, entry) in &m.assets {
                let target = if k.ends_with(".css") {
                    &mut css_h
                } else {
                    &mut non_css_h
                };
                target.update(k.as_bytes());
                target.update(b"=");
                target.update(entry.sha256.as_bytes());
                target.update(b"\0");
            }
        }
        Err(err) => {
            non_css_h.update(b"manifest_err:");
            non_css_h.update(err.as_bytes());
            non_css_h.update(b"\0");
        }
    }

    for &(_, file, _, fb) in ASSETS.iter().filter(|a| !a.1.is_empty()) {
        non_css_h.update(file.as_bytes());
        non_css_h.update(b"\0");
        match read_fe_checked(fe, file, fb) {
            Some(bytes) => {
                non_css_h.update((bytes.len() as u64).to_le_bytes());
                non_css_h.update(bytes.as_ref());
            }
            None => non_css_h.update(b"rejected"),
        }
        non_css_h.update(b"\0");
    }

    if let Some(dir) = fe {
        for root in crate::asset_pack::ui_roots_for_frontend_dir(dir) {
            scan_ext_files_into(&root.join("theme"), "css", &mut css_h);
            scan_ext_files_into(&root.join("theme/themes"), "css", &mut css_h);
            scan_ext_files_into(&root.join("components"), "css", &mut css_h);
            scan_ext_files_into(&root.join("dist"), "css", &mut css_h);
            scan_ext_files_into(&root.join("theme/dist"), "js", &mut non_css_h);
            scan_ext_files_into(&root.join("components/dist"), "js", &mut non_css_h);
            scan_ext_files_into(&root.join("core/dist"), "js", &mut non_css_h);
            scan_ext_files_into(&root.join("core/transports/dist"), "js", &mut non_css_h);
            scan_ext_files_into(&root.join("sdk/dist"), "js", &mut non_css_h);
            let dist_dir = root.join("dist");
            scan_ext_files_into(&dist_dir, "js", &mut non_css_h);
            for extra in ["custom-elements.json", "llms.txt"] {
                scan_named_file_into(&dist_dir, extra, &mut non_css_h);
            }
        }
    }

    let overlay_plugin_dirs = overlay.overlay_plugin_dirs();
    let mut shadowed_names: BTreeSet<String> = overlay_plugin_dirs
        .iter()
        .filter_map(|d| d.file_name().and_then(OsStr::to_str).map(str::to_string))
        .collect();
    if overlay.root.is_some() {
        // Mirror `asset_pack.rs`: when `IMP_UI_ASSETS_ROOT` is set, embedded plugins absent from
        // the overlay serve strictly from `embedded_packs`, so do not hash un-staged on-disk
        // `[plugins].paths` copies into `ui_version` (non-embedded OOP plugins remain hashed).
        for pack in embedded_packs {
            shadowed_names.insert(pack.plugin.to_string());
        }
    }
    for pdir in &overlay_plugin_dirs {
        scan_plugin_ui_files_split(pdir, &mut css_h, &mut non_css_h);
    }
    let sibling_fe = if overlay.root.is_some() { None } else { fe };
    let plugin_dirs = collect_plugin_ui_dirs(sibling_fe, cfg_path, plugin_roots, builtin_roots);
    for pdir in &plugin_dirs {
        if !shadowed_names.is_empty()
            && pdir
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|n| shadowed_names.contains(n))
        {
            continue;
        }
        scan_plugin_ui_files_split(pdir, &mut css_h, &mut non_css_h);
    }

    let mut packs: Vec<&EmbeddedPluginAssetPack> = embedded_packs.iter().collect();
    packs.sort_by_key(|p| p.plugin);
    for pack in packs {
        let (pack_css, pack_non_css) = cached_embedded_pack_digests(pack);
        css_h.update(b"emb-pack:");
        css_h.update(pack.plugin.as_bytes());
        css_h.update(b"\0");
        css_h.update(pack_css);
        non_css_h.update(b"emb-pack:");
        non_css_h.update(pack.plugin.as_bytes());
        non_css_h.update(b"\0");
        non_css_h.update(pack_non_css);
    }

    let css_build_id = sha16_digest(css_h);
    let non_css_build_id = sha16_digest(non_css_h);
    // Self-describing 16-hex composite (`<non_css_8hex><css_8hex>`): satisfies 16-hex `ui_version`
    // invariants and lets every client path (SSE `hello`, `frontend_reload`, and `visibilitychange`
    // `/api/version`) detect CSS-only updates with zero extra wire fields in `@imp/core`.
    let ui_build_id = format!("{}{}", &non_css_build_id[..8], &css_build_id[..8]);

    UiBuildFingerprint {
        ui_build_id,
        css_build_id,
        non_css_build_id,
    }
}

#[cfg(test)]
pub(crate) fn compute_ui_build_fingerprint_parts(
    fe: Option<&Path>,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    embedded_packs: &[EmbeddedPluginAssetPack],
) -> UiBuildFingerprint {
    let overlay = UiAssetOverlay {
        root: None,
        plugin_subdirs: Vec::new(),
        frontend_dir: fe.map(Path::to_path_buf),
    };
    compute_ui_build_fingerprint_with_overlay(
        &overlay,
        cfg_path,
        plugin_roots,
        builtin_roots,
        embedded_packs,
    )
}

pub(crate) fn compute_ui_build_fingerprint_scope(scope: &UiWatchScope) -> UiBuildFingerprint {
    let overlay = scope.overlay();
    compute_ui_build_fingerprint_with_overlay(
        &overlay,
        scope.config_path.as_deref(),
        &scope.plugin_roots,
        &scope.builtin_plugin_roots,
        &scope.embedded_plugin_assets,
    )
}

pub(crate) fn compute_ui_build_fingerprint(cfg: &crate::ServerConfig) -> UiBuildFingerprint {
    let overlay = UiAssetOverlay::from_config(cfg);
    compute_ui_build_fingerprint_with_overlay(
        &overlay,
        cfg.config_path.as_deref(),
        &cfg.plugin_roots,
        &cfg.builtin_plugin_roots,
        &cfg.embedded_plugin_assets,
    )
}

#[cfg(test)]
pub(crate) fn compute_ui_version(fe: Option<&Path>) -> String {
    compute_ui_build_fingerprint_parts(fe, None, &[], &[], &[]).ui_build_id
}

pub(crate) fn read_asset(
    fe: Option<&Path>,
    path: &str,
) -> Option<(&'static str, &'static str, Cow<'static, [u8]>)> {
    let key = match path {
        "/manifest.json" => "/manifest.webmanifest",
        p => p,
    };
    let &(_, file, ct, fb) = ASSETS.iter().find(|a| a.0 == key)?;
    Some((ct, "no-store", read_fe_checked(fe, file, fb)?))
}

fn is_frontend_ui_dir(dir: &Path) -> bool {
    dir.is_dir()
        && (dir.join("dist/asset_manifest.json").is_file()
            || dir.join("theme/tokens.css").is_file()
            || dir.join("core/index.ts").is_file())
}

pub(crate) fn discover_frontend_dir_from(start: &Path) -> Option<PathBuf> {
    let user = std::env::var("USER").ok().filter(|u| !u.trim().is_empty());
    for anc in start.ancestors() {
        let ui_dir = anc.join("ui");
        if is_frontend_ui_dir(&ui_dir) {
            return Some(ui_dir);
        }
        if anc.file_name() == Some(OsStr::new("ui")) && is_frontend_ui_dir(anc) {
            return Some(anc.to_path_buf());
        }
        if let Some(ref u) = user {
            let ws_ui = anc.join("experimental/users").join(u).join("impromptu/ui");
            if is_frontend_ui_dir(&ws_ui) {
                return Some(ws_ui);
            }
        }
    }
    None
}

pub(crate) fn discover_frontend_dir() -> Option<PathBuf> {
    let roots = [
        std::env::current_dir().ok(),
        std::env::var_os("IMP_REPO_ROOT").map(PathBuf::from),
        std::env::current_exe().ok(),
    ];
    for root in roots.into_iter().flatten() {
        if let Some(found) = discover_frontend_dir_from(&root) {
            return Some(found);
        }
    }
    None
}

pub fn resolve_frontend_dir(raw: &str) -> Result<PathBuf, String> {
    let d = resolve_path(raw).ok_or("frontend_dir path must not be empty")?;
    d.is_dir()
        .then_some(d.clone())
        .ok_or_else(|| format!("frontend dir not found: {}", d.display()))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime_ns))
}

fn collect_ts_files(dir: &Path, depth: usize, out: &mut BTreeMap<PathBuf, FileStamp>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if path.is_dir() {
            if matches!(name, "dist" | "node_modules" | ".git" | "target") {
                continue;
            }
            collect_ts_files(&path, depth - 1, out);
        } else if matches!(
            path.extension().and_then(OsStr::to_str),
            Some("ts" | "tsx")
        ) {
            if let Some(stamp) = file_stamp(&path) {
                out.insert(path, stamp);
            }
        }
    }
}

fn scan_ts_sources(dir: &Path) -> BTreeMap<PathBuf, FileStamp> {
    let mut out = BTreeMap::new();
    collect_ts_files(dir, 3, &mut out);
    if dir.file_name() == Some(OsStr::new("ui")) {
        collect_ts_files(&dir.join("theme"), 3, &mut out);
        collect_ts_files(&dir.join("components"), 3, &mut out);
        collect_ts_files(&dir.join("core"), 3, &mut out);
        collect_ts_files(&dir.join("gallery"), 3, &mut out);
        if let Some(repo_dir) = dir.parent() {
            if let Ok(plugins) = std::fs::read_dir(repo_dir.join("plugins")) {
                for entry in plugins.filter_map(Result::ok) {
                    collect_ts_files(&entry.path().join("ui"), 3, &mut out);
                }
            }
        }
    }
    out
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn find_workspace_node_tsc(start: &Path) -> Option<(PathBuf, PathBuf)> {
    for anc in start.ancestors() {
        let node = anc.join("third_party/nodejs/stable/bin/node");
        let ts_dir = anc.join("third_party/javascript/node_modules/typescript");
        if node.is_file() && ts_dir.is_dir() {
            let direct = ts_dir.join("v6_0_3/bin/tsc");
            if direct.is_file() {
                return Some((node, direct));
            }
            if let Ok(entries) = std::fs::read_dir(&ts_dir) {
                let mut vers: Vec<PathBuf> = entries
                    .filter_map(Result::ok)
                    .map(|e| e.path().join("bin/tsc"))
                    .filter(|p| p.is_file())
                    .collect();
                vers.sort();
                if let Some(tsc) = vers.pop() {
                    return Some((node, tsc));
                }
            }
        }
    }
    None
}

fn resolve_ts_compiler_env(repo_root: &Path) -> Option<(Option<PathBuf>, PathBuf)> {
    let env_node = std::env::var_os("NODE_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    if let Some(tsc) = std::env::var_os("TSC_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some((env_node, tsc));
    }
    if let Some(tsc) = find_in_path("tsc") {
        return Some((env_node, tsc));
    }
    let local_tsc = repo_root.join("node_modules/.bin/tsc");
    if local_tsc.is_file() {
        return Some((env_node, local_tsc));
    }
    if let Some((node, tsc)) = find_workspace_node_tsc(repo_root) {
        return Some((Some(node), tsc));
    }
    None
}

fn find_repo_build_root(dir: &Path) -> Option<PathBuf> {
    for anc in dir.ancestors() {
        if anc.join("ui/scripts/build_frontend.sh").is_file() {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn find_tsconfig(dir: &Path) -> Option<PathBuf> {
    for anc in dir.ancestors().take(3) {
        let cfg = anc.join("tsconfig.json");
        if cfg.is_file() {
            return Some(cfg);
        }
    }
    None
}

async fn run_ts_build(dir: &Path) -> Result<(), String> {
    let mut cmd = if let Some(root) = find_repo_build_root(dir) {
        let script = root.join("ui/scripts/build_frontend.sh");
        let mut c = Command::new("bash");
        c.arg(&script).arg("--root").arg(&root);
        if let Some((node, tsc)) = resolve_ts_compiler_env(&root) {
            c.env("TSC_BIN", &tsc);
            if let Some(n) = node {
                c.env("NODE_BIN", &n);
            }
        }
        c
    } else if let Some(tsconfig) = find_tsconfig(dir) {
        let root = tsconfig.parent().unwrap_or(dir);
        let Some((node, tsc)) = resolve_ts_compiler_env(root) else {
            return Err("tsc not found in PATH, TSC_BIN, or node_modules".into());
        };
        let mut c = if let Some(n) = node {
            let mut ncmd = Command::new(n);
            ncmd.arg(&tsc);
            ncmd
        } else {
            Command::new(&tsc)
        };
        c.arg("-p").arg(&tsconfig);
        c
    } else {
        return Err("no ui/scripts/build_frontend.sh or tsconfig.json found".into());
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(TS_BUILD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("tsc timed out after {}s", TS_BUILD_TIMEOUT.as_secs()))?
        .map_err(|e| format!("failed to run frontend build: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let detail = stderr.trim();
    let msg = if detail.is_empty() {
        stdout.trim()
    } else {
        detail
    };
    Err(format!("tsc exited with {}: {msg}", out.status))
}

#[cfg(test)]
pub(crate) fn spawn_frontend_watcher(
    dir: PathBuf,
    iv: Duration,
    tx: watch::Sender<u64>,
    fs_wake: Arc<Notify>,
    stop: CancellationToken,
) {
    spawn_ui_watcher(
        UiWatchScope {
            frontend_dir: Some(dir),
            ..Default::default()
        },
        iv,
        tx,
        fs_wake,
        stop,
    );
}

pub(crate) fn spawn_ui_watcher(
    scope: UiWatchScope,
    iv: Duration,
    tx: watch::Sender<u64>,
    fs_wake: Arc<Notify>,
    stop: CancellationToken,
) {
    let max_poll = if scope.ui_assets_root.is_some() {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(75)
    };
    let poll = iv.clamp(Duration::from_millis(10), max_poll);
    tokio::spawn(async move {
        let mut last = compute_ui_build_fingerprint_scope(&scope);
        // Never invoke `run_ts_build` against a staged/read-only `IMP_UI_ASSETS_ROOT` overlay.
        let ts_watch_dir = if scope.ui_assets_root.is_some() {
            None
        } else {
            scope.frontend_dir.clone()
        };
        let mut last_ts = ts_watch_dir
            .as_deref()
            .map(scan_ts_sources)
            .unwrap_or_default();
        let mut pending_compile_at: Option<Instant> = None;
        let mut pending_emit: Option<(UiBuildFingerprint, Instant)> = None;
        let mut compile_in_flight = false;
        let mut dirty_during_compile = false;
        let mut warned_missing_tsc = false;
        let asset_debounce = Duration::from_millis(120);
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Result<(), String>>();

        stop.run_until_cancelled(async {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(poll) => {}
                    _ = fs_wake.notified() => {}
                    Some(res) = done_rx.recv() => {
                        compile_in_flight = false;
                        if let Err(err) = res {
                            if err.contains("not found") {
                                if !warned_missing_tsc {
                                    warned_missing_tsc = true;
                                    eprintln!("[ui] hot-reload: .ts/.tsx changed, {err} — serving existing dist/");
                                }
                            } else {
                                eprintln!("[ui] hot-reload ts compile failed: {err}");
                            }
                        }
                        if dirty_during_compile {
                            dirty_during_compile = false;
                            pending_compile_at = Some(Instant::now());
                        }
                    }
                }

                if let Some(dir) = ts_watch_dir.as_deref() {
                    let next_ts = scan_ts_sources(dir);
                    if next_ts != last_ts {
                        last_ts = next_ts;
                        if compile_in_flight {
                            dirty_during_compile = true;
                        } else {
                            pending_compile_at = Some(Instant::now());
                        }
                    }

                    if !compile_in_flight {
                        if let Some(at) = pending_compile_at {
                            if at.elapsed() >= TS_DEBOUNCE {
                                pending_compile_at = None;
                                compile_in_flight = true;
                                let build_dir = dir.to_path_buf();
                                let tx_done = done_tx.clone();
                                tokio::spawn(async move {
                                    let res = run_ts_build(&build_dir).await;
                                    let _ = tx_done.send(res);
                                });
                            }
                        }
                    }
                }

                let next = compute_ui_build_fingerprint_scope(&scope);
                if next.ui_build_id == last.ui_build_id {
                    pending_emit = None;
                } else {
                    match &mut pending_emit {
                        Some((fp, since)) if fp.ui_build_id == next.ui_build_id => {
                            if !compile_in_flight && since.elapsed() >= asset_debounce {
                                last = next;
                                pending_emit = None;
                                tx.send_modify(|g| *g = g.saturating_add(1));
                            }
                        }
                        _ => {
                            pending_emit = Some((next, Instant::now()));
                        }
                    }
                }
            }
        })
        .await;
    });
}

pub(crate) fn apply_fail_safe_fs_change(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    frontend_gen: &watch::Sender<u64>,
    payload: &Value,
) -> Result<bool, String> {
    let mut paths: Vec<String> = payload
        .get("paths")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if paths.is_empty() {
        if let Some(p) = payload.get("path").and_then(Value::as_str) {
            paths.push(p.to_string());
        }
    }
    let touches_cfg = cfg_path.is_some_and(|cp| {
        let cs = cp.to_string_lossy();
        paths.iter().any(|p| p == cs.as_ref() || p.ends_with(".toml"))
    });
    let plugin_manifests: Vec<&str> = paths
        .iter()
        .filter(|p| p.ends_with("plugin.toml"))
        .map(String::as_str)
        .collect();
    let touches_layout = paths.iter().any(|p| {
        p.ends_with(".tmux")
            || p.ends_with(".json")
            || p.ends_with(".jsonc")
            || p.ends_with(".html")
            || p.ends_with(".ts")
            || p.ends_with(".mts")
            || p.ends_with(".js")
            || p.ends_with(".mjs")
            || p.ends_with(".css")
    });
    if !touches_cfg && plugin_manifests.is_empty() && !touches_layout {
        return Ok(false);
    }
    let cache_dir = impromptu_core::stack::default_ui_cache_dir();
    for raw in paths.iter().filter(|p| p.ends_with(".ts") || p.ends_with(".mts")) {
        let p = Path::new(raw);
        if p.is_file() {
            if let Err(err) = impromptu_core::stack::strip_typescript_cached(p, &cache_dir, None) {
                let msg = format!("hot-reload rejected invalid TypeScript '{raw}': {err}");
                eprintln!("[ui] {msg}; preserving last known-good state");
                let _ = emit_plugin_event(
                    store,
                    "ui",
                    "hot_reload.error",
                    "human",
                    json!({ "error": msg, "paths": paths }),
                );
                return Err(msg);
            }
        }
    }

    if let Some(cp) = cfg_path.filter(|_| touches_cfg && cp_exists(cfg_path)) {
        if let Err(err) = try_load_config::<Value>(cp) {
            let msg = format!("hot-reload rejected invalid config '{}': {err}", cp.display());
            eprintln!("[ui] {msg}; preserving last known-good state");
            let _ = emit_plugin_event(
                store,
                "ui",
                "hot_reload.error",
                "human",
                json!({ "error": msg, "paths": paths }),
            );
            return Err(msg);
        }
    }
    for mf in &plugin_manifests {
        let p = Path::new(mf);
        if p.is_file() {
            if let Err(err) = load_spec_from_path(p, cfg_path) {
                let msg = format!("hot-reload rejected invalid plugin manifest '{mf}': {err}");
                eprintln!("[ui] {msg}; preserving last known-good state");
                let _ = emit_plugin_event(
                    store,
                    "ui",
                    "hot_reload.error",
                    "human",
                    json!({ "error": msg, "paths": paths }),
                );
                return Err(msg);
            }
        }
    }

    if touches_cfg || !plugin_manifests.is_empty() {
        if let Err(err) = crate::plugins::seed_and_list_plugins(store, cfg_path, plugin_roots) {
            let msg = format!("hot-reload failed to refresh plugins: {err}");
            eprintln!("[ui] {msg}; preserving last known-good state");
            let _ = emit_plugin_event(
                store,
                "ui",
                "hot_reload.error",
                "human",
                json!({ "error": msg, "paths": paths }),
            );
            return Err(msg);
        }
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(store, cfg_path, plugin_roots, &[]) {
            eprintln!("[ui] sync_plugin_skills_to_store (hot_reload): {e}");
        }
    }
    frontend_gen.send_modify(|n| *n = n.wrapping_add(1));
    let _ = emit_plugin_event(
        store,
        "ui",
        "hot_reload.applied",
        "human",
        json!({ "paths": paths }),
    );
    Ok(true)
}

fn cp_exists(cfg_path: Option<&Path>) -> bool {
    cfg_path.is_some_and(Path::is_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_services::auto_update::is_valid_executable_header;

    #[test]
    fn discover_frontend_dir_walks_ancestors() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        let core = ui.join("core");
        let nested = dir.path().join("ui/src/nested");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(core.join("index.ts"), "export {};\n").unwrap();

        assert_eq!(discover_frontend_dir_from(&nested), Some(ui.clone()));
        assert_eq!(discover_frontend_dir_from(dir.path()), Some(ui.clone()));

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(discover_frontend_dir_from(empty.path()), None);
    }

    #[test]
    fn read_fe_resolves_static_manifest_webmanifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("static")).unwrap();
        std::fs::write(dir.path().join("static/manifest.webmanifest"), "{\"name\":\"disk\"}\n")
            .unwrap();
        let (_, _, body) = read_asset(Some(dir.path()), "/manifest.webmanifest").unwrap();
        assert_eq!(body.as_ref(), b"{\"name\":\"disk\"}\n");
    }

    #[tokio::test] // allow_core_test
    async fn binary_watcher_validates_headers_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let (watched, txt) = (dir.path().join("watched-ui"), dir.path().join("plain.txt"));
        assert!(resolve_frontend_dir("   ").is_err() && read_binary_stamp(&watched).is_none());
        std::fs::write(&watched, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(&txt, "not-an-exec").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &watched,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let stamp = read_binary_stamp(&watched).unwrap();
        assert!(is_valid_executable_header(&watched) && !is_valid_executable_header(&txt));
        let stop = CancellationToken::new();
        let sc = stop.clone();
        let t = tokio::spawn(async move {
            wait_for_binary_update(&watched, Some(stamp), Duration::from_millis(20), sc).await
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        stop.cancel();
        assert!(t.await.unwrap().is_none());
    }

    #[tokio::test] // allow_core_test
    async fn ts_change_triggers_build_frontend_and_sse_reload() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        let scripts = ui.join("scripts");
        let core = ui.join("core");
        let dist = core.join("dist");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(core.join("index.ts"), "/* ts-v1 */\n").unwrap();
        std::fs::write(dist.join("index.js"), "/* js-v1 */\n").unwrap();
        let build_script = scripts.join("build_frontend.sh");
        std::fs::write(
            &build_script,
            "#!/usr/bin/env bash\ncp \"$2/ui/core/index.ts\" \"$2/ui/core/dist/index.js\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &build_script,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();

        let (tx, mut rx) = watch::channel(0u64);
        let stop = CancellationToken::new();
        spawn_frontend_watcher(
            ui.clone(),
            Duration::from_millis(15),
            tx,
            Arc::new(Notify::new()),
            stop.clone(),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        std::fs::write(core.join("index.ts"), "/* ts-v2 */\n").unwrap();

        let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
        assert!(changed.is_ok(), "expected ts edit to trigger build and reload");
        assert_eq!(*rx.borrow(), 1);
        assert_eq!(
            std::fs::read_to_string(dist.join("index.js")).unwrap(),
            "/* ts-v2 */\n"
        );
        stop.cancel();
    }

    #[test]
    fn cli_hot_reload_and_toml_config_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let fe = dir.path().join("assets");
        std::fs::create_dir_all(&fe).unwrap();

        let cfg_default = dir.path().join("default.toml");
        std::fs::write(&cfg_default, "[store]\npath = \"/tmp/s.db\"\n").unwrap();
        let def_args = crate::UiServeArgs {
            port: 0,
            ..Default::default()
        };
        let (cfg_def, watch_def) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_default), def_args.clone(), None)
                .unwrap();
        assert!(cfg_def.hot_reload && watch_def.is_some());

        let cfg_on = dir.path().join("on.toml");
        std::fs::write(
            &cfg_on,
            format!("[ui]\nhot_reload = true\nfrontend_dir = \"{}\"\n", fe.display()),
        )
        .unwrap();
        let (cfg, watch) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_on), def_args.clone(), None)
                .unwrap();
        assert!(cfg.hot_reload && watch.is_some());
        assert_eq!(cfg.frontend_dir, Some(fe.clone()));

        let no_hr_args = crate::UiServeArgs {
            no_hot_reload: true,
            ..def_args.clone()
        };
        let (cfg_no_hr, watch_no_hr) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_on), no_hr_args, None)
                .unwrap();
        assert!(!cfg_no_hr.hot_reload && watch_no_hr.is_none());

        let cfg_off = dir.path().join("off.toml");
        std::fs::write(&cfg_off, "[ui]\nhot_reload = false\n").unwrap();
        let (cfg_cfg_off, watch_cfg_off) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_off), def_args.clone(), None)
                .unwrap();
        assert!(!cfg_cfg_off.hot_reload && watch_cfg_off.is_none());
        let on_args = crate::UiServeArgs {
            hot_reload: true,
            ..def_args
        };
        let (cfg_cli, watch_cli) =
            crate::Ui::build_cli_server_config(db, Some(&cfg_off), on_args, None).unwrap();
        assert!(cfg_cli.hot_reload && watch_cli.is_some());
    }

    #[test]
    fn fail_safe_fs_change_preserves_last_known_good_on_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, "[ui]\nhot_reload = true\n").unwrap();
        let store = impromptu_store::in_memory_store();
        let (tx, _rx) = watch::channel(0u64);

        let payload = json!({ "paths": [cfg.to_string_lossy()] });
        assert!(apply_fail_safe_fs_change(&store, Some(&cfg), &[], &tx, &payload).unwrap());
        assert_eq!(*tx.borrow(), 1);

        // Corrupt config.toml -> fail-safe rejects reload, emits hot_reload.error, keeps gen=1.
        std::fs::write(&cfg, "[ui\nbroken = [").unwrap();
        let err = apply_fail_safe_fs_change(&store, Some(&cfg), &[], &tx, &payload).unwrap_err();
        assert!(err.contains("hot-reload rejected invalid config"), "got: {err}");
        assert_eq!(*tx.borrow(), 1, "frontend_gen must not bump on invalid config");
        let events = store.events_since(0, Some(100)).unwrap();
        assert!(
            events.iter().any(|e| e.kind == "hot_reload.error"),
            "expected hot_reload.error event, got: {events:?}"
        );
    }

    #[test]
    fn compute_ui_version_tracks_theme_core_components_dist_and_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        std::fs::create_dir_all(&ui).unwrap();

        let cases: &[(&str, &str)] = &[
            ("theme/tokens.css", ":root { --imp-test-token: 1px; }\n"),
            ("theme/dist/theme.js", "export const t = 1;\n"),
            ("core/dist/index.js", "export const c = 1;\n"),
            ("components/dist/button.js", "export const b = 1;\n"),
            ("dist/boot.js", "export const boot = 1;\n"),
            ("static/manifest.webmanifest", "{\"name\":\"Impromptu\"}\n"),
        ];

        let mut prev = compute_ui_version(Some(&ui));
        for (rel, body) in cases {
            let p = ui.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            let next = compute_ui_version(Some(&ui));
            assert_ne!(next, prev, "compute_ui_version must change when {rel} updates");
            prev = next;
        }
    }

    #[test]
    fn ui_build_fingerprint_splits_css_only_vs_js_and_tracks_stack_plugin_ui() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        std::fs::create_dir_all(ui.join("theme")).unwrap();
        std::fs::write(ui.join("theme/tokens.css"), ":root { --imp-a: 1px; }\n").unwrap();

        let stack_plugin = dir.path().join("stack_layer/plugins/demo_plug");
        std::fs::create_dir_all(stack_plugin.join("ui")).unwrap();
        std::fs::write(
            stack_plugin.join("plugin.toml"),
            "name = \"demo_plug\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(stack_plugin.join("ui/style.css"), ".x { opacity: 1; }\n").unwrap();
        std::fs::write(stack_plugin.join("ui/index.js"), "export const v = 1;\n").unwrap();

        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            format!(
                "[[stack]]\nlabel = \"local\"\npath = \"{}\"\n",
                dir.path().join("stack_layer").display()
            ),
        )
        .unwrap();

        let fp0 = compute_ui_build_fingerprint_parts(Some(&ui), Some(&cfg), &[], &[], &[]);
        let fp0_repeat = compute_ui_build_fingerprint_parts(Some(&ui), Some(&cfg), &[], &[], &[]);
        assert_eq!(fp0, fp0_repeat, "ui_build_id must be deterministic");
        assert_eq!(fp0.ui_build_id.len(), 16);

        // CSS-only edit in a [[stack]] plugin updates css_build_id + ui_build_id while keeping non_css_build_id stable.
        std::fs::write(stack_plugin.join("ui/style.css"), ".x { opacity: 0.9; }\n").unwrap();
        let fp_css = compute_ui_build_fingerprint_parts(Some(&ui), Some(&cfg), &[], &[], &[]);
        assert_ne!(fp_css.ui_build_id, fp0.ui_build_id);
        assert_ne!(fp_css.css_build_id, fp0.css_build_id);
        assert_eq!(
            fp_css.non_css_build_id, fp0.non_css_build_id,
            "CSS-only edit must keep non_css_build_id identical"
        );

        // JS edit in a [[stack]] plugin updates non_css_build_id + ui_build_id.
        std::fs::write(stack_plugin.join("ui/index.js"), "export const v = 2;\n").unwrap();
        let fp_js = compute_ui_build_fingerprint_parts(Some(&ui), Some(&cfg), &[], &[], &[]);
        assert_ne!(fp_js.ui_build_id, fp_css.ui_build_id);
        assert_ne!(fp_js.non_css_build_id, fp_css.non_css_build_id);
        assert_eq!(fp_js.css_build_id, fp_css.css_build_id);
    }

    #[tokio::test] // allow_core_test
    async fn ui_watcher_detects_stack_plugin_ui_edit_without_frontend_dir() {
        let dir = tempfile::tempdir().unwrap();
        let stack_plugin = dir.path().join("stack_layer/plugins/live_plug");
        std::fs::create_dir_all(stack_plugin.join("ui")).unwrap();
        std::fs::write(
            stack_plugin.join("plugin.toml"),
            "name = \"live_plug\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(stack_plugin.join("ui/view.js"), "export const n = 1;\n").unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            format!(
                "[[stack]]\nlabel = \"live\"\npath = \"{}\"\n",
                dir.path().join("stack_layer").display()
            ),
        )
        .unwrap();

        let (tx, mut rx) = watch::channel(0u64);
        let stop = CancellationToken::new();
        spawn_ui_watcher(
            UiWatchScope {
                config_path: Some(cfg),
                ..Default::default()
            },
            Duration::from_millis(15),
            tx,
            Arc::new(Notify::new()),
            stop.clone(),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        std::fs::write(stack_plugin.join("ui/view.js"), "export const n = 2;\n").unwrap();
        let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
        assert!(changed.is_ok(), "[[stack]] plugin UI edit must bump frontend_gen");
        assert_eq!(*rx.borrow(), 1);
        stop.cancel();
    }
}
