//! Content-hashed immutable asset serving (`/assets/<sha16>/ui/*` and
//! `/plugin-assets/<plugin>/<sha16>/*`), strict per-request 128-bit nonced CSP
//! v2 shell builder, top-level hardening headers, and `GET /api/version`.

use crate::api::run_json_for_store;
use crate::server::{
    blocking, if_none_match_hit, resolve_server_ui_theme, ApiErr, AppState, ResolvedServerUiTheme,
    SW_BASE_PATH_PLACEHOLDER, SW_INSTANCE_ID_PLACEHOLDER, SW_VERSION_PLACEHOLDER,
};
use axum::body::{Body, Bytes, HttpBody as _};
use axum::extract::{OriginalUri, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu_core::plugin::{is_valid_plugin_ident, load_spec_from_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Minimum client Store schema version compatible with this server (`GET /api/version`).
pub const MIN_CLIENT_SCHEMA_VERSION: u64 = 1;

/// Opt-in environment variable pointing at an Impromptu static-asset overlay root
/// (`<root>/ui/**` and `<root>/<plugin_subdir>/<plugin>/{ui,assets}/**`).
/// When unset (or before the directory is created), compiled-in embedded assets remain active.
pub const UI_ASSETS_ROOT_ENV: &str = "IMP_UI_ASSETS_ROOT";

const MAX_OVERLAY_FILE_HASH_CACHE: usize = 4096;

const MAX_UI_ASSET_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PLUGIN_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PLUGIN_ASSET_FILES: usize = 1_024;
const MAX_PLUGIN_ASSET_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CACHED_PLUGIN_DIRS: usize = 64;
const GZIP_MIN_BYTES: usize = 512;
const GZIP_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Concatenated domain-free UI stylesheet (`ui/theme.css` + `ui/boot.css` + all non-lazy
/// `ui/components/*.css`) served under immutable `/assets/<manifest_hash>/ui/bundle.css`.
const UI_CSS_BUNDLE_LOGICAL: &str = "ui/bundle.css";
/// Concatenated full UI stylesheet (including lazy `LAZY_UI_CSS` sheets) served under immutable
/// `/assets/<manifest_hash>/ui/all.css` so `/__gallery` paints every component styled on frame 1.
const UI_CSS_ALL_LOGICAL: &str = "ui/all.css";
/// Strictly on-demand UI component assets (never pre-bundled or modulepreloaded on MVP shell).
const LAZY_ANNOTATOR_CSS: &str = "ui/components/canvas_annotator.css";
const LAZY_ANNOTATOR_JS: &str = "ui/components/canvas_annotator.js";
const LAZY_DIFF_VIEW_CSS: &str = "ui/components/diff_view.css";
const LAZY_DIFF_VIEW_JS: &str = "ui/components/diff_view.js";
const LAZY_UI_CSS: &[&str] = &[LAZY_ANNOTATOR_CSS, LAZY_DIFF_VIEW_CSS];
const LAZY_UI_JS: &[&str] = &[LAZY_ANNOTATOR_JS, LAZY_DIFF_VIEW_JS];
/// Concatenated per-plugin v2 stylesheet (`ui/*.css` + `ui/dist/*.css`) served under authenticated
/// immutable `/plugin-assets/<plugin>/<sha16>/ui/bundle.css`.
const PLUGIN_CSS_BUNDLE_REL: &str = "ui/bundle.css";
const IMMUTABLE_PUBLIC_CC: &str = "public, max-age=31536000, immutable";
const IMMUTABLE_PRIVATE_CC: &str = "private, max-age=31536000, immutable";
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";
const PERMISSIONS_POLICY_MIC_SELF: &str =
    "camera=(), microphone=(self), geolocation=(), payment=(), usb=()";
pub(crate) const SANDBOX_ASSET_CSP: &str = "default-src 'none'; sandbox";
const SW_MANIFEST_PLACEHOLDER: &str = "__IMP_ASSET_MANIFEST_HASH__";

/// A single `(relative_path, bytes)` entry in an [`EmbeddedUiAssetBundle`].
pub type EmbeddedUiAssetEntry = (&'static str, &'static [u8]);

/// Compiled `ui/dist/**` asset bundle injected from the zero-dep leaf crate
/// `impromptu_ui_assets` at binary/test startup so `impromptu_ui` itself stays
/// 100% cached across frontend `.ts`/`.css` rebuilds.
#[derive(Clone, Copy)]
pub struct EmbeddedUiAssetBundle {
    pub manifest_json: &'static str,
    pub sw_js: &'static [u8],
    pub theme_css: &'static str,
    pub llms_txt: &'static str,
    pub custom_elements_json: &'static str,
    pub asset_count: usize,
    pub asset_at: fn(usize) -> Option<EmbeddedUiAssetEntry>,
    pub lookup_asset: fn(&str) -> Option<&'static [u8]>,
}

static REGISTERED_UI_ASSETS: OnceLock<EmbeddedUiAssetBundle> = OnceLock::new();

/// Registers the compiled `ui/dist/**` asset bundle (idempotent; first registration wins).
pub fn register_embedded_ui_assets(bundle: EmbeddedUiAssetBundle) {
    let _ = REGISTERED_UI_ASSETS.set(bundle);
}

/// Registers a zero-dep `impromptu_ui_assets` leaf crate with `impromptu_ui`.
#[macro_export]
macro_rules! register_ui_assets {
    ($assets_crate:ident) => {
        $crate::register_embedded_ui_assets($crate::EmbeddedUiAssetBundle {
            manifest_json: $assets_crate::MANIFEST_JSON,
            sw_js: $assets_crate::SW_JS,
            theme_css: $assets_crate::THEME_CSS,
            llms_txt: $assets_crate::LLMS_TXT,
            custom_elements_json: $assets_crate::CUSTOM_ELEMENTS_JSON,
            asset_count: $assets_crate::asset_count(),
            asset_at: $assets_crate::asset_at,
            lookup_asset: $assets_crate::lookup_asset,
        })
    };
}

#[cfg(test)]
fn default_test_embedded_ui_assets() -> EmbeddedUiAssetBundle {
    EmbeddedUiAssetBundle {
        manifest_json: impromptu_ui_assets::MANIFEST_JSON,
        sw_js: impromptu_ui_assets::SW_JS,
        theme_css: impromptu_ui_assets::THEME_CSS,
        llms_txt: impromptu_ui_assets::LLMS_TXT,
        custom_elements_json: impromptu_ui_assets::CUSTOM_ELEMENTS_JSON,
        asset_count: impromptu_ui_assets::asset_count(),
        asset_at: impromptu_ui_assets::asset_at,
        lookup_asset: impromptu_ui_assets::lookup_asset,
    }
}

pub(crate) fn embedded_ui_assets_bundle() -> &'static EmbeddedUiAssetBundle {
    #[cfg(test)]
    {
        REGISTERED_UI_ASSETS.get_or_init(default_test_embedded_ui_assets)
    }
    #[cfg(not(test))]
    {
        REGISTERED_UI_ASSETS.get().expect(
            "embedded UI assets not registered: call impromptu_ui::register_ui_assets!(impromptu_ui_assets) at binary/test startup",
        )
    }
}

pub(crate) fn embedded_theme_css() -> &'static str {
    embedded_ui_assets_bundle().theme_css
}

/// Reads `dist/theme.css` plus the default `terminal-one-dark.css` preset from the active
/// confined UI directory when present and valid UTF-8, falling back to embedded assets.
/// Keeping `terminal-one-dark.css` separate preserves the 4 KiB gz `ui/dist/theme.css` budget
/// while letting self-contained inline shells (login gate, widget frame) render the default theme.
pub(crate) fn read_theme_css(overlay: &UiAssetOverlay) -> std::borrow::Cow<'static, str> {
    let read_overlay = |parts: &[&str]| -> Option<String> {
        let dir = overlay.effective_ui_dir()?;
        for root in ui_roots_for_frontend_dir(&dir) {
            if let Some(bytes) = read_confined_file(&root, parts, MAX_UI_ASSET_BYTES) {
                if let Ok(text) = String::from_utf8(bytes) {
                    return Some(text);
                }
            }
        }
        None
    };
    let base = read_overlay(&["dist", "theme.css"])
        .map(std::borrow::Cow::Owned)
        .unwrap_or_else(|| std::borrow::Cow::Borrowed(embedded_theme_css()));
    let extra = read_overlay(&["theme", "themes", "terminal-one-dark.css"])
        .map(std::borrow::Cow::Owned)
        .or_else(|| {
            (embedded_ui_assets_bundle().lookup_asset)("ui/theme/themes/terminal-one-dark.css")
                .and_then(|b| std::str::from_utf8(b).ok())
                .map(std::borrow::Cow::Borrowed)
        });
    match extra {
        Some(css) => {
            let mut out = String::with_capacity(base.len() + 1 + css.len());
            out.push_str(&base);
            out.push('\n');
            out.push_str(&css);
            std::borrow::Cow::Owned(out)
        }
        None => base,
    }
}

/// `(len, mtime_ns, ino)` metadata stamp for fast change detection without re-reading file bytes.
pub(crate) type FileMetaStamp = (u64, u128, u64);

pub(crate) fn file_meta_stamp(meta: &std::fs::Metadata) -> FileMetaStamp {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;
    (meta.len(), mtime_ns, ino)
}

/// Returns true when `stamp`'s mtime is within the last 50ms (or missing/future), guarding against
/// coarse kernel filesystem timestamps keeping `(len, mtime_ns, ino)` identical across rapid
/// same-length in-place overwrites (classic racy-mtime guard).
pub(crate) fn is_racy_mtime(stamp: FileMetaStamp) -> bool {
    let now_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    stamp.1 == 0 || now_ns.saturating_sub(stamp.1) < 50_000_000
}

/// Outcome of resolving a confined directory beneath a canonicalized `IMP_UI_ASSETS_ROOT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayDir {
    /// Overlay root or requested subdirectory does not exist yet (use fallback).
    Absent,
    /// Verified non-symlink directory strictly contained inside the canonical overlay root.
    Present(PathBuf),
    /// Disallowed segment, symlink, or non-directory entry (fail closed; do not fall back).
    Rejected,
}

/// Immutable descriptor for resolving `ui/` and plugin UI static assets from either an explicit
/// `IMP_UI_ASSETS_ROOT` overlay or the legacy `frontend_dir` / embedded fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UiAssetOverlay {
    pub root: Option<PathBuf>,
    pub plugin_subdirs: Vec<PathBuf>,
    pub frontend_dir: Option<PathBuf>,
}

fn resolve_confined_subdir(canon_root: &Path, rel: &Path) -> OverlayDir {
    let mut cur = canon_root.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(os) = comp else {
            return OverlayDir::Rejected;
        };
        let Some(seg) = os.to_str() else {
            return OverlayDir::Rejected;
        };
        if !is_clean_segment(seg) {
            return OverlayDir::Rejected;
        }
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return OverlayDir::Absent,
            _ => return OverlayDir::Rejected,
        }
    }
    match std::fs::canonicalize(&cur) {
        Ok(canon) if canon.starts_with(canon_root) => OverlayDir::Present(canon),
        Err(e) if e.kind() == ErrorKind::NotFound => OverlayDir::Absent,
        _ => OverlayDir::Rejected,
    }
}

impl UiAssetOverlay {
    pub(crate) fn from_config(cfg: &crate::ServerConfig) -> Self {
        Self {
            root: cfg.ui_assets_root.clone(),
            plugin_subdirs: cfg.ui_assets_plugin_subdirs.clone(),
            frontend_dir: cfg.frontend_dir.clone(),
        }
    }

    /// Canonicalizes the configured overlay root itself (allowing atomic top-level symlink swaps
    /// such as `ui-assets -> .ui-assets-releases/<id>`), returning `None` when unset or absent.
    pub(crate) fn canonical_root(&self) -> Option<PathBuf> {
        let root = self.root.as_deref()?;
        std::fs::canonicalize(root).ok().filter(|p| p.is_dir())
    }

    pub(crate) fn overlay_ui_dir_checked(&self) -> OverlayDir {
        let Some(canon) = self.canonical_root() else {
            return OverlayDir::Absent;
        };
        resolve_confined_subdir(&canon, Path::new("ui"))
    }

    /// Returns the active `ui/` disk directory. When `IMP_UI_ASSETS_ROOT` is configured, never
    /// falls back to `frontend_dir` so an un-staged server stays isolated from its working dir and
    /// serves compiled-in embedded assets until the overlay directory is atomically populated.
    pub(crate) fn effective_ui_dir(&self) -> Option<PathBuf> {
        if self.root.is_some() {
            match self.overlay_ui_dir_checked() {
                OverlayDir::Present(dir) => Some(dir),
                OverlayDir::Absent | OverlayDir::Rejected => None,
            }
        } else {
            self.frontend_dir.clone()
        }
    }

    /// Resolves `<root>/<plugin_subdir>/<dir_name>` for a registered plugin when it contains a
    /// `ui/` or `assets/` directory, rejecting symlinks at every segment beneath `canon_root`.
    pub(crate) fn overlay_plugin_dir_checked(&self, plugin: &str) -> OverlayDir {
        if !is_valid_plugin_ident(plugin) || !is_clean_segment(plugin) {
            return OverlayDir::Rejected;
        }
        let Some(canon) = self.canonical_root() else {
            return OverlayDir::Absent;
        };
        let default_sub = [PathBuf::from("plugins")];
        let subdirs: &[PathBuf] = if self.plugin_subdirs.is_empty() {
            &default_sub
        } else {
            &self.plugin_subdirs
        };
        for sub in subdirs {
            let sub_dir = match resolve_confined_subdir(&canon, sub) {
                OverlayDir::Present(d) => d,
                OverlayDir::Absent => continue,
                OverlayDir::Rejected => return OverlayDir::Rejected,
            };
            let pdir = match resolve_confined_subdir(&sub_dir, Path::new(plugin)) {
                OverlayDir::Present(d) => d,
                OverlayDir::Absent => continue,
                OverlayDir::Rejected => return OverlayDir::Rejected,
            };
            let mut has_ui = false;
            for asset_sub in ["ui", "assets"] {
                match std::fs::symlink_metadata(pdir.join(asset_sub)) {
                    Ok(meta) if meta.file_type().is_symlink() => return OverlayDir::Rejected,
                    Ok(meta) if meta.is_dir() => has_ui = true,
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    _ => return OverlayDir::Rejected,
                }
            }
            if has_ui {
                return OverlayDir::Present(pdir);
            }
        }
        OverlayDir::Absent
    }

    /// Lists all confined, non-symlink plugin directories with `ui/` or `assets/` under `root`.
    pub(crate) fn overlay_plugin_dirs(&self) -> Vec<PathBuf> {
        let Some(canon) = self.canonical_root() else {
            return Vec::new();
        };
        let default_sub = [PathBuf::from("plugins")];
        let subdirs: &[PathBuf] = if self.plugin_subdirs.is_empty() {
            &default_sub
        } else {
            &self.plugin_subdirs
        };
        let mut out = BTreeSet::new();
        for sub in subdirs {
            let OverlayDir::Present(sub_dir) = resolve_confined_subdir(&canon, sub) else {
                continue;
            };
            let Ok(rd) = std::fs::read_dir(&sub_dir) else {
                continue;
            };
            for ent in rd.flatten() {
                let name_os = ent.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if !is_valid_plugin_ident(name) || !is_clean_segment(name) {
                    continue;
                }
                let OverlayDir::Present(pdir) = resolve_confined_subdir(&sub_dir, Path::new(name))
                else {
                    continue;
                };
                let has_ui = ["ui", "assets"].iter().any(|s| {
                    std::fs::symlink_metadata(pdir.join(s))
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
                });
                if has_ui {
                    out.insert(pdir);
                }
            }
        }
        out.into_iter().collect()
    }
}

pub(crate) fn embedded_llms_txt() -> &'static str {
    embedded_ui_assets_bundle().llms_txt
}

pub(crate) fn embedded_custom_elements_json() -> &'static str {
    embedded_ui_assets_bundle().custom_elements_json
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AssetManifestEntry {
    pub sha256: String,
    pub sha16: String,
    pub bytes: u64,
    pub gzip_bytes: u64,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AssetManifest {
    pub schema_version: u32,
    pub asset_manifest_hash: String,
    pub ui_version: String,
    pub theme_bootstrap: String,
    pub assets: BTreeMap<String, AssetManifestEntry>,
}

impl AssetManifest {
    /// Returns `/assets/<asset_manifest_hash>/<logical_path>` for a registered public UI asset
    /// (`ui/SPEC.md` §1.2), keeping relative `./` ESM/CSS imports, prefix importmaps, and
    /// `<imp-frame>` single-prefix CSP under one content-addressed build namespace.
    pub fn asset_url(&self, logical_path: &str) -> Option<String> {
        if !self.assets.contains_key(logical_path) {
            return None;
        }
        Some(format!(
            "/assets/{}/{logical_path}",
            self.asset_manifest_hash
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiVersionResponse {
    pub build_id: String,
    pub ui_version: String,
    pub ui_build_id: String,
    pub css_build_id: String,
    pub hot_reload_watching: bool,
    pub asset_manifest_hash: String,
    pub schema_version: u64,
    pub min_client_schema: u64,
}

static EMBEDDED_MANIFEST: OnceLock<AssetManifest> = OnceLock::new();

pub fn embedded_asset_manifest() -> &'static AssetManifest {
    EMBEDDED_MANIFEST.get_or_init(|| {
        let m = parse_and_validate_manifest(embedded_ui_assets_bundle().manifest_json)
            .unwrap_or_else(|e| panic!("embedded ui/dist/asset_manifest.json is invalid: {e}"));
        verify_embedded_assets_parity(&m)
            .unwrap_or_else(|e| panic!("embedded UI asset pack drifted from manifest: {e}"));
        m
    })
}

/// Computes the canonical 16-hex SHA-256 `asset_manifest_hash` over sorted `assets` entries
/// (identical to `verifiers/_js_minify.py::compute_asset_manifest_hash`).
pub fn compute_asset_manifest_hash(assets: &BTreeMap<String, AssetManifestEntry>) -> String {
    let mut hasher = Sha256::new();
    for (key, entry) in assets {
        let record = format!(
            "{key}\0{}\0{}\0{}\0{}\0{}\n",
            entry.sha256, entry.sha16, entry.bytes, entry.gzip_bytes, entry.mime
        );
        hasher.update(record.as_bytes());
    }
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

fn verify_embedded_assets_parity(manifest: &AssetManifest) -> Result<(), String> {
    let bundle = embedded_ui_assets_bundle();
    let mut seen = BTreeSet::new();
    for idx in 0..bundle.asset_count {
        let Some((path, bytes)) = (bundle.asset_at)(idx) else {
            return Err(format!("embedded UI asset table truncated at index {idx}"));
        };
        if !seen.insert(path) {
            return Err(format!("duplicate embedded asset '{path}'"));
        }
        let Some(entry) = manifest.assets.get(path) else {
            return Err(format!(
                "orphan embedded asset '{path}' absent from manifest"
            ));
        };
        if bytes.len() as u64 != entry.bytes {
            return Err(format!("embedded byte count mismatch for '{path}'"));
        }
        if sha256_hex(bytes) != entry.sha256 {
            return Err(format!("embedded sha256 mismatch for '{path}'"));
        }
    }
    for key in manifest.assets.keys() {
        if !seen.contains(key.as_str()) {
            return Err(format!(
                "manifest asset '{key}' missing from embedded UI asset bundle"
            ));
        }
    }
    Ok(())
}

fn parse_and_validate_manifest(raw: &str) -> Result<AssetManifest, String> {
    let m: AssetManifest =
        serde_json::from_str(raw).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    if m.schema_version != 1 {
        return Err(format!(
            "unsupported asset_manifest schema_version {} (expected 1)",
            m.schema_version
        ));
    }
    if !is_sha16(&m.asset_manifest_hash) || m.ui_version != m.asset_manifest_hash {
        return Err("asset_manifest_hash and ui_version must be matching 16-hex digests".into());
    }
    if m.theme_bootstrap.to_ascii_lowercase().contains("</script") {
        return Err("theme_bootstrap contains forbidden </script sequence".into());
    }
    for (path, entry) in &m.assets {
        if !path.starts_with("ui/") || path.starts_with("ui/gallery/") {
            return Err(format!("asset '{path}' outside public ui/ namespace"));
        }
        let segs = validate_clean_segments(path).ok_or_else(|| format!("bad path '{path}'"))?;
        if segs.len() < 2 {
            return Err(format!("asset '{path}' missing filename"));
        }
        if !is_sha64(&entry.sha256)
            || !is_sha16(&entry.sha16)
            || !entry.sha256.starts_with(&entry.sha16)
        {
            return Err(format!("asset '{path}' has invalid sha256/sha16"));
        }
    }
    let expected_hash = compute_asset_manifest_hash(&m.assets);
    if m.asset_manifest_hash != expected_hash {
        return Err(format!(
            "asset_manifest_hash '{}' does not match canonical assets hash '{expected_hash}'",
            m.asset_manifest_hash
        ));
    }
    Ok(m)
}

/// Resolves the canonical `ui/` root from `ServerConfig::frontend_dir`.
pub(crate) fn ui_roots_for_frontend_dir(frontend_dir: &Path) -> Vec<PathBuf> {
    match std::fs::canonicalize(frontend_dir) {
        Ok(canon_fe) => vec![canon_fe],
        Err(_) => Vec::new(),
    }
}

/// Loads `dist/asset_manifest.json` from `frontend_dir`. Falls back to the embedded manifest ONLY when no on-disk manifest file exists; an unreadable, symlinked, corrupt, or invalid on-disk manifest fails loudly with `Err`.
pub(crate) fn load_asset_manifest(frontend_dir: Option<&Path>) -> Result<AssetManifest, String> {
    if let Some(dir) = frontend_dir {
        let segs = ["dist", "asset_manifest.json"];
        for ui_root in ui_roots_for_frontend_dir(dir) {
            match read_confined_file_checked(&ui_root, &segs, MAX_UI_ASSET_BYTES) {
                Ok(None) => continue,
                Ok(Some(bytes)) => {
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|e| format!("dist/asset_manifest.json is not valid UTF-8: {e}"))?;
                    return parse_and_validate_manifest(text)
                        .map_err(|e| format!("invalid dist/asset_manifest.json: {e}"));
                }
                Err(e) => {
                    return Err(format!("unreadable dist/asset_manifest.json: {e}"));
                }
            }
        }
    }
    Ok(embedded_asset_manifest().clone())
}

pub(crate) fn build_id_for_manifest(asset_manifest_hash: &str) -> String {
    match option_env!("IMP_BUILD_ID") {
        Some(raw) if !raw.trim().is_empty() => raw.trim().to_string(),
        _ => format!("{}-{asset_manifest_hash}", env!("CARGO_PKG_VERSION")),
    }
}

/// Validated CSP v3 `base64-value` nonce (`>= 128` bits of entropy, header/HTML-attribute-safe).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CspNonce(String);

/// Fills `buf` from the OS CSPRNG (`/dev/urandom`), failing closed on error.
pub(crate) fn fill_os_csprng(buf: &mut [u8]) -> Result<(), String> {
    static URANDOM: OnceLock<Result<std::fs::File, String>> = OnceLock::new();
    let file = URANDOM
        .get_or_init(|| {
            std::fs::File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    (&*file)
        .read_exact(buf)
        .map_err(|e| format!("read /dev/urandom: {e}"))
}

impl CspNonce {
    /// Generates a fresh per-request 128-bit cryptographic nonce from the OS CSPRNG.
    /// Fails closed if the OS CSPRNG is unavailable rather than degrading to predictable entropy.
    pub(crate) fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 16];
        fill_os_csprng(&mut bytes)?;
        Ok(Self(
            base64::engine::general_purpose::STANDARD.encode(bytes),
        ))
    }

    /// Parses and validates a CSP `base64-value` nonce with at least 128 bits of decoded bytes.
    #[cfg(test)]
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty()
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
        {
            return Err("invalid CSP nonce characters".into());
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw))
            .map_err(|_| "CSP nonce must be valid base64".to_string())?;
        if decoded.len() < 16 {
            return Err("CSP nonce must decode to at least 128 bits (16 bytes)".into());
        }
        Ok(Self(raw.to_string()))
    }

    #[cfg(test)]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CspNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Builds the strict v2 top-level document `Content-Security-Policy` header value (`ui/SPEC.md` §1.2).
pub(crate) fn build_v2_shell_csp(nonce: &CspNonce) -> String {
    format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}'; style-src 'self' 'nonce-{nonce}'; \
img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; worker-src 'self'; \
frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

fn csp_sha256_source(inline_script: &str) -> String {
    let digest = Sha256::digest(inline_script.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// Builds the nonce-free hash-pinned `Content-Security-Policy` for cacheable `GET /shell.html`
/// (`specs/offline.md` §4.1, `specs/mobile-native.md` §3.3).
pub(crate) fn build_v2_static_shell_csp(script_hashes: &[String]) -> String {
    let hashes = script_hashes.join(" ");
    let sep = if hashes.is_empty() { "" } else { " " };
    format!(
        "default-src 'self'; script-src 'self'{sep}{hashes}; style-src 'self'; \
img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; worker-src 'self'; \
frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

fn escape_html_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_js_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Top-level response hardening middleware (`X-Content-Type-Options: nosniff`,
/// `Referrer-Policy: same-origin`), preserving any explicit stricter route header.
pub(crate) async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    stamp_hardening_headers(resp.headers_mut());
    resp
}

pub(crate) fn stamp_hardening_headers(headers: &mut HeaderMap) {
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("same-origin"));
}

/// Transparent RFC 9110 gzip compression middleware for fixed-size textual & JSON responses.
/// Never buffers or touches `text/event-stream` SSE or any unbounded/streaming body (`size_hint().exact() == None`),
/// preserves pre-gzipped immutable assets (`Content-Encoding` already set), stamps `Vary: Accept-Encoding`,
/// and converts strong `ETag`s to weak `W/"..."` when representation bytes are encoded.
pub(crate) async fn gzip_response_middleware(req: Request, next: Next) -> Response {
    let allow_body = matches!(*req.method(), Method::GET | Method::POST);
    let is_head = req.method() == Method::HEAD;
    let want_gzip = (allow_body || is_head) && accepts_gzip(req.headers());
    let resp = next.run(req).await;
    maybe_gzip_response(resp, allow_body, is_head, want_gzip).await
}

async fn maybe_gzip_response(
    mut resp: Response,
    allow_body: bool,
    is_head: bool,
    want_gzip: bool,
) -> Response {
    if !(allow_body || is_head) {
        return resp;
    }
    let status = resp.status();
    if status == StatusCode::NOT_MODIFIED {
        if resp.headers().contains_key(header::ETAG) {
            append_vary_accept_encoding(resp.headers_mut());
            if want_gzip {
                weaken_etag_in_place(resp.headers_mut());
            }
        }
        return resp;
    }
    if status != StatusCode::OK
        || resp.headers().contains_key(header::CONTENT_ENCODING)
        || resp.headers().contains_key(header::CONTENT_RANGE)
    {
        return resp;
    }
    let compressible = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_compressible_content_type);
    if !compressible {
        return resp;
    }
    let Some(exact_len) = resp.body().size_hint().exact() else {
        // Streaming response (SSE, chunked logs, rebuild stream): pass through immediately.
        return resp;
    };
    append_vary_accept_encoding(resp.headers_mut());
    if !want_gzip || !allow_body {
        return resp;
    }
    let Ok(len) = usize::try_from(exact_len) else {
        return resp;
    };
    if !(GZIP_MIN_BYTES..=GZIP_MAX_BYTES).contains(&len) {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(raw) = axum::body::to_bytes(body, len).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let gz = if raw.len() >= 64 * 1024 {
        let buf = raw.clone();
        tokio::task::spawn_blocking(move || gzip_bytes(&buf, Compression::fast()))
            .await
            .ok()
            .flatten()
    } else {
        gzip_bytes(&raw, Compression::fast())
    };
    if let Some(gz) = gz {
        parts
            .headers
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        parts
            .headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(gz.len()));
        weaken_etag_in_place(&mut parts.headers);
        Response::from_parts(parts, Body::from(gz))
    } else {
        parts
            .headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(raw.len()));
        Response::from_parts(parts, Body::from(raw))
    }
}

pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut explicit_gzip: Option<bool> = None;
    let mut wildcard: Option<bool> = None;
    for val in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';');
            let coding = parts.next().unwrap_or("").trim();
            if coding.is_empty() {
                continue;
            }
            let mut allowed = true;
            for param in parts {
                if let Some((k, v)) = param.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("q") {
                        allowed = parse_qvalue_positive(v.trim());
                    }
                }
            }
            if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                explicit_gzip = Some(allowed);
            } else if coding == "*" {
                wildcard = Some(allowed);
            }
        }
    }
    explicit_gzip.or(wildcard).unwrap_or(false)
}

fn parse_qvalue_positive(q: &str) -> bool {
    match q.parse::<f32>() {
        Ok(v) => v.is_finite() && (0.0..=1.0).contains(&v) && v > 0.0,
        Err(_) => false,
    }
}

pub(crate) fn is_compressible_content_type(ct: &str) -> bool {
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media.is_empty() || media == "text/event-stream" {
        return false;
    }
    media.starts_with("text/")
        || matches!(
            media.as_str(),
            "application/javascript"
                | "application/x-javascript"
                | "application/json"
                | "application/manifest+json"
                | "application/xml"
                | "image/svg+xml"
        )
        || media.ends_with("+json")
        || media.ends_with("+xml")
}

pub(crate) fn gzip_bytes(raw: &[u8], level: Compression) -> Option<Bytes> {
    if raw.len() < GZIP_MIN_BYTES {
        return None;
    }
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 3), level);
    enc.write_all(raw).ok()?;
    let gz = enc.finish().ok()?;
    (gz.len() < raw.len()).then(|| Bytes::from(gz))
}

pub(crate) fn append_vary_accept_encoding(headers: &mut HeaderMap) {
    let already = headers.get_all(header::VARY).iter().any(|v| {
        v.to_str().ok().is_some_and(|s| {
            s.split(',')
                .any(|tok| tok.trim() == "*" || tok.trim().eq_ignore_ascii_case("accept-encoding"))
        })
    });
    if !already {
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

fn weaken_etag_in_place(headers: &mut HeaderMap) {
    let Some(cur) = headers.get(header::ETAG).and_then(|v| v.to_str().ok()) else {
        return;
    };
    let trimmed = cur.trim();
    if trimmed.starts_with('"') && !trimmed.starts_with("W/") {
        if let Ok(weak) = HeaderValue::from_str(&format!("W/{trimmed}")) {
            headers.insert(header::ETAG, weak);
        }
    }
}

#[derive(Clone)]
struct CachedAsset {
    etag_sha16: String,
    raw: Bytes,
    gzip: Option<Bytes>,
}

impl CachedAsset {
    fn from_vec(etag_sha16: String, mime: &str, raw: Vec<u8>) -> Self {
        let gzip = if is_compressible_content_type(mime) {
            gzip_bytes(&raw, Compression::default())
        } else {
            None
        };
        Self {
            etag_sha16,
            raw: Bytes::from(raw),
            gzip,
        }
    }
}

pub(crate) struct ResolvedServiceWorker {
    pub content_type: &'static str,
    pub cache_control: &'static str,
    pub body: Vec<u8>,
}

/// Resolves the v2 service worker (`core/dist/sw.js`) under `frontend_dir` when present,
/// substituting the active `asset_manifest_hash`, `ui_version` (`ui_build_id`), `instance_id`, and
/// `base_path` with `Cache-Control: no-store, no-cache, must-revalidate` (`specs/offline.md` §4.1).
/// Fails loudly if an on-disk `dist/asset_manifest.json` exists and is corrupt.
pub(crate) fn read_service_worker(
    overlay: &UiAssetOverlay,
    ui_version: &str,
    instance_id: &str,
    base_path: &str,
) -> Result<ResolvedServiceWorker, String> {
    let manifest = load_asset_manifest_for_overlay(overlay)?;
    let bytes = overlay
        .effective_ui_dir()
        .and_then(|dir| {
            ui_roots_for_frontend_dir(&dir).into_iter().find_map(|root| {
                read_confined_file(&root, &["core", "dist", "sw.js"], MAX_UI_ASSET_BYTES)
            })
        })
        .unwrap_or_else(|| embedded_ui_assets_bundle().sw_js.to_vec());
    let hash = manifest.asset_manifest_hash.clone();
    let ver = if ui_version.is_empty() {
        hash.as_str()
    } else {
        ui_version
    };
    let body = match std::str::from_utf8(&bytes) {
        Ok(txt)
            if txt.contains(SW_MANIFEST_PLACEHOLDER)
                || txt.contains(SW_VERSION_PLACEHOLDER)
                || txt.contains(SW_INSTANCE_ID_PLACEHOLDER)
                || txt.contains(SW_BASE_PATH_PLACEHOLDER) =>
        {
            txt.replace(SW_MANIFEST_PLACEHOLDER, &escape_js_single_quoted(&hash))
                .replace(SW_VERSION_PLACEHOLDER, &escape_js_single_quoted(ver))
                .replace(
                    SW_INSTANCE_ID_PLACEHOLDER,
                    &escape_js_single_quoted(instance_id),
                )
                .replace(
                    SW_BASE_PATH_PLACEHOLDER,
                    &escape_js_single_quoted(base_path),
                )
                .into_bytes()
        }
        _ => bytes,
    };
    Ok(ResolvedServiceWorker {
        content_type: "text/javascript; charset=utf-8",
        cache_control: "no-store, no-cache, must-revalidate",
        body,
    })
}

/// `GET /api/version` — returns `{ build_id, ui_version, ui_build_id, css_build_id, hot_reload_watching, asset_manifest_hash, schema_version, min_client_schema }`
/// with `Cache-Control: no-store`.
pub(crate) async fn handle_get_version(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    run_json_for_store(&s, q.get("store_id").map(String::as_str), |cfg, target| {
        let meta = target.store.sync_meta()?;
        let overlay = cfg.ui_asset_overlay();
        let manifest = load_asset_manifest_for_overlay(&overlay)?;
        let fp = crate::hot_reload::compute_ui_build_fingerprint(cfg);
        let build_id = build_id_for_manifest(&manifest.asset_manifest_hash);
        Ok((
            StatusCode::OK,
            ApiVersionResponse {
                build_id,
                ui_version: fp.ui_build_id.clone(),
                ui_build_id: fp.ui_build_id,
                css_build_id: fp.css_build_id,
                hot_reload_watching: cfg.hot_reload,
                asset_manifest_hash: manifest.asset_manifest_hash.clone(),
                schema_version: meta.schema_version,
                min_client_schema: MIN_CLIENT_SCHEMA_VERSION,
            },
        ))
    })
    .await
}

pub(crate) struct ShellRenderArgs<'a> {
    pub(crate) manifest: &'a AssetManifest,
    pub(crate) ui_build_id: &'a str,
    pub(crate) instance_id: &'a str,
    pub(crate) schema_version: u64,
    pub(crate) hot_reload: bool,
    pub(crate) auth_required: bool,
    pub(crate) nonce: &'a CspNonce,
    pub(crate) shell_plugin: Option<&'a MvpPluginBundle>,
    pub(crate) enabled_plugins: &'a [MvpPluginBundle],
    pub(crate) disabled_plugins: &'a [String],
    pub(crate) attachment_sources: &'a [crate::api_attachments::AttachmentSourceDescriptor],
    pub(crate) modulepreloads: &'a [String],
    pub(crate) ui_css_bundled: bool,
    pub(crate) ssr_theme: &'a ResolvedServerUiTheme,
    pub(crate) viewer_user: &'a str,
    pub(crate) viewer_from_header: bool,
    pub(crate) base_path: &'a str,
}

pub(crate) struct StaticShellRenderArgs<'a> {
    pub(crate) manifest: &'a AssetManifest,
    pub(crate) ui_build_id: &'a str,
    pub(crate) instance_id: &'a str,
    pub(crate) schema_version: u64,
    pub(crate) ui_css_bundled: bool,
    pub(crate) base_path: &'a str,
    pub(crate) logo_v: &'a str,
    pub(crate) favicon_v: &'a str,
    pub(crate) logo_override_attrs: &'a str,
}

struct MvpPluginsPrecache<'a> {
    ui_version: &'a str,
    asset_manifest_hash: &'a str,
    shell_url: String,
    ui_assets: Option<Vec<String>>,
    auth_required: bool,
}

fn collect_ui_precache_urls(
    manifest: &AssetManifest,
    ui_css_bundled: bool,
    ssr_theme: &ResolvedServerUiTheme,
    base_path: &str,
) -> Vec<String> {
    let hash = &manifest.asset_manifest_hash;
    let pfx = |p: &str| crate::settings::prefix_base_path(base_path, p);
    let mut urls = BTreeSet::new();
    if ui_css_bundled {
        urls.insert(format!("{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}"));
    }
    for key in manifest.assets.keys() {
        if key.starts_with("ui/gallery/") || strict_asset_mime(key).is_none() {
            continue;
        }
        // When `ui/bundle.css` is active, skip already-inlined base/component stylesheets while
        // keeping theme presets and lazy on-demand component stylesheets cached for offline use.
        if ui_css_bundled
            && key.ends_with(".css")
            && !LAZY_UI_CSS.contains(&key.as_str())
            && !key.starts_with("ui/theme/themes/")
        {
            continue;
        }
        urls.insert(format!("{base_path}/assets/{hash}/{key}"));
    }
    let logo_v = ssr_theme.logo.cache_key();
    let favicon_v = ssr_theme.live_favicon.cache_key();
    for icon in ["icon-192.png", "icon-512.png", "apple-touch-icon.png"] {
        urls.insert(format!("{base_path}/{icon}?v={logo_v}"));
    }
    urls.insert(format!("{base_path}/favicon.svg?v={favicon_v}"));
    urls.insert(pfx(&ssr_theme.manifest_href));
    urls.into_iter().collect()
}

fn build_importmap_json(base_path: &str, hash: &str) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "imports": {
            "@imp/theme": format!("{base_path}/assets/{hash}/ui/theme/index.js"),
            "@imp/core/": format!("{base_path}/assets/{hash}/ui/core/"),
            "@imp/components/": format!("{base_path}/assets/{hash}/ui/components/"),
        }
    }))
    .map_err(|e| format!("serialize importmap: {e}"))
}

/// Renders the non-personalized, cacheable `GET /shell.html` document and its nonce-free
/// SHA-256-hashed `Content-Security-Policy` (`specs/offline.md` §4.1, `specs/mobile-native.md` §3.3).
/// Contains zero user data, zero plugin inventory, and zero cookies.
pub(crate) fn render_static_shell_html(
    args: StaticShellRenderArgs<'_>,
) -> Result<(String, String), String> {
    let StaticShellRenderArgs {
        manifest,
        ui_build_id,
        instance_id,
        schema_version,
        ui_css_bundled,
        base_path,
        logo_v,
        favicon_v,
        logo_override_attrs,
    } = args;
    if manifest.asset_url("ui/theme.css").is_none() {
        return Err("manifest missing ui/theme.css".into());
    }
    let loader_rel = if manifest.assets.contains_key("ui/shell_boot.js") {
        "ui/shell_boot.js"
    } else {
        "ui/boot.js"
    };
    let loader_url = manifest
        .asset_url(loader_rel)
        .ok_or_else(|| format!("manifest missing {loader_rel}"))?;
    let bootstrap = &manifest.theme_bootstrap;
    if bootstrap.to_ascii_lowercase().contains("</script") {
        return Err("unsafe theme_bootstrap payload".into());
    }
    let hash = &manifest.asset_manifest_hash;
    let importmap_json = build_importmap_json(base_path, hash)?;
    let csp = build_v2_static_shell_csp(&[
        csp_sha256_source(bootstrap),
        csp_sha256_source(&importmap_json),
    ]);
    let mut head_links = String::new();
    if ui_css_bundled {
        head_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
        ));
    } else {
        for key in ordered_ui_css_keys(manifest, false) {
            head_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{key}\">\n"
            ));
        }
    }
    let esc_inst = escape_html_attr(instance_id);
    let esc_base = escape_html_attr(base_path);
    let esc_ver = escape_html_attr(ui_build_id);
    let loader_src = crate::settings::prefix_base_path(base_path, &loader_url);
    let manifest_href = crate::settings::prefix_base_path(base_path, "/manifest.webmanifest");
    let html = format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\"{logo_override_attrs}>\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content\">\n\
  <meta name=\"color-scheme\" content=\"dark\">\n\
  <meta name=\"theme-color\" content=\"#282c34\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-ui-build-id\" content=\"{esc_ver}\">\n\
  <meta name=\"imp-instance-id\" content=\"{esc_inst}\">\n\
  <meta name=\"imp-base-path\" content=\"{esc_base}\">\n\
  <meta name=\"imp-schema-version\" content=\"{schema_version}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <script>{bootstrap}</script>\n\
  <script type=\"importmap\">{importmap_json}</script>\n\
{head_links}\
  <link rel=\"manifest\" href=\"{manifest_href}\" crossorigin=\"use-credentials\">\n\
  <link rel=\"icon\" href=\"{base_path}/icon-192.png?v={logo_v}\" type=\"image/png\" sizes=\"192x192\">\n\
  <link rel=\"icon\" href=\"{base_path}/icon-512.png?v={logo_v}\" type=\"image/png\" sizes=\"512x512\">\n\
  <link rel=\"icon\" href=\"{base_path}/favicon.svg?v={favicon_v}\" type=\"image/svg+xml\" sizes=\"any\">\n\
  <link rel=\"apple-touch-icon\" href=\"{base_path}/apple-touch-icon.png?v={logo_v}\" sizes=\"180x180\">\n\
  <meta name=\"mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-status-bar-style\" content=\"black-translucent\">\n\
  <meta name=\"apple-mobile-web-app-title\" content=\"Impromptu\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-shell=\"mvp\"></div>\n\
  <script type=\"module\" src=\"{loader_src}\"></script>\n\
</body>\n\
</html>\n"
    );
    Ok((html, csp))
}

/// Renders the strict per-request 128-bit nonced canonical HTML5 shell for `/` (`specs/workbench.md`
/// §1.2, §6.1 `W5`; `ui/SPEC.md` §1.2). Remains 100% domain-free: binds the `@imp/*` importmap to
/// the hashed `/assets/<sha16>/ui/*` bundle and mounts whichever enabled plugin supplies a
/// `ui/dist/boot.js` entry (falling back cleanly to `/assets/<sha16>/ui/boot.js` when none is enabled).
pub(crate) fn render_shell_html(args: ShellRenderArgs<'_>) -> Result<String, String> {
    let ShellRenderArgs {
        manifest,
        ui_build_id,
        instance_id,
        schema_version,
        hot_reload,
        auth_required,
        nonce,
        shell_plugin,
        enabled_plugins,
        disabled_plugins,
        attachment_sources,
        modulepreloads,
        ui_css_bundled,
        ssr_theme,
        viewer_user,
        viewer_from_header,
        base_path,
    } = args;
    if manifest.asset_url("ui/theme.css").is_none() {
        return Err("manifest missing ui/theme.css".into());
    }
    let fallback_boot_js = manifest
        .asset_url("ui/boot.js")
        .ok_or_else(|| "manifest missing ui/boot.js".to_string())?;
    let bootstrap = &manifest.theme_bootstrap;
    if bootstrap.to_ascii_lowercase().contains("</script") {
        return Err("unsafe theme_bootstrap payload".into());
    }
    let hash = &manifest.asset_manifest_hash;
    let pfx = |p: &str| crate::settings::prefix_base_path(base_path, p);
    let importmap_json = build_importmap_json(base_path, hash)?;

    // Single immutable domain-free stylesheet bundle (`ui/theme.css` + optional non-inlined theme
    // overrides + `ui/boot.css` + sorted non-lazy `ui/components/*.css`) plus one immutable bundle
    // per enabled plugin (`@layer widgets`), falling back to individual `<link>` tags if any sheet
    // contains top-level `@import`/`url()`/`@namespace`.
    let mut head_links = String::new();
    if ui_css_bundled {
        head_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
        ));
    } else {
        for key in ordered_ui_css_keys(manifest, false) {
            head_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{key}\">\n"
            ));
        }
    }
    let append_plugin_css = |out: &mut String, bundle: &MvpPluginBundle| {
        if let Some(bundle_url) = bundle.style_bundle_url.as_deref() {
            let href = pfx(bundle_url);
            out.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{href}\" data-imp-plugin-css=\"{name}\" data-imp-plugin-bundle=\"1\">\n",
                name = bundle.name,
            ));
        } else {
            for css_url in &bundle.style_urls {
                let href = pfx(css_url);
                out.push_str(&format!(
                    "  <link rel=\"stylesheet\" href=\"{href}\" data-imp-plugin-css=\"{name}\">\n",
                    name = bundle.name,
                ));
            }
        }
    };
    if let Some(bundle) = shell_plugin {
        append_plugin_css(&mut head_links, bundle);
    }
    let shell_name = shell_plugin.map(|b| b.name.as_str());
    for bundle in enabled_plugins {
        if Some(bundle.name.as_str()) == shell_name {
            continue;
        }
        append_plugin_css(&mut head_links, bundle);
    }
    // Flatten multi-hop ES module waterfalls into one parallel fetch wave (excluding lazy assets).
    for href in modulepreloads {
        let prefixed = pfx(href);
        head_links.push_str(&format!("  <link rel=\"modulepreload\" href=\"{prefixed}\">\n"));
    }

    let precache = MvpPluginsPrecache {
        ui_version: ui_build_id,
        asset_manifest_hash: hash,
        shell_url: pfx("/shell.html"),
        // Keep `GET /` compact and free of lazy `canvas_annotator` references; the full
        // `ui_assets` precache inventory is served on `GET /api/mvp/plugins` (`specs/offline.md` §4.1).
        ui_assets: None,
        auth_required,
    };
    let plugins_payload = serialize_mvp_plugins_json(
        enabled_plugins,
        disabled_plugins,
        attachment_sources,
        viewer_user,
        base_path,
        &precache,
    )
    .map_err(|e| format!("serialize mvp plugins: {e}"))?;
    let plugins_script = format!(
        "  <script type=\"application/json\" id=\"imp-mvp-plugins\" nonce=\"{nonce}\">{}</script>\n",
        escape_json_for_html_script(&plugins_payload),
    );
    let entry_tag = match shell_plugin.and_then(|b| b.boot_url.as_deref()) {
        Some(boot_url) => format!("  <script type=\"module\" src=\"{}\"></script>\n", pfx(boot_url)),
        None => format!("  <script type=\"module\" src=\"{}\"></script>\n", pfx(&fallback_boot_js)),
    };
    let disabled_csv: String = disabled_plugins
        .iter()
        .filter(|name| is_valid_plugin_ident(name))
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    let disabled_meta = if disabled_csv.is_empty() {
        String::new()
    } else {
        format!("  <meta name=\"imp-disabled-plugins\" content=\"{disabled_csv}\">\n")
    };
    let clean_viewer = crate::sanitize_human_user(viewer_user).unwrap_or_else(|| "user".into());
    let viewer_source_attr = if viewer_from_header { " data-source=\"header\"" } else { "" };
    let viewer_meta = format!(
        "  <meta name=\"imp-user-name\" content=\"{clean_viewer}\"{viewer_source_attr}>\n"
    );

    let mut html_attrs = format!(" data-theme=\"{}\"", ssr_theme.theme);
    if matches!(ssr_theme.scheme_pref, "light" | "dark") {
        html_attrs.push_str(&format!(" data-scheme=\"{}\"", ssr_theme.scheme_pref));
    }
    if matches!(ssr_theme.contrast_pref, "normal" | "more") {
        html_attrs.push_str(&format!(" data-contrast=\"{}\"", ssr_theme.contrast_pref));
    }
    html_attrs.push_str(&ssr_theme.logo_overrides.html_data_attrs());
    let color_scheme_meta = ssr_theme.color_scheme_meta;
    let theme_color_hex = ssr_theme.surface1_hex;
    let manifest_href = pfx(&ssr_theme.manifest_href);
    let logo_v = ssr_theme.logo.cache_key();
    let favicon_v = ssr_theme.live_favicon.cache_key();
    let esc_inst = escape_html_attr(instance_id);
    let esc_base = escape_html_attr(base_path);
    let hot_reload_meta = if hot_reload {
        "  <meta name=\"imp-hot-reload\" content=\"1\">\n"
    } else {
        ""
    };

    Ok(format!(
        "<!doctype html>\n\
<html lang=\"en\"{html_attrs}>\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content\">\n\
  <meta name=\"color-scheme\" content=\"{color_scheme_meta}\">\n\
  <meta name=\"theme-color\" content=\"{theme_color_hex}\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-ui-build-id\" content=\"{ui_build_id}\">\n\
  <meta name=\"imp-instance-id\" content=\"{esc_inst}\">\n\
  <meta name=\"imp-base-path\" content=\"{esc_base}\">\n\
  <meta name=\"imp-schema-version\" content=\"{schema_version}\">\n\
{hot_reload_meta}\
{viewer_meta}\
{disabled_meta}\
  <title>Impromptu</title>\n\
  <script nonce=\"{nonce}\">{bootstrap}</script>\n\
  <script type=\"importmap\" nonce=\"{nonce}\">{importmap_json}</script>\n\
{head_links}\
  <link rel=\"manifest\" href=\"{manifest_href}\" crossorigin=\"use-credentials\">\n\
  <link rel=\"icon\" href=\"{base_path}/icon-192.png?v={logo_v}\" type=\"image/png\" sizes=\"192x192\">\n\
  <link rel=\"icon\" href=\"{base_path}/icon-512.png?v={logo_v}\" type=\"image/png\" sizes=\"512x512\">\n\
  <link rel=\"icon\" href=\"{base_path}/favicon.svg?v={favicon_v}\" type=\"image/svg+xml\" sizes=\"any\">\n\
  <link rel=\"apple-touch-icon\" href=\"{base_path}/apple-touch-icon.png?v={logo_v}\" sizes=\"180x180\">\n\
  <meta name=\"mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-status-bar-style\" content=\"black-translucent\">\n\
  <meta name=\"apple-mobile-web-app-title\" content=\"Impromptu\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-shell=\"mvp\"></div>\n\
{plugins_script}\
{entry_tag}\
</body>\n\
</html>\n",
    ))
}

fn collect_plugin_precache_urls(bundle: &MvpPluginBundle, base_path: &str) -> Vec<String> {
    let pfx = |p: &str| crate::settings::prefix_base_path(base_path, p);
    let base = format!("/plugin-assets/{}/{}", bundle.name, bundle.tree_sha16);
    let mut urls = BTreeSet::new();
    if let Some(u) = bundle.entry_url.as_deref() {
        urls.insert(pfx(u));
    }
    if let Some(u) = bundle.boot_url.as_deref() {
        urls.insert(pfx(u));
    }
    if let Some(u) = bundle.layout_url.as_deref() {
        urls.insert(pfx(u));
    }
    if let Some(u) = bundle.style_bundle_url.as_deref() {
        urls.insert(pfx(u));
    } else {
        for u in &bundle.style_urls {
            urls.insert(pfx(u));
        }
    }
    if let Some(tree) = bundle.tree.as_deref() {
        for k in &tree.keys {
            let is_dist_js = k.starts_with("ui/dist/") && k.ends_with(".js");
            let is_static_asset = k.starts_with("assets/") && !k.starts_with("assets/dist/");
            if (is_dist_js || is_static_asset) && strict_asset_mime(k).is_some() {
                urls.insert(pfx(&format!("{base}/{k}")));
            }
        }
    }
    urls.into_iter().collect()
}

fn serialize_mvp_plugins_json(
    enabled: &[MvpPluginBundle],
    disabled: &[String],
    attachment_sources: &[crate::api_attachments::AttachmentSourceDescriptor],
    viewer_user: &str,
    base_path: &str,
    precache: &MvpPluginsPrecache<'_>,
) -> Result<String, serde_json::Error> {
    let pfx = |p: &str| crate::settings::prefix_base_path(base_path, p);
    let enabled_json: Vec<serde_json::Value> = enabled
        .iter()
        .filter_map(|b| {
            let entry_url = b.entry_url.as_ref()?;
            let style_urls: Vec<String> = b.style_urls.iter().map(|u| pfx(u)).collect();
            let asset_urls = collect_plugin_precache_urls(b, base_path);
            Some(serde_json::json!({
                "name": b.name,
                "sha16": b.tree_sha16,
                "entryUrl": pfx(entry_url),
                "bootUrl": b.boot_url.as_deref().map(pfx),
                "layoutUrl": b.layout_url.as_deref().map(pfx),
                "styleUrls": style_urls,
                "styleBundleUrl": b.style_bundle_url.as_deref().map(pfx),
                "assetUrls": asset_urls,
                "omnibox": b.omnibox,
                "layouts": b.layouts,
            }))
        })
        .collect();
    let mut root = serde_json::json!({
        "enabled": enabled_json,
        "disabled": disabled,
        "attachmentSources": attachment_sources,
        "user_name": viewer_user,
        "viewer": crate::viewer_json(viewer_user),
        "ui_version": precache.ui_version,
        "asset_manifest_hash": precache.asset_manifest_hash,
        "shell_url": precache.shell_url,
        "auth_required": precache.auth_required,
    });
    if let (Some(obj), Some(ui_assets)) = (root.as_object_mut(), precache.ui_assets.as_ref()) {
        obj.insert("ui_assets".into(), serde_json::json!(ui_assets));
    }
    serde_json::to_string(&root)
}

fn escape_json_for_html_script(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `GET | HEAD /` (and `/index.html`) — strict per-request 128-bit nonced canonical Workbench shell.
pub(crate) async fn handle_shell(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ApiErr(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".into(),
        ));
    }
    let overlay = s.cfg.ui_asset_overlay();
    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let read_cache = Arc::clone(&s.read_cache);
    let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&s.cfg);
    let (manifest, fp, schema_version, bundles, disabled, attachment_sources, preloads, ui_bundled) = blocking(move || {
        let m = load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let effective_ui = overlay.effective_ui_dir();
        let fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&fp_scope);
        let schema_version = active.store.sync_meta().map(|sm| sm.schema_version).unwrap_or(1);
        // Fail closed if `config.toml` or Store plugin discovery errors: mount zero plugin bundles
        // (falling back to stock `ui/boot.js`) rather than advertising disabled plugins as enabled.
        let (enabled, disabled, attachment_sources) = match discover_mvp_plugin_bundles(&PluginAssetLookup {
            store: &active.store,
            store_path: &active.store_path,
            read_cache: &read_cache,
            cfg_path: cfg_path.as_deref(),
            plugin_roots: &plugin_roots,
            builtin_roots: &builtin_roots,
            embedded_packs: &embedded_packs,
            overlay: &overlay,
        }) {
            Ok(triple) => triple,
            Err(err) => {
                eprintln!("[ui] discover_mvp_plugin_bundles (/) failed closed: {err}");
                (Vec::new(), Vec::new(), Vec::new())
            }
        };
        let shell_idx = enabled
            .iter()
            .position(|b| b.is_builtin && b.boot_url.is_some())
            .or_else(|| enabled.iter().position(|b| b.boot_url.is_some()));
        let preloads = collect_mvp_modulepreloads(
            effective_ui.as_deref(),
            &m,
            shell_idx.and_then(|i| enabled.get(i)),
            &enabled,
        );
        let ui_bundled = resolve_ui_asset_for_overlay(
            &overlay,
            &m.asset_manifest_hash,
            UI_CSS_BUNDLE_LOGICAL,
            "text/css; charset=utf-8",
        )
        .ok()
        .flatten()
        .is_some();
        Ok::<_, ApiErr>((m, fp, schema_version, enabled, disabled, attachment_sources, preloads, ui_bundled))
    })
    .await?;
    let mut ssr_theme = resolve_server_ui_theme(s.cfg.config_path.as_deref(), Some(&headers), None);
    ssr_theme.apply_server_logo_config(&s.cfg);
    let (viewer_user, viewer_from_header) =
        crate::resolve_request_human_user_with_source(&s.cfg, &headers);
    let shell_plugin = bundles
        .iter()
        .find(|b| b.is_builtin && b.boot_url.is_some())
        .or_else(|| bundles.iter().find(|b| b.boot_url.is_some()));
    let nonce = CspNonce::generate().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp = build_v2_shell_csp(&nonce);
    let html = render_shell_html(ShellRenderArgs {
        manifest: &manifest,
        ui_build_id: &fp.ui_build_id,
        instance_id: &s.instance_id,
        schema_version,
        hot_reload: s.cfg.hot_reload,
        auth_required: crate::auth::is_auth_required(&s),
        nonce: &nonce,
        shell_plugin,
        enabled_plugins: &bundles,
        disabled_plugins: &disabled,
        attachment_sources: &attachment_sources,
        modulepreloads: &preloads,
        ui_css_bundled: ui_bundled,
        ssr_theme: &ssr_theme,
        viewer_user: &viewer_user,
        viewer_from_header,
        base_path: &s.cfg.base_path,
    })
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp_hdr = HeaderValue::from_str(&csp).map_err(|_| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid CSP header".into(),
        )
    })?;
    let html_len = html.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(html)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(html_len));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    h.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(
        HeaderName::from_static("accept-ch"),
        HeaderValue::from_static("Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    let pp = if bundles.iter().any(|b| b.name == "speech2text")
        && !disabled.iter().any(|d| d == "speech2text")
    {
        PERMISSIONS_POLICY_MIC_SELF
    } else {
        PERMISSIONS_POLICY
    };
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(pp),
    );
    Ok(resp)
}

/// `GET | HEAD /shell.html` — auth-exempt, non-personalized, cacheable offline app shell with
/// SHA-256-hashed CSP, zero user data, zero plugin inventory, and zero `Set-Cookie`
/// (`specs/offline.md` §4.1, `specs/mobile-native.md` §3.3).
pub(crate) async fn handle_static_shell(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ApiErr(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".into(),
        ));
    }
    let overlay = s.cfg.ui_asset_overlay();
    let active = s.active.borrow().clone();
    let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&s.cfg);
    let (manifest, fp, schema_version, ui_bundled) = blocking(move || {
        let m = load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&fp_scope);
        let schema_version = active.store.sync_meta().map(|sm| sm.schema_version).unwrap_or(1);
        let ui_bundled = resolve_ui_asset_for_overlay(
            &overlay,
            &m.asset_manifest_hash,
            UI_CSS_BUNDLE_LOGICAL,
            "text/css; charset=utf-8",
        )
        .ok()
        .flatten()
        .is_some();
        Ok::<_, ApiErr>((m, fp, schema_version, ui_bundled))
    })
    .await?;
    let logo_overrides = crate::logo::resolve_server_logo_overrides(&s.cfg);
    let logo_v = logo_overrides.resolve().cache_key();
    let favicon_v = logo_overrides
        .resolve_for_theme("terminal-one-dark", "dark", "normal")
        .cache_key();
    let logo_override_attrs = logo_overrides.html_data_attrs();
    let (html, csp) = render_static_shell_html(StaticShellRenderArgs {
        manifest: &manifest,
        ui_build_id: &fp.ui_build_id,
        instance_id: &s.instance_id,
        schema_version,
        ui_css_bundled: ui_bundled,
        base_path: &s.cfg.base_path,
        logo_v: &logo_v,
        favicon_v: &favicon_v,
        logo_override_attrs: &logo_override_attrs,
    })
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp_hdr = HeaderValue::from_str(&csp).map_err(|_| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid CSP header".into(),
        )
    })?;
    let digest = Sha256::digest(html.as_bytes());
    let etag = format!(
        "\"{}\"",
        digest[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    const STATIC_SHELL_CC: &str = "public, max-age=0, must-revalidate";
    if if_none_match_hit(&headers, &etag) {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static(STATIC_SHELL_CC));
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        return Ok(resp);
    }
    let html_len = html.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(html)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(html_len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(STATIC_SHELL_CC));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    Ok(resp)
}

fn resolve_dev_gallery_dir_from(hot_reload: bool, frontend_dir: Option<&Path>) -> Option<PathBuf> {
    if !hot_reload {
        return None;
    }
    let fe = frontend_dir?;
    let fe_canon = std::fs::canonicalize(fe).ok()?;
    let ui_root = if fe_canon.join("gallery").is_dir() {
        fe_canon
    } else if fe_canon.file_name().and_then(|n| n.to_str()) == Some("assets") {
        std::fs::canonicalize(fe_canon.parent()?).ok()?
    } else {
        return None;
    };
    let gal = std::fs::canonicalize(ui_root.join("gallery")).ok()?;
    if !gal.starts_with(&ui_root) || !gal.is_dir() {
        return None;
    }
    let harness_css = std::fs::canonicalize(gal.join("harness.css")).ok()?;
    let modules_json = std::fs::canonicalize(gal.join("dist/dev_modules.json")).ok()?;
    if !harness_css.starts_with(&gal)
        || !harness_css.is_file()
        || !modules_json.starts_with(&gal)
        || !modules_json.is_file()
    {
        return None;
    }
    Some(gal)
}

fn render_dev_gallery_html(
    manifest: &AssetManifest,
    nonce: &CspNonce,
    fixture_keys: &[String],
    ui_all_bundled: bool,
    ssr_theme: &ResolvedServerUiTheme,
) -> Result<String, String> {
    if manifest.asset_url("ui/theme.css").is_none() {
        return Err("manifest missing ui/theme.css".into());
    }
    let hash = &manifest.asset_manifest_hash;
    let importmap_json = serde_json::to_string(&serde_json::json!({
        "imports": {
            "@imp/theme": format!("/assets/{hash}/ui/theme/index.js"),
            "@imp/core/": format!("/assets/{hash}/ui/core/"),
            "@imp/components/": format!("/assets/{hash}/ui/components/"),
        }
    }))
    .map_err(|e| format!("serialize gallery importmap: {e}"))?;
    // Pre-link the single full stylesheet bundle (`theme.css` + `boot.css` + all 53
    // `ui/components/*.css`) strictly before `/__gallery/harness.css` so every component paints
    // styled on frame 1 with 2 CSS requests total and zero runtime stylesheet injection FOUC.
    let mut head_links = String::new();
    if ui_all_bundled {
        head_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"/assets/{hash}/{UI_CSS_ALL_LOGICAL}\" data-imp-gallery-bundle=\"1\">\n"
        ));
    } else {
        for key in ordered_ui_css_keys(manifest, true) {
            head_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"/assets/{hash}/{key}\">\n"
            ));
        }
    }
    head_links.push_str(&format!(
        "  <link rel=\"stylesheet\" href=\"/__gallery/harness.css\">\n\
  <link rel=\"modulepreload\" href=\"/assets/{hash}/ui/theme/index.js\">\n\
  <link rel=\"modulepreload\" href=\"/__gallery/index.js\">\n\
  <link rel=\"modulepreload\" href=\"/__gallery/harness.js\">\n"
    ));
    for fx in fixture_keys {
        if fx.starts_with("fixtures/")
            && fx.ends_with(".fixture.js")
            && fx.split('/').all(is_clean_segment)
        {
            head_links.push_str(&format!(
                "  <link rel=\"modulepreload\" href=\"/__gallery/{fx}\">\n"
            ));
        }
    }
    for key in manifest.assets.keys() {
        if key.starts_with("ui/components/") && key.ends_with(".js") {
            head_links.push_str(&format!(
                "  <link rel=\"modulepreload\" href=\"/assets/{hash}/{key}\">\n"
            ));
        }
    }
    let bootstrap = &manifest.theme_bootstrap;
    if bootstrap.to_ascii_lowercase().contains("</script") {
        return Err("unsafe theme_bootstrap payload".into());
    }
    let mut html_attrs = format!(" data-theme=\"{}\"", ssr_theme.theme);
    if matches!(ssr_theme.scheme_pref, "light" | "dark") {
        html_attrs.push_str(&format!(" data-scheme=\"{}\"", ssr_theme.scheme_pref));
    }
    let contrast_attr = if matches!(ssr_theme.contrast_pref, "normal" | "more") {
        ssr_theme.contrast_pref
    } else {
        "normal"
    };
    html_attrs.push_str(&ssr_theme.logo_overrides.html_data_attrs());
    let color_scheme_meta = ssr_theme.color_scheme_meta;
    let theme_color_hex = ssr_theme.surface1_hex;
    let favicon_v = ssr_theme.live_favicon.cache_key();
    Ok(format!(
        "<!doctype html>\n\
<html lang=\"en\"{html_attrs} data-contrast=\"{contrast_attr}\" data-motion=\"full\" data-density=\"default\" data-pointer=\"fine\" dir=\"ltr\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content\">\n\
  <meta name=\"color-scheme\" content=\"{color_scheme_meta}\">\n\
  <meta name=\"theme-color\" content=\"{theme_color_hex}\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <title>Impromptu UI — Component Gallery</title>\n\
  <script nonce=\"{nonce}\">{bootstrap}</script>\n\
  <script type=\"importmap\" nonce=\"{nonce}\">{importmap_json}</script>\n\
{head_links}\
  <link rel=\"icon\" href=\"/favicon.svg?v={favicon_v}\" type=\"image/svg+xml\" sizes=\"any\">\n\
</head>\n\
<body>\n\
  <main id=\"gallery-root\" data-gallery-root></main>\n\
  <script type=\"module\" nonce=\"{nonce}\">\n\
    import {{ setTheme }} from '@imp/theme';\n\
    import {{ mountGalleryIndex }} from '/__gallery/index.js';\n\
    const cemPromise = fetch('/custom-elements.json', {{ headers: {{ Accept: 'application/json' }} }});\n\
    const root = document.getElementById('gallery-root');\n\
    if (root) {{\n\
      const loadManifest = async () => {{\n\
        const res = await cemPromise;\n\
        if (!res.ok) throw new Error(`Failed to load /custom-elements.json: ${{res.status}}`);\n\
        return res.json();\n\
      }};\n\
      const onEnvChange = (e) => setTheme({{ theme: e.theme, scheme: e.mode, contrast: e.contrast }}, {{ persist: false }});\n\
      await mountGalleryIndex(root, {{ loadManifest, loadStylesheets: false, onEnvChange }});\n\
    }}\n\
  </script>\n\
</body>\n\
</html>\n"
    ))
}

struct CachedDevGalleryModules {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    modules: HashMap<String, CachedAsset>,
    fixture_keys: Vec<String>,
}

fn load_dev_gallery_modules(gal_dir: &Path) -> Option<Arc<CachedDevGalleryModules>> {
    static CACHE: OnceLock<Mutex<Option<Arc<CachedDevGalleryModules>>>> = OnceLock::new();
    let p = std::fs::canonicalize(gal_dir.join("dist/dev_modules.json")).ok()?;
    if !p.starts_with(gal_dir) {
        return None;
    }
    let meta = std::fs::metadata(&p).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(hit) = guard.as_ref() {
            if hit.path == p && hit.len == len && hit.modified == modified {
                return Some(Arc::clone(hit));
            }
        }
    }
    let raw = std::fs::read_to_string(&p).ok()?;
    let map: BTreeMap<String, String> = serde_json::from_str(&raw).ok()?;
    let mut fixture_keys = Vec::new();
    let mut modules = HashMap::with_capacity(map.len());
    for (k, src) in map {
        if !k.split('/').all(is_clean_segment) {
            continue;
        }
        if k.starts_with("fixtures/") && k.ends_with(".fixture.js") {
            fixture_keys.push(k.clone());
        }
        let bytes = src.into_bytes();
        let sha16 = sha256_hex(&bytes)[..16].to_string();
        modules.insert(
            k,
            CachedAsset::from_vec(sha16, "text/javascript; charset=utf-8", bytes),
        );
    }
    let built = Arc::new(CachedDevGalleryModules {
        path: p,
        len,
        modified,
        modules,
        fixture_keys,
    });
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(Arc::clone(&built));
    }
    Some(built)
}

/// Dev-only unified 53-component interactive Gallery (`/__gallery`; `ui/SPEC.md §§1.1, 1.2, 8.4`).
/// Strictly disabled (404) whenever `hot_reload` is off or no on-disk `ui/gallery/` tree exists
/// (including standalone embedded production binaries); zero gallery bytes are compiled in.
pub(crate) async fn handle_dev_gallery(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Ok(plain_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
            "no-store",
        ));
    }
    let hot_reload = s.cfg.hot_reload;
    let overlay = s.cfg.ui_asset_overlay();
    let Some((manifest, fixture_keys, ui_all_bundled)) = blocking(move || {
        let effective_ui = overlay.effective_ui_dir();
        let Some(gal_dir) = resolve_dev_gallery_dir_from(hot_reload, effective_ui.as_deref())
        else {
            return Ok(None);
        };
        let m = load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let fx = load_dev_gallery_modules(&gal_dir)
            .map(|c| c.fixture_keys.clone())
            .unwrap_or_default();
        let all_bundled = resolve_ui_asset_for_overlay(
            &overlay,
            &m.asset_manifest_hash,
            UI_CSS_ALL_LOGICAL,
            "text/css; charset=utf-8",
        )
        .ok()
        .flatten()
        .is_some();
        Ok(Some((m, fx, all_bundled)))
    })
    .await?
    else {
        return Ok(plain_response(
            StatusCode::NOT_FOUND,
            "not found",
            "no-store",
        ));
    };
    let mut ssr_theme = resolve_server_ui_theme(s.cfg.config_path.as_deref(), Some(&headers), None);
    ssr_theme.apply_server_logo_config(&s.cfg);
    let nonce = CspNonce::generate().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp = build_v2_shell_csp(&nonce);
    let html = render_dev_gallery_html(
        &manifest,
        &nonce,
        &fixture_keys,
        ui_all_bundled,
        &ssr_theme,
    )
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp_hdr = HeaderValue::from_str(&csp).map_err(|_| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid CSP header".into(),
        )
    })?;
    let html_len = html.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(html)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(html_len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(
        HeaderName::from_static("accept-ch"),
        HeaderValue::from_static("Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    Ok(resp)
}

/// Dev-only gallery module/stylesheet handler (`/__gallery/{harness.css,index.js,harness.js,fixtures/*.fixture.js}`).
pub(crate) async fn handle_dev_gallery_asset(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    axum::extract::Path(raw_rel): axum::extract::Path<String>,
) -> Result<Response, ApiErr> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Ok(plain_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
            "no-store",
        ));
    }
    if !s.cfg.hot_reload {
        return Ok(plain_response(
            StatusCode::NOT_FOUND,
            "not found",
            "no-store",
        ));
    }
    let raw_rel = raw_rel.trim_start_matches('/');
    if raw_rel.is_empty()
        || raw_rel.contains('\\')
        || raw_rel.contains('%')
        || raw_rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Ok(plain_response(
            StatusCode::NOT_FOUND,
            "not found",
            "no-store",
        ));
    }
    let hot_reload = s.cfg.hot_reload;
    let overlay = UiAssetOverlay::from_config(&s.cfg);
    let key = raw_rel.to_string();
    let found: Option<(&'static str, CachedAsset)> = blocking(move || {
        let frontend_dir = overlay.effective_ui_dir();
        let Some(gal_dir) = resolve_dev_gallery_dir_from(hot_reload, frontend_dir.as_deref())
        else {
            return Ok(None);
        };
        if key == "harness.css" {
            let p = std::fs::canonicalize(gal_dir.join("harness.css")).ok();
            let bytes = p
                .filter(|c| c.starts_with(&gal_dir))
                .and_then(|c| std::fs::read(c).ok());
            return Ok(bytes.map(|b| {
                let sha16 = sha256_hex(&b)[..16].to_string();
                (
                    "text/css; charset=utf-8",
                    CachedAsset::from_vec(sha16, "text/css; charset=utf-8", b),
                )
            }));
        }
        if !key.ends_with(".js") {
            return Ok(None);
        }
        let Some(mods) = load_dev_gallery_modules(&gal_dir) else {
            return Ok(None);
        };
        Ok(mods
            .modules
            .get(&key)
            .cloned()
            .map(|a| ("text/javascript; charset=utf-8", a)))
    })
    .await?;
    let Some((ct, asset)) = found else {
        return Ok(plain_response(
            StatusCode::NOT_FOUND,
            "not found",
            "no-store",
        ));
    };
    let cc = if s.cfg.hot_reload {
        "no-store, no-cache, must-revalidate"
    } else {
        "no-cache"
    };
    let mut resp = build_cached_asset_response(&method, &headers, ct, cc, asset);
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

/// `GET /api/mvp/plugins` — authenticated domain-free inventory of enabled plugin UI bundles and
/// disabled plugin names so the MVP shell skips disabled plugins with zero 404 requests.
pub(crate) async fn handle_mvp_plugins(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let read_cache = Arc::clone(&s.read_cache);
    let overlay = s.cfg.ui_asset_overlay();
    let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&s.cfg);
    let viewer_user = crate::resolve_request_human_user(&s.cfg, &headers);
    let (manifest, fp, ui_bundled, enabled, disabled, attachment_sources) = blocking(move || {
        let manifest = load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&fp_scope);
        let ui_bundled = resolve_ui_asset_for_overlay(
            &overlay,
            &manifest.asset_manifest_hash,
            UI_CSS_BUNDLE_LOGICAL,
            "text/css; charset=utf-8",
        )
        .ok()
        .flatten()
        .is_some();
        let (enabled, disabled, attachment_sources) = discover_mvp_plugin_bundles(&PluginAssetLookup {
            store: &active.store,
            store_path: &active.store_path,
            read_cache: &read_cache,
            cfg_path: cfg_path.as_deref(),
            plugin_roots: &plugin_roots,
            builtin_roots: &builtin_roots,
            embedded_packs: &embedded_packs,
            overlay: &overlay,
        })
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok::<_, ApiErr>((manifest, fp, ui_bundled, enabled, disabled, attachment_sources))
    })
    .await?;
    let mut ssr_theme = resolve_server_ui_theme(s.cfg.config_path.as_deref(), Some(&headers), None);
    ssr_theme.apply_server_logo_config(&s.cfg);
    let precache = MvpPluginsPrecache {
        ui_version: &fp.ui_build_id,
        asset_manifest_hash: &manifest.asset_manifest_hash,
        shell_url: crate::settings::prefix_base_path(&s.cfg.base_path, "/shell.html"),
        ui_assets: Some(collect_ui_precache_urls(&manifest, ui_bundled, &ssr_theme, &s.cfg.base_path)),
        auth_required: crate::auth::is_auth_required(&s),
    };
    let body = serialize_mvp_plugins_json(
        &enabled,
        &disabled,
        &attachment_sources,
        &viewer_user,
        &s.cfg.base_path,
        &precache,
    )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_bytes();
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}

/// `GET | HEAD | OPTIONS /assets/<sha16>/ui/*` — public domain-free immutable UI assets with
/// `Access-Control-Allow-Origin: *` for opaque-origin `<imp-frame>` module imports (`ui/SPEC.md` §1.2, §6.4).
pub(crate) async fn handle_immutable_ui_asset(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(rel_path) = crate::settings::strip_base_path(uri.path(), &s.cfg.base_path) else {
        return asset_not_found();
    };
    let Some(segs) = parse_strict_prefixed_path(rel_path, "/assets/") else {
        return asset_not_found();
    };
    // Require `/assets/<sha16>/ui/<rel...>`.
    if segs.len() < 3 || !is_sha16(&segs[0]) || segs[1] != "ui" {
        return asset_not_found();
    }
    // Never serve dev gallery or hidden/plugin namespaces from `/assets/`.
    if segs[2] == "gallery" {
        return asset_not_found();
    }
    let sha16 = segs[0].clone();
    let logical_path = segs[1..].join("/");
    let Some(mime) = strict_asset_mime(&logical_path) else {
        return asset_not_found();
    };

    let overlay = s.cfg.ui_asset_overlay();
    let resolved = match tokio::task::spawn_blocking(move || {
        resolve_ui_asset_for_overlay(&overlay, &sha16, &logical_path, mime)
    })
    .await
    {
        Ok(Ok(found)) => found,
        Ok(Err(err)) => {
            eprintln!("[impromptu-ui] asset manifest error: {err}");
            return asset_internal_error();
        }
        Err(_) => return asset_internal_error(),
    };
    let Some(asset) = resolved else {
        return asset_not_found();
    };

    if method == Method::OPTIONS {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NO_CONTENT;
        let h = resp.headers_mut();
        stamp_public_cors_headers(h);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("If-None-Match"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("86400"),
        );
        return resp;
    }

    let mut resp = build_cached_asset_response(&method, &headers, mime, IMMUTABLE_PUBLIC_CC, asset);
    let h = resp.headers_mut();
    stamp_public_cors_headers(h);
    if mime == "image/svg+xml" {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SANDBOX_ASSET_CSP),
        );
    }
    resp
}

/// `GET | HEAD /plugin-assets/<plugin>/<sha16>/*` — authenticated per-plugin immutable assets,
/// strictly isolated from `/assets/` with zero wildcard CORS (`ui/SPEC.md` §1.2).
pub(crate) async fn handle_immutable_plugin_asset(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(rel_path) = crate::settings::strip_base_path(uri.path(), &s.cfg.base_path) else {
        return asset_not_found();
    };
    let Some(segs) = parse_strict_prefixed_path(rel_path, "/plugin-assets/") else {
        return asset_not_found();
    };
    // Require `/plugin-assets/<plugin>/<sha16>/<rel...>`.
    if segs.len() < 3 || !is_valid_plugin_ident(&segs[0]) || !is_sha16(&segs[1]) {
        return asset_not_found();
    }
    let Some(mime) = strict_asset_mime(segs.last().map(String::as_str).unwrap_or("")) else {
        return asset_not_found();
    };
    let plugin = segs[0].clone();
    let sha16 = segs[1].clone();
    let rel_segs = segs[2..].to_vec();

    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let read_cache = Arc::clone(&s.read_cache);
    let overlay = s.cfg.ui_asset_overlay();
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_plugin_asset_cached(
            &PluginAssetLookup {
                store: &active.store,
                store_path: &active.store_path,
                read_cache: &read_cache,
                cfg_path: cfg_path.as_deref(),
                plugin_roots: &plugin_roots,
                builtin_roots: &builtin_roots,
                embedded_packs: &embedded_packs,
                overlay: &overlay,
            },
            &plugin,
            &sha16,
            &rel_segs,
        )
    })
    .await
    .ok()
    .flatten();
    let Some(asset) = resolved else {
        return asset_not_found();
    };

    let mut resp =
        build_cached_asset_response(&method, &headers, mime, IMMUTABLE_PRIVATE_CC, asset);
    let h = resp.headers_mut();
    h.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    // Sandbox direct navigation to any untrusted plugin asset (in particular `image/svg+xml`) so
    // embedded `<script>`/event handlers can never execute on the authenticated top-level origin.
    // (`import()`/`<script>`/`fetch()` are unaffected; note for M5: response CSP also governs any
    // future `new Worker("/plugin-assets/...")` execution context.)
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SANDBOX_ASSET_CSP),
    );
    resp
}

fn build_cached_asset_response(
    method: &Method,
    req_headers: &HeaderMap,
    mime: &'static str,
    cache_control: &'static str,
    asset: CachedAsset,
) -> Response {
    let strong_etag = format!("\"{}\"", asset.etag_sha16);
    let not_modified = if_none_match_hit(req_headers, &strong_etag);
    let compressible = is_compressible_content_type(mime);
    let use_gzip = accepts_gzip(req_headers) && asset.gzip.is_some();
    let (wire_bytes, etag) = match (use_gzip, asset.gzip) {
        (true, Some(gz)) => (gz, format!("W/{strong_etag}")),
        _ => (asset.raw, strong_etag),
    };
    let byte_len = wire_bytes.len();
    let body = if not_modified || *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(wire_bytes)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = if not_modified {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let h = resp.headers_mut();
    if !not_modified {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(byte_len));
        if use_gzip {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
    }
    if compressible {
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    resp
}

fn stamp_public_cors_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
}

fn plain_response(status: StatusCode, msg: &'static str, cache_control: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, cache_control),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        msg,
    )
        .into_response()
}

fn asset_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        "not found",
    )
        .into_response()
}

fn asset_internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        "asset manifest invalid",
    )
        .into_response()
}

fn load_asset_manifest_cached(frontend_dir: Option<&Path>) -> Result<Arc<AssetManifest>, String> {
    struct CachedDiskManifest {
        path: PathBuf,
        stamp: FileMetaStamp,
        manifest: Arc<AssetManifest>,
    }
    static EMBEDDED_ARC: OnceLock<Arc<AssetManifest>> = OnceLock::new();
    static DISK_CACHE: OnceLock<Mutex<Option<CachedDiskManifest>>> = OnceLock::new();

    let Some(dir) = frontend_dir else {
        return Ok(Arc::clone(
            EMBEDDED_ARC.get_or_init(|| Arc::new(embedded_asset_manifest().clone())),
        ));
    };
    // Fast stat-keyed hit when the on-disk `dist/asset_manifest.json` is an unchanged regular file;
    // falls through to `load_asset_manifest` on any symlink, traversal, or parse failure.
    if std::fs::symlink_metadata(dir).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
        for root in ui_roots_for_frontend_dir(dir) {
            let dist = root.join("dist");
            match std::fs::symlink_metadata(&dist) {
                Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => break,
            }
            let p = dist.join("asset_manifest.json");
            let meta = match std::fs::symlink_metadata(&p) {
                Ok(m) if !m.file_type().is_symlink() && m.is_file() => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => break,
            };
            let stamp = file_meta_stamp(&meta);
            let lock = DISK_CACHE.get_or_init(|| Mutex::new(None));
            if !is_racy_mtime(stamp) {
                if let Ok(guard) = lock.lock() {
                    if let Some(hit) = guard.as_ref() {
                        if hit.path == p && hit.stamp == stamp {
                            return Ok(Arc::clone(&hit.manifest));
                        }
                    }
                }
            }
            let parsed = Arc::new(load_asset_manifest(Some(dir))?);
            if let Ok(mut guard) = lock.lock() {
                *guard = Some(CachedDiskManifest {
                    path: p,
                    stamp,
                    manifest: Arc::clone(&parsed),
                });
            }
            return Ok(parsed);
        }
    }
    load_asset_manifest(Some(dir)).map(Arc::new)
}

/// Stats `canon_base/<segments...>` without following symlinks at any segment.
/// Returns `Ok(None)` when absent, `Err(_)` on symlinks, non-regular leaves, or oversized files.
fn stat_confined_file(
    canon_base: &Path,
    segments: &[&str],
    max_bytes: u64,
) -> Result<Option<(PathBuf, FileMetaStamp)>, String> {
    if segments.is_empty() {
        return Err("empty relative path".into());
    }
    let mut cur = canon_base.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        if !is_clean_segment(seg) {
            return Err(format!("disallowed path segment '{seg}'"));
        }
        cur.push(seg);
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("stat '{seg}': {e}")),
        };
        if meta.file_type().is_symlink() {
            return Err(format!("symlink segment '{seg}' rejected"));
        }
        if idx + 1 == segments.len() {
            if !meta.is_file() {
                return Err(format!("'{seg}' is not a regular file"));
            }
            if meta.len() > max_bytes {
                return Err(format!("'{seg}' exceeds {max_bytes}B cap"));
            }
            return Ok(Some((cur, file_meta_stamp(&meta))));
        } else if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

#[derive(Clone)]
struct CachedOverlayFileDigest {
    stamp: FileMetaStamp,
    sha256: String,
    bytes: u64,
    gzip_bytes: Option<u64>,
}

fn overlay_file_digest_cached(
    canon_ui_root: &Path,
    segs: &[&str],
    path: &Path,
    stamp: FileMetaStamp,
    expected_sha256: &str,
) -> Result<Option<CachedOverlayFileDigest>, String> {
    static FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedOverlayFileDigest>>> = OnceLock::new();
    let lock = FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if !is_racy_mtime(stamp) {
        if let Ok(guard) = lock.lock() {
            if let Some(hit) = guard.get(path) {
                if hit.stamp == stamp && (hit.sha256 == expected_sha256 || hit.gzip_bytes.is_some())
                {
                    return Ok(Some(hit.clone()));
                }
            }
        }
    }
    let Some(raw) = read_confined_file_checked(canon_ui_root, segs, MAX_UI_ASSET_BYTES)? else {
        return Ok(None);
    };
    let sha256 = sha256_hex(&raw);
    let bytes = raw.len() as u64;
    let gz_len = (sha256 != expected_sha256)
        .then(|| gzip_bytes(&raw, Compression::fast()).map_or(bytes, |g| g.len() as u64));
    let entry = CachedOverlayFileDigest {
        stamp,
        sha256,
        bytes,
        gzip_bytes: gz_len,
    };
    if let Ok(mut guard) = lock.lock() {
        if guard.len() >= MAX_OVERLAY_FILE_HASH_CACHE && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), entry.clone());
    }
    Ok(Some(entry))
}

/// Loads the effective `AssetManifest` for `overlay`. When `IMP_UI_ASSETS_ROOT` is unset, returns
/// `load_asset_manifest_cached(frontend_dir)` unchanged. When set and `<root>/ui` exists, reconciles
/// only the exact allowlisted keys of the base manifest against confined on-disk files using a fast
/// `(len, mtime_ns, ino)` cache so direct `.css` / `dist/*.js` edits immediately rotate
/// `asset_manifest_hash`, `ETag`, and `ui_version` (and symlinked entries are dropped -> 404).
pub(crate) fn load_asset_manifest_for_overlay(
    overlay: &UiAssetOverlay,
) -> Result<Arc<AssetManifest>, String> {
    struct CachedOverlayManifest {
        ui_root: PathBuf,
        base_hash: String,
        stamp_digest: [u8; 32],
        manifest: Arc<AssetManifest>,
    }
    static OVERLAY_CACHE: OnceLock<Mutex<Option<CachedOverlayManifest>>> = OnceLock::new();

    if overlay.root.is_none() {
        return load_asset_manifest_cached(overlay.frontend_dir.as_deref());
    }
    let ui_root = match overlay.overlay_ui_dir_checked() {
        OverlayDir::Absent => return load_asset_manifest_cached(None),
        OverlayDir::Rejected => {
            let mut empty = embedded_asset_manifest().clone();
            empty.assets.clear();
            let h = compute_asset_manifest_hash(&empty.assets);
            empty.asset_manifest_hash = h.clone();
            empty.ui_version = h;
            return Ok(Arc::new(empty));
        }
        OverlayDir::Present(dir) => dir,
    };
    let base = load_asset_manifest_cached(Some(&ui_root))?;

    enum DiskProbe {
        Present {
            segs: Vec<String>,
            path: PathBuf,
            stamp: FileMetaStamp,
        },
        Rejected,
    }
    let mut stamp_hasher = Sha256::new();
    let mut probes: Vec<(&str, DiskProbe)> = Vec::new();
    let mut any_racy = false;
    for key in base.assets.keys() {
        let candidates = map_logical_ui_path_to_disk(key);
        let mut found: Option<DiskProbe> = None;
        for disk_segs in candidates {
            let seg_refs: Vec<&str> = disk_segs.iter().map(String::as_str).collect();
            match stat_confined_file(&ui_root, &seg_refs, MAX_UI_ASSET_BYTES) {
                Ok(None) => continue,
                Ok(Some((path, stamp))) => {
                    found = Some(DiskProbe::Present {
                        segs: disk_segs,
                        path,
                        stamp,
                    });
                    break;
                }
                Err(_) => {
                    found = Some(DiskProbe::Rejected);
                    break;
                }
            }
        }
        if let Some(probe) = found {
            stamp_hasher.update(key.as_bytes());
            match &probe {
                DiskProbe::Present {
                    stamp: (len, mtime_ns, ino),
                    ..
                } => {
                    if is_racy_mtime((*len, *mtime_ns, *ino)) {
                        any_racy = true;
                    }
                    stamp_hasher.update(b"\0P");
                    stamp_hasher.update(len.to_le_bytes());
                    stamp_hasher.update(mtime_ns.to_le_bytes());
                    stamp_hasher.update(ino.to_le_bytes());
                }
                DiskProbe::Rejected => stamp_hasher.update(b"\0R"),
            }
            stamp_hasher.update(b"\n");
            probes.push((key.as_str(), probe));
        }
    }
    if probes.is_empty() {
        return Ok(base);
    }
    let stamp_digest: [u8; 32] = stamp_hasher.finalize().into();
    let lock = OVERLAY_CACHE.get_or_init(|| Mutex::new(None));
    if !any_racy {
        if let Ok(guard) = lock.lock() {
            if let Some(hit) = guard.as_ref() {
                if hit.ui_root == ui_root
                    && hit.base_hash == base.asset_manifest_hash
                    && hit.stamp_digest == stamp_digest
                {
                    return Ok(Arc::clone(&hit.manifest));
                }
            }
        }
    }

    let mut modified: Option<AssetManifest> = None;
    for (key, probe) in probes {
        let Some(base_entry) = base.assets.get(key) else {
            continue;
        };
        match probe {
            DiskProbe::Rejected => {
                modified
                    .get_or_insert_with(|| (*base).clone())
                    .assets
                    .remove(key);
            }
            DiskProbe::Present { segs, path, stamp } => {
                let seg_refs: Vec<&str> = segs.iter().map(String::as_str).collect();
                match overlay_file_digest_cached(
                    &ui_root,
                    &seg_refs,
                    &path,
                    stamp,
                    &base_entry.sha256,
                ) {
                    Ok(Some(dig)) if dig.sha256 != base_entry.sha256 => {
                        let m = modified.get_or_insert_with(|| (*base).clone());
                        if let Some(ent) = m.assets.get_mut(key) {
                            ent.sha16 = dig.sha256[..16].to_string();
                            ent.sha256 = dig.sha256;
                            ent.bytes = dig.bytes;
                            ent.gzip_bytes = dig.gzip_bytes.unwrap_or(dig.bytes);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        modified
                            .get_or_insert_with(|| (*base).clone())
                            .assets
                            .remove(key);
                    }
                }
            }
        }
    }

    let out = match modified {
        Some(mut m) => {
            let h = compute_asset_manifest_hash(&m.assets);
            m.asset_manifest_hash = h.clone();
            m.ui_version = h;
            Arc::new(m)
        }
        None => Arc::clone(&base),
    };
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(CachedOverlayManifest {
            ui_root,
            base_hash: base.asset_manifest_hash.clone(),
            stamp_digest,
            manifest: Arc::clone(&out),
        });
    }
    Ok(out)
}

fn resolve_ui_asset_for_overlay(
    overlay: &UiAssetOverlay,
    requested_sha16: &str,
    logical_path: &str,
    mime: &'static str,
) -> Result<Option<CachedAsset>, String> {
    static UI_CACHE: OnceLock<Mutex<(String, HashMap<String, CachedAsset>)>> = OnceLock::new();

    if overlay.root.is_some() && overlay.overlay_ui_dir_checked() == OverlayDir::Rejected {
        return Ok(None);
    }
    let manifest = load_asset_manifest_for_overlay(overlay)?;
    let effective_ui = overlay.effective_ui_dir();
    let frontend_dir = effective_ui.as_deref();
    // `<sha16>` in `/assets/<sha16>/ui/*` is the build's canonical `asset_manifest_hash`
    // (`ui/SPEC.md` §1.2), which commits to every entry's SHA-256 and keeps relative `./` imports
    // and prefix importmaps under one immutable prefix while per-file `entry.sha256` gates bytes.
    if requested_sha16 != manifest.asset_manifest_hash {
        return Ok(None);
    }
    let lock = UI_CACHE.get_or_init(|| Mutex::new((String::new(), HashMap::new())));
    if let Ok(guard) = lock.lock() {
        if guard.0 == manifest.asset_manifest_hash {
            if let Some(hit) = guard.1.get(logical_path) {
                return Ok(Some(hit.clone()));
            }
        }
    }

    let built = if (logical_path == UI_CSS_BUNDLE_LOGICAL || logical_path == UI_CSS_ALL_LOGICAL)
        && !manifest.assets.contains_key(logical_path)
    {
        let include_lazy = logical_path == UI_CSS_ALL_LOGICAL;
        build_ui_css_bundle(frontend_dir, &manifest, include_lazy)?
    } else {
        resolve_ui_manifest_entry_bytes(frontend_dir, &manifest, logical_path)?
            .map(|(sha16, bytes)| CachedAsset::from_vec(sha16, mime, bytes))
    };

    if let Some(ref asset) = built {
        if let Ok(mut guard) = lock.lock() {
            if guard.0 != manifest.asset_manifest_hash {
                guard.0 = manifest.asset_manifest_hash.clone();
                guard.1.clear();
            }
            guard.1.insert(logical_path.to_string(), asset.clone());
        }
    }
    Ok(built)
}

fn append_css_chunk(out: &mut Vec<u8>, bytes: &[u8]) {
    // Strip any leading UTF-8 BOM so concatenating chunks never corrupts mid-sheet selectors.
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(body);
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
}

fn css_chunk_is_bundle_safe(bytes: &[u8]) -> bool {
    let Ok(txt) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = txt.to_ascii_lowercase();
    if lower.contains("@import") || lower.contains("@namespace") {
        return false;
    }
    // Reject relative `url(...)` references (allow `data:` and `#fragment` only) so rebasing to
    // `.../ui/bundle.css` never changes asset URL resolution.
    let mut rest = lower.as_str();
    while let Some(idx) = rest.find("url(") {
        let after = rest[idx + 4..].trim_start();
        let unquoted = after
            .strip_prefix('"')
            .or_else(|| after.strip_prefix('\''))
            .unwrap_or(after)
            .trim_start();
        if !(unquoted.starts_with("data:") || unquoted.starts_with('#')) {
            return false;
        }
        rest = &rest[idx + 4..];
    }
    true
}

fn ordered_ui_css_keys(manifest: &AssetManifest, include_lazy: bool) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::with_capacity(manifest.assets.len());
    if !manifest.assets.contains_key("ui/theme.css") {
        return keys;
    }
    keys.push("ui/theme.css");
    for extra in [
        "ui/theme/themes/warm-paper.css",
        "ui/theme/themes/terminal.css",
        "ui/theme/themes/terminal-one-dark.css",
        "ui/boot.css",
    ] {
        if manifest.assets.contains_key(extra) {
            keys.push(extra);
        }
    }
    for key in manifest.assets.keys() {
        if key.starts_with("ui/components/")
            && key.ends_with(".css")
            && (include_lazy || !LAZY_UI_CSS.contains(&key.as_str()))
        {
            keys.push(key.as_str());
        }
    }
    keys
}

/// Builds the exact cascade-ordered domain-free UI stylesheet bundle:
/// `ui/theme.css` -> optional `warm-paper`/`terminal`/`terminal-one-dark` -> `ui/boot.css` -> sorted `ui/components/*.css`.
fn build_ui_css_bundle(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    include_lazy: bool,
) -> Result<Option<CachedAsset>, String> {
    let ordered_keys = ordered_ui_css_keys(manifest, include_lazy);
    if ordered_keys.is_empty() {
        return Ok(None);
    }
    let mut combined = Vec::with_capacity(384 * 1024);
    for key in ordered_keys {
        let Some((_, bytes)) = resolve_ui_manifest_entry_bytes(frontend_dir, manifest, key)? else {
            return Ok(None);
        };
        if !css_chunk_is_bundle_safe(&bytes) {
            return Ok(None);
        }
        append_css_chunk(&mut combined, &bytes);
    }
    let sha16 = sha256_hex(&combined)[..16].to_string();
    Ok(Some(CachedAsset::from_vec(
        sha16,
        "text/css; charset=utf-8",
        combined,
    )))
}

fn resolve_ui_manifest_entry_bytes(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    logical_path: &str,
) -> Result<Option<(String, Vec<u8>)>, String> {
    let Some(entry) = manifest.assets.get(logical_path) else {
        return Ok(None);
    };

    // 1. Check live confined `frontend_dir` when hash-matching.
    if let Some(dir) = frontend_dir {
        let candidates = map_logical_ui_path_to_disk(logical_path);
        for ui_root in ui_roots_for_frontend_dir(dir) {
            for disk_segs in &candidates {
                let seg_refs: Vec<&str> = disk_segs.iter().map(String::as_str).collect();
                if let Some(bytes) = read_confined_file(&ui_root, &seg_refs, MAX_UI_ASSET_BYTES) {
                    if sha256_hex(&bytes) == entry.sha256 {
                        return Ok(Some((entry.sha16.clone(), bytes)));
                    }
                }
            }
        }
    }

    // 2. Embedded single-binary asset table (always verified against `entry.sha256`).
    if let Some(bytes) = (embedded_ui_assets_bundle().lookup_asset)(logical_path) {
        if sha256_hex(bytes) == entry.sha256 {
            return Ok(Some((entry.sha16.clone(), bytes.to_vec())));
        }
    }
    Ok(None)
}

fn map_logical_ui_path_to_disk(logical_path: &str) -> Vec<Vec<String>> {
    let Some(rest) = logical_path.strip_prefix("ui/") else {
        return Vec::new();
    };
    let Some(segs) = validate_clean_segments(rest) else {
        return Vec::new();
    };
    match segs.as_slice() {
        [packed]
            if matches!(
                packed.as_str(),
                "boot.js" | "shell_boot.js" | "theme.css" | "boot.css"
            ) => {
            vec![vec!["dist".into(), packed.clone()]]
        }
        [pkg, tail @ ..]
            if !tail.is_empty()
                && matches!(pkg.as_str(), "theme" | "core" | "components" | "sdk") =>
        {
            let is_js = tail
                .last()
                .is_some_and(|f| f.ends_with(".js") || f.ends_with(".mjs"));
            let mut primary = Vec::with_capacity(segs.len() + 1);
            primary.push(pkg.clone());
            if is_js {
                primary.push("dist".into());
            }
            primary.extend(tail.iter().cloned());
            let mut out = vec![primary];
            if is_js && tail.len() == 2 {
                out.push(vec![
                    pkg.clone(),
                    tail[0].clone(),
                    "dist".into(),
                    tail[1].clone(),
                ]);
            }
            out
        }
        _ => Vec::new(),
    }
}

struct CachedPluginTree {
    tree_sha16: String,
    keys: Vec<String>,
    files: HashMap<String, CachedAsset>,
    style_bundle: Option<CachedAsset>,
    module_imports: HashMap<String, Vec<String>>,
}

impl CachedPluginTree {
    fn get_asset(&self, rel: &str) -> Option<CachedAsset> {
        if let Some(hit) = self.files.get(rel) {
            return Some(hit.clone());
        }
        if rel == PLUGIN_CSS_BUNDLE_REL {
            return self.style_bundle.clone();
        }
        None
    }
}

/// Compile-time embedded `/plugin-assets/<plugin>/<sha16>/*` asset pack for a built-in plugin
/// (keeping `ui` 100% domain-free: packs are supplied via [`ServerConfig`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedPluginAssetPack {
    pub plugin: &'static str,
    pub assets: &'static [(&'static str, &'static [u8])],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MvpPluginOmniboxManifest {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tag_prefixes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MvpPluginLayoutDecl {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// Domain-free descriptor for an enabled plugin contributing a v2 UI bundle under canonical `/`.
#[derive(Clone)]
pub(crate) struct MvpPluginBundle {
    pub name: String,
    pub tree_sha16: String,
    pub boot_url: Option<String>,
    pub entry_url: Option<String>,
    pub layout_url: Option<String>,
    pub style_urls: Vec<String>,
    pub style_bundle_url: Option<String>,
    pub omnibox: MvpPluginOmniboxManifest,
    pub layouts: Vec<MvpPluginLayoutDecl>,
    pub is_builtin: bool,
    tree: Option<Arc<CachedPluginTree>>,
}

struct PluginAssetLookup<'a> {
    store: &'a impromptu_store::Store,
    store_path: &'a Path,
    read_cache: &'a crate::services::UiReadCache,
    cfg_path: Option<&'a Path>,
    plugin_roots: &'a [PathBuf],
    builtin_roots: &'a [PathBuf],
    embedded_packs: &'a [EmbeddedPluginAssetPack],
    overlay: &'a UiAssetOverlay,
}

impl PluginAssetLookup<'_> {
    fn registry(&self) -> Result<Arc<crate::services::PluginRegistrySnapshot>, String> {
        self.read_cache.get_or_seed_plugin_registry(
            self.store,
            self.store_path,
            self.cfg_path,
            self.plugin_roots,
            self.builtin_roots,
            self.embedded_packs,
        )
    }
}

/// Computes the deterministic 16-hex SHA-256 content tree hash over all confined, servable files
/// under `<plugin_dir>/assets/`, enabling multi-file plugin bundles (`/plugin-assets/<plugin>/<sha16>/*`)
/// to resolve relative `./` ESM and CSS imports under a single immutable `<sha16>` prefix.
pub fn compute_plugin_assets_hash(plugin_dir: &Path) -> Option<String> {
    load_cached_plugin_tree_disk(plugin_dir).map(|tree| tree.tree_sha16.clone())
}

/// Computes a fast non-symlink metadata fingerprint over `<plugin_dir>/{assets,ui}` so repeated
/// `/plugin-assets/*` requests hit the pre-hashed/pre-gzipped cache without re-reading every file,
/// while any on-disk edit, rename, addition, deletion, or symlink swap invalidates immediately.
fn stat_plugin_tree_fingerprint(plugin_dir: &Path) -> Option<String> {
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return None;
    }
    let mut entries_meta: BTreeMap<String, (u64, u128, u64)> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for (subdir, prefix_with_subdir) in [("assets", false), ("ui", true)] {
        let root = plugin_dir.join(subdir);
        if !std::fs::symlink_metadata(&root)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            continue;
        }
        let mut stack: Vec<Vec<String>> = vec![Vec::new()];
        while let Some(prefix) = stack.pop() {
            let mut dir = root.clone();
            for s in &prefix {
                dir.push(s);
            }
            let rd = std::fs::read_dir(&dir).ok()?;
            for ent in rd.flatten() {
                let name_os = ent.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if !is_clean_segment(name) {
                    continue;
                }
                if prefix_with_subdir
                    && (name == "tests"
                        || (name.starts_with("tsconfig") && name.ends_with(".json")))
                {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(ent.path()) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    let mut child = prefix.clone();
                    child.push(name.to_string());
                    stack.push(child);
                } else if meta.is_file()
                    && meta.len() <= MAX_PLUGIN_ASSET_BYTES
                    && strict_asset_mime(name).is_some()
                {
                    let rel = if prefix_with_subdir {
                        if prefix.is_empty() {
                            format!("{subdir}/{name}")
                        } else {
                            format!("{subdir}/{}/{name}", prefix.join("/"))
                        }
                    } else if prefix.is_empty() {
                        name.to_string()
                    } else {
                        format!("{}/{name}", prefix.join("/"))
                    };
                    if entries_meta.contains_key(&rel) {
                        continue;
                    }
                    if entries_meta.len() >= MAX_PLUGIN_ASSET_FILES {
                        return None;
                    }
                    let len = meta.len();
                    total_bytes = total_bytes.checked_add(len)?;
                    if total_bytes > MAX_PLUGIN_ASSET_TOTAL_BYTES {
                        return None;
                    }
                    entries_meta.insert(rel, file_meta_stamp(&meta));
                }
            }
        }
    }
    if entries_meta.is_empty() {
        return None;
    }
    let mut h = Sha256::new();
    for (rel, (len, mtime_ns, ino)) in &entries_meta {
        h.update(format!("{rel}\0{len}\0{mtime_ns}\0{ino}\n").as_bytes());
    }
    Some(hex::encode(h.finalize()))
}

type DiskPluginTreeCache = Mutex<HashMap<PathBuf, (String, Arc<CachedPluginTree>)>>;
type EmbeddedPluginTreeCache = Mutex<HashMap<(usize, usize), Arc<CachedPluginTree>>>;

fn load_cached_plugin_tree_disk(plugin_dir: &Path) -> Option<Arc<CachedPluginTree>> {
    static DISK_PLUGINS: OnceLock<DiskPluginTreeCache> = OnceLock::new();
    let fp = stat_plugin_tree_fingerprint(plugin_dir)?;
    let lock = DISK_PLUGINS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = lock.lock() {
        if let Some((cached_fp, tree)) = guard.get(plugin_dir) {
            if *cached_fp == fp {
                return Some(Arc::clone(tree));
            }
        }
    }
    let built = Arc::new(build_plugin_asset_tree_disk(plugin_dir)?);
    if let Ok(mut guard) = lock.lock() {
        if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(plugin_dir) {
            guard.clear();
        }
        guard.insert(plugin_dir.to_path_buf(), (fp, Arc::clone(&built)));
    }
    Some(built)
}

fn load_cached_plugin_tree_embedded(
    pack: &EmbeddedPluginAssetPack,
) -> Option<Arc<CachedPluginTree>> {
    static EMBEDDED_PLUGINS: OnceLock<EmbeddedPluginTreeCache> = OnceLock::new();
    let key = (pack.assets.as_ptr() as usize, pack.assets.len());
    let lock = EMBEDDED_PLUGINS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = lock.lock() {
        if let Some(hit) = guard.get(&key) {
            return Some(Arc::clone(hit));
        }
    }
    let built = Arc::new(build_plugin_asset_tree_embedded(pack)?);
    if let Ok(mut guard) = lock.lock() {
        if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&built));
    }
    Some(built)
}

/// Single-pass bounded walk of `<plugin_dir>/assets/` (and optional `<plugin_dir>/ui/` compiled
/// bundle files under logical `ui/*`): hashes every file from the exact bytes retained in
/// `CachedPluginTree` (zero TOCTOU between file fetch and tree hash) and pre-gzips compressible
/// entries once. Plugins without `<plugin_dir>/ui/` retain the exact `<plugin_dir>/assets/`-only
/// digest. Fails closed (`None`) if the tree exceeds `MAX_PLUGIN_ASSET_FILES` or
/// `MAX_PLUGIN_ASSET_TOTAL_BYTES`.
fn build_plugin_asset_tree_disk(plugin_dir: &Path) -> Option<CachedPluginTree> {
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return None;
    }
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    walk_plugin_subdir(
        plugin_dir,
        "assets",
        false,
        &mut raw_files,
        &mut total_bytes,
    )?;
    walk_plugin_subdir(plugin_dir, "ui", true, &mut raw_files, &mut total_bytes)?;
    finalize_cached_plugin_tree(raw_files)
}

fn walk_plugin_subdir(
    plugin_dir: &Path,
    subdir: &str,
    prefix_with_subdir: bool,
    raw_files: &mut BTreeMap<String, Vec<u8>>,
    total_bytes: &mut u64,
) -> Option<()> {
    let root = plugin_dir.join(subdir);
    if !std::fs::symlink_metadata(&root).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
        return Some(());
    }
    let mut stack: Vec<Vec<String>> = vec![Vec::new()];
    while let Some(prefix) = stack.pop() {
        let mut dir = root.clone();
        for s in &prefix {
            dir.push(s);
        }
        let entries = std::fs::read_dir(&dir).ok()?;
        for ent in entries.flatten() {
            let name_os = ent.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if !is_clean_segment(name) {
                continue;
            }
            // Under `<plugin_dir>/ui/`, never publish test directories or TypeScript compiler configs.
            if prefix_with_subdir
                && (name == "tests" || (name.starts_with("tsconfig") && name.ends_with(".json")))
            {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(ent.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let mut child = prefix.clone();
                child.push(name.to_string());
                stack.push(child);
            } else if meta.is_file()
                && meta.len() <= MAX_PLUGIN_ASSET_BYTES
                && strict_asset_mime(name).is_some()
            {
                let mut segs: Vec<&str> = Vec::with_capacity(prefix.len() + 2);
                segs.push(subdir);
                for s in &prefix {
                    segs.push(s.as_str());
                }
                segs.push(name);
                let rel = if prefix_with_subdir {
                    segs.join("/")
                } else {
                    segs[1..].join("/")
                };
                if raw_files.contains_key(&rel) {
                    continue;
                }
                if let Some(bytes) = read_confined_file(plugin_dir, &segs, MAX_PLUGIN_ASSET_BYTES) {
                    if raw_files.len() >= MAX_PLUGIN_ASSET_FILES {
                        return None;
                    }
                    let len = bytes.len() as u64;
                    *total_bytes = total_bytes.checked_add(len)?;
                    if *total_bytes > MAX_PLUGIN_ASSET_TOTAL_BYTES {
                        return None;
                    }
                    raw_files.insert(rel, bytes);
                }
            }
        }
    }
    Some(())
}

fn build_plugin_asset_tree_embedded(pack: &EmbeddedPluginAssetPack) -> Option<CachedPluginTree> {
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for &(rel, bytes) in pack.assets {
        if rel.is_empty()
            || !rel.split('/').all(is_clean_segment)
            || strict_asset_mime(rel).is_none()
            || (bytes.len() as u64) > MAX_PLUGIN_ASSET_BYTES
            || raw_files.contains_key(rel)
        {
            continue;
        }
        if raw_files.len() >= MAX_PLUGIN_ASSET_FILES {
            return None;
        }
        let len = bytes.len() as u64;
        total_bytes = total_bytes.checked_add(len)?;
        if total_bytes > MAX_PLUGIN_ASSET_TOTAL_BYTES {
            return None;
        }
        raw_files.insert(rel.to_string(), bytes.to_vec());
    }
    finalize_cached_plugin_tree(raw_files)
}

fn canonical_plugin_style_keys(keys: &[String]) -> Vec<&str> {
    let has = |k: &str| keys.binary_search_by(|p| p.as_str().cmp(k)).is_ok();
    keys.iter()
        .filter(|k| {
            if !k.starts_with("ui/") || !k.ends_with(".css") {
                return false;
            }
            if let Some(rest) = k.strip_prefix("ui/") {
                if !rest.contains('/') && has(&format!("ui/dist/{rest}")) {
                    return false;
                }
            }
            true
        })
        .map(String::as_str)
        .collect()
}

fn finalize_cached_plugin_tree(raw_files: BTreeMap<String, Vec<u8>>) -> Option<CachedPluginTree> {
    if raw_files.is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut keys = Vec::with_capacity(raw_files.len());
    let mut files = HashMap::with_capacity(raw_files.len());
    let mut module_imports = HashMap::new();
    for (rel, bytes) in raw_files {
        let len = bytes.len() as u64;
        let sha = sha256_hex(&bytes);
        hasher.update(format!("{rel}\0{sha}\0{len}\n").as_bytes());
        if rel.starts_with("ui/") && (rel.ends_with(".js") || rel.ends_with(".mjs")) {
            if let Ok(src) = std::str::from_utf8(&bytes) {
                module_imports.insert(rel.clone(), extract_static_esm_specifiers(src));
            }
        }
        let mime = strict_asset_mime(&rel).unwrap_or("application/octet-stream");
        let asset = CachedAsset::from_vec(sha[..16].to_string(), mime, bytes);
        keys.push(rel.clone());
        files.insert(rel, asset);
    }
    let style_keys = canonical_plugin_style_keys(&keys);
    let style_bundle = if style_keys.len() > 1
        && !files.contains_key(PLUGIN_CSS_BUNDLE_REL)
        && style_keys.iter().all(|k| {
            files
                .get(*k)
                .is_some_and(|a| css_chunk_is_bundle_safe(&a.raw))
        }) {
        let mut combined = Vec::new();
        for k in &style_keys {
            if let Some(a) = files.get(*k) {
                append_css_chunk(&mut combined, &a.raw);
            }
        }
        let sha16 = sha256_hex(&combined)[..16].to_string();
        Some(CachedAsset::from_vec(
            sha16,
            "text/css; charset=utf-8",
            combined,
        ))
    } else {
        None
    };
    let digest = hasher.finalize();
    Some(CachedPluginTree {
        tree_sha16: hex::encode(&digest[..8]),
        keys,
        files,
        style_bundle,
        module_imports,
    })
}

/// Extracts static top-level `import ... from '...'`, `export ... from '...'`, and side-effect
/// `import '...'` specifiers from compiled ES2022 modules (never matching dynamic `import(...)`
/// so lazy modules like `canvas_annotator.js` stay strictly on-demand).
fn extract_static_esm_specifiers(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.starts_with("//") || line.starts_with("/*") || line.starts_with('*') {
            continue;
        }
        let spec = if let Some(rest) = line.strip_prefix("import ") {
            let rest = rest.trim_start();
            if rest.starts_with('\'') || rest.starts_with('"') {
                parse_quoted_specifier(rest)
            } else {
                parse_from_clause_specifier(rest)
            }
        } else if line.starts_with("import'") || line.starts_with("import\"") {
            parse_quoted_specifier(&line["import".len()..])
        } else if let Some(rest) = line.strip_prefix("export ") {
            parse_from_clause_specifier(rest)
        } else if let Some(rest) = line.strip_prefix("} from ") {
            parse_quoted_specifier(rest.trim_start())
        } else {
            None
        };
        if let Some(s) = spec {
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

fn parse_from_clause_specifier(s: &str) -> Option<String> {
    let idx = s.rfind(" from ").or_else(|| s.rfind("}from "))?;
    parse_quoted_specifier(s[idx + 6..].trim_start())
}

fn parse_quoted_specifier(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let quote = chars.next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let rest = chars.as_str();
    let end = rest.find(quote)?;
    let val = &rest[..end];
    if val.contains('\\')
        || val.contains('\r')
        || val.contains('\n')
        || val.contains('<')
        || val.contains('>')
    {
        return None;
    }
    Some(val.to_string())
}

fn resolve_relative_posix(base_path: &str, rel: &str) -> Option<String> {
    let dir = base_path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut stack: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            s if is_clean_segment(s) => stack.push(s),
            _ => return None,
        }
    }
    (!stack.is_empty()).then(|| stack.join("/"))
}

type UiModuleImportsCache = Mutex<(String, HashMap<String, Vec<String>>)>;

fn collect_ui_module_imports(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    logical_path: &str,
) -> Vec<String> {
    static UI_IMPORTS: OnceLock<UiModuleImportsCache> = OnceLock::new();
    let lock = UI_IMPORTS.get_or_init(|| Mutex::new((String::new(), HashMap::new())));
    if let Ok(guard) = lock.lock() {
        if guard.0 == manifest.asset_manifest_hash {
            if let Some(hit) = guard.1.get(logical_path) {
                return hit.clone();
            }
        }
    }
    let specs = resolve_ui_manifest_entry_bytes(frontend_dir, manifest, logical_path)
        .ok()
        .flatten()
        .and_then(|(_, b)| String::from_utf8(b).ok())
        .map(|src| extract_static_esm_specifiers(&src))
        .unwrap_or_default();
    if let Ok(mut guard) = lock.lock() {
        if guard.0 != manifest.asset_manifest_hash {
            guard.0 = manifest.asset_manifest_hash.clone();
            guard.1.clear();
        }
        guard.1.insert(logical_path.to_string(), specs.clone());
    }
    specs
}

/// Computes the deterministic breadth-first `<link rel="modulepreload">` closure across the MVP
/// shell entry and all enabled v2 plugin entries so Chrome fetches every static module in parallel
/// instead of cascading across 6+ sequential RTT waves. Lazy dynamic `import()` chunks (such as
/// `canvas_annotator.js`) are never included.
fn collect_mvp_modulepreloads(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    shell_plugin: Option<&MvpPluginBundle>,
    enabled_plugins: &[MvpPluginBundle],
) -> Vec<String> {
    #[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
    enum ModNode {
        Ui(String),
        Plugin(usize, String),
    }

    let hash = &manifest.asset_manifest_hash;
    let mut plugin_index: HashMap<&str, usize> = HashMap::new();
    for (idx, b) in enabled_plugins.iter().enumerate() {
        plugin_index.insert(b.name.as_str(), idx);
    }

    let mut seen: BTreeSet<ModNode> = BTreeSet::new();
    let mut queue: VecDeque<ModNode> = VecDeque::new();
    let mut out: Vec<String> = Vec::new();

    let mut enqueue = |q: &mut VecDeque<ModNode>, node: ModNode| {
        if let ModNode::Ui(ref lp) = node {
            if LAZY_UI_JS.contains(&lp.as_str()) || !manifest.assets.contains_key(lp) {
                return;
            }
        }
        if let ModNode::Plugin(idx, ref rel) = node {
            let Some(tree) = enabled_plugins.get(idx).and_then(|b| b.tree.as_ref()) else {
                return;
            };
            if !tree.files.contains_key(rel) {
                return;
            }
        }
        if !seen.insert(node.clone()) {
            return;
        }
        let url = match &node {
            ModNode::Ui(lp) => format!("/assets/{hash}/{lp}"),
            ModNode::Plugin(idx, rel) => {
                let b = &enabled_plugins[*idx];
                format!("/plugin-assets/{}/{}/{rel}", b.name, b.tree_sha16)
            }
        };
        out.push(url);
        q.push_back(node);
    };

    if let Some(sh) = shell_plugin {
        if let Some(&idx) = plugin_index.get(sh.name.as_str()) {
            if sh.boot_url.is_some() {
                enqueue(&mut queue, ModNode::Plugin(idx, "ui/dist/boot.js".into()));
            }
        }
    } else {
        enqueue(&mut queue, ModNode::Ui("ui/boot.js".into()));
    }
    let shell_name = shell_plugin.map(|b| b.name.as_str());
    for (idx, b) in enabled_plugins.iter().enumerate() {
        if Some(b.name.as_str()) == shell_name || b.entry_url.is_none() {
            continue;
        }
        enqueue(&mut queue, ModNode::Plugin(idx, "ui/dist/index.js".into()));
    }

    let resolve_bare = |spec: &str| -> Option<String> {
        if spec == "@imp/theme" {
            return Some("ui/theme/index.js".into());
        }
        for (pfx, target) in [
            ("@imp/core/", "ui/core/"),
            ("@imp/components/", "ui/components/"),
        ] {
            if let Some(tail) = spec.strip_prefix(pfx) {
                if !tail.is_empty() && tail.split('/').all(is_clean_segment) {
                    return Some(if tail.ends_with(".js") || tail.ends_with(".mjs") {
                        format!("{target}{tail}")
                    } else {
                        format!("{target}{tail}.js")
                    });
                }
            }
        }
        None
    };

    while let Some(node) = queue.pop_front() {
        match node {
            ModNode::Ui(lp) => {
                for spec in collect_ui_module_imports(frontend_dir, manifest, &lp) {
                    if let Some(target_lp) = resolve_bare(&spec) {
                        enqueue(&mut queue, ModNode::Ui(target_lp));
                    } else if spec.starts_with("./") || spec.starts_with("../") {
                        if let Some(mut resolved) = resolve_relative_posix(&lp, &spec) {
                            if !resolved.ends_with(".js") && !resolved.ends_with(".mjs") {
                                resolved.push_str(".js");
                            }
                            enqueue(&mut queue, ModNode::Ui(resolved));
                        }
                    }
                }
            }
            ModNode::Plugin(idx, rel) => {
                let specs = enabled_plugins[idx]
                    .tree
                    .as_ref()
                    .and_then(|t| t.module_imports.get(&rel))
                    .cloned()
                    .unwrap_or_default();
                for spec in specs {
                    if let Some(target_lp) = resolve_bare(&spec) {
                        enqueue(&mut queue, ModNode::Ui(target_lp));
                    } else if spec.starts_with("./") || spec.starts_with("../") {
                        if let Some(mut resolved) = resolve_relative_posix(&rel, &spec) {
                            if !resolved.ends_with(".js") && !resolved.ends_with(".mjs") {
                                resolved.push_str(".js");
                            }
                            enqueue(&mut queue, ModNode::Plugin(idx, resolved));
                        }
                    }
                }
            }
        }
    }
    out
}

#[derive(Default, Deserialize)]
struct TomlPluginUiOmnibox {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    node_tags: Vec<String>,
    #[serde(default)]
    exclude_tags: Vec<String>,
    #[serde(default)]
    exclude_tag_prefixes: Vec<String>,
}

#[derive(Default, Deserialize)]
struct TomlPluginLayout {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<serde_json::Value>,
    #[serde(default)]
    requires_plugin: Option<String>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Default, Deserialize)]
struct TomlPluginUi {
    #[serde(default)]
    omnibox: TomlPluginUiOmnibox,
    #[serde(default)]
    layouts: Vec<TomlPluginLayout>,
}

#[derive(Default, Deserialize)]
struct TomlPluginMeta {
    #[serde(default)]
    layouts: Vec<TomlPluginLayout>,
    #[serde(default)]
    ui: TomlPluginUi,
}

fn clean_opt_str(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_str_vec(raw: Vec<String>) -> Vec<String> {
    raw.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_mvp_plugin_toml_meta_checked(
    raw_toml: &str,
) -> Result<(MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>), String> {
    let parsed: TomlPluginMeta = impromptu_core::config::parse_toml_str(raw_toml)?;
    let omnibox = MvpPluginOmniboxManifest {
        enabled: parsed.ui.omnibox.enabled,
        node_tags: clean_str_vec(parsed.ui.omnibox.node_tags),
        exclude_tags: clean_str_vec(parsed.ui.omnibox.exclude_tags),
        exclude_tag_prefixes: clean_str_vec(parsed.ui.omnibox.exclude_tag_prefixes),
    };
    let mut layouts = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for item in parsed
        .layouts
        .into_iter()
        .chain(parsed.ui.layouts.into_iter())
    {
        let Some(id) = clean_opt_str(item.id).or_else(|| clean_opt_str(item.name)) else {
            continue;
        };
        let key = id.to_ascii_lowercase();
        if !seen_ids.insert(key) {
            continue;
        }
        layouts.push(MvpPluginLayoutDecl {
            id,
            title: clean_opt_str(item.title),
            description: clean_opt_str(item.description),
            command: clean_opt_str(item.command),
            args: item.args.filter(|v| v.is_object()),
            requires_plugin: clean_opt_str(item.requires_plugin),
            icon: clean_opt_str(item.icon),
        });
    }
    Ok((omnibox, layouts))
}

fn parse_mvp_plugin_toml_meta_logged(
    source: &str,
    raw_toml: &str,
) -> (MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>) {
    match parse_mvp_plugin_toml_meta_checked(raw_toml) {
        Ok(meta) => meta,
        Err(err) => {
            eprintln!(
                "[impromptu-ui] warning: ignoring malformed [ui.omnibox]/[[ui.layouts]] metadata in {source}: {err}"
            );
            (MvpPluginOmniboxManifest::default(), Vec::new())
        }
    }
}

#[derive(Clone)]
struct CachedPluginTomlMeta {
    stamp: u64,
    meta: (MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>),
}

fn plugin_toml_meta_cache() -> &'static Mutex<HashMap<String, CachedPluginTomlMeta>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedPluginTomlMeta>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_disk_plugin_toml_meta(
    plugin_dir: &Path,
) -> (MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>) {
    let manifest_path = plugin_dir.join("plugin.toml");
    let stamp = std::fs::symlink_metadata(&manifest_path)
        .ok()
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            mtime ^ m.len().rotate_left(17)
        })
        .unwrap_or(0);
    let cache_key = format!("disk:{}", manifest_path.display());
    if stamp != 0 {
        if let Ok(guard) = plugin_toml_meta_cache().lock() {
            if let Some(hit) = guard.get(&cache_key) {
                if hit.stamp == stamp {
                    return hit.meta.clone();
                }
            }
        }
    }
    let meta = match read_confined_file(plugin_dir, &["plugin.toml"], MAX_PLUGIN_ASSET_BYTES) {
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(raw) => {
                parse_mvp_plugin_toml_meta_logged(&manifest_path.display().to_string(), &raw)
            }
            Err(err) => {
                eprintln!(
                    "[impromptu-ui] warning: non-UTF8 plugin.toml at {}: {err}",
                    manifest_path.display()
                );
                Default::default()
            }
        },
        None => Default::default(),
    };
    if stamp != 0 {
        if let Ok(mut guard) = plugin_toml_meta_cache().lock() {
            if guard.len() >= MAX_CACHED_PLUGIN_DIRS {
                guard.clear();
            }
            guard.insert(
                cache_key,
                CachedPluginTomlMeta {
                    stamp,
                    meta: meta.clone(),
                },
            );
        }
    }
    meta
}

fn cached_embedded_plugin_toml_meta(
    pack: &EmbeddedPluginAssetPack,
) -> (MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>) {
    let cache_key = format!("embedded:{}", pack.plugin);
    if let Ok(guard) = plugin_toml_meta_cache().lock() {
        if let Some(hit) = guard.get(&cache_key) {
            return hit.meta.clone();
        }
    }
    let meta = match pack.assets.iter().find(|(k, _)| *k == "plugin.toml") {
        Some((_, bytes)) => match std::str::from_utf8(bytes) {
            Ok(raw) => parse_mvp_plugin_toml_meta_logged(
                &format!("embedded:{}/plugin.toml", pack.plugin),
                raw,
            ),
            Err(err) => {
                eprintln!(
                    "[impromptu-ui] warning: non-UTF8 embedded plugin.toml for {}: {err}",
                    pack.plugin
                );
                Default::default()
            }
        },
        None => Default::default(),
    };
    if let Ok(mut guard) = plugin_toml_meta_cache().lock() {
        guard.insert(
            cache_key,
            CachedPluginTomlMeta {
                stamp: 1,
                meta: meta.clone(),
            },
        );
    }
    meta
}

fn bundle_from_tree(
    name: &str,
    tree: Arc<CachedPluginTree>,
    is_builtin: bool,
    omnibox: MvpPluginOmniboxManifest,
    layouts: Vec<MvpPluginLayoutDecl>,
) -> Option<MvpPluginBundle> {
    let base = format!("/plugin-assets/{name}/{}", tree.tree_sha16);
    let has = |k: &str| tree.keys.binary_search_by(|p| p.as_str().cmp(k)).is_ok();
    // Strictly publish v2 `ui/dist/{boot,index}.js` bundles only; never expose legacy v1
    // `assets/dist/index.js` entrypoints (which import v1-only `@imp/motion`/`@imp/doors`).
    let boot_url = has("ui/dist/boot.js").then(|| format!("{base}/ui/dist/boot.js"));
    let entry_url = has("ui/dist/index.js").then(|| format!("{base}/ui/dist/index.js"));
    if boot_url.is_none() && entry_url.is_none() {
        return None;
    }
    let layout_url = has("ui/layouts/default.layout.json")
        .then(|| format!("{base}/ui/layouts/default.layout.json"));
    // When a plugin copies `ui/<stem>.css` into `ui/dist/<stem>.css` (e.g. `swarm`), prefer the
    // canonical `ui/dist/<stem>.css` copy so the same stylesheet is never linked twice.
    let style_urls: Vec<String> = canonical_plugin_style_keys(&tree.keys)
        .into_iter()
        .map(|k| format!("{base}/{k}"))
        .collect();
    let style_bundle_url = tree
        .style_bundle
        .is_some()
        .then(|| format!("{base}/{PLUGIN_CSS_BUNDLE_REL}"));
    Some(MvpPluginBundle {
        name: name.to_string(),
        tree_sha16: tree.tree_sha16.clone(),
        boot_url,
        entry_url,
        layout_url,
        style_urls,
        style_bundle_url,
        omnibox,
        layouts,
        is_builtin,
        tree: Some(tree),
    })
}

/// Verifies an overlay plugin directory's `plugin.toml` when present on disk (rejecting symlinks,
/// malformed manifests, or mismatched `spec.name`), or falls back to the caller-supplied metadata
/// for an already-registered plugin when `plugin.toml` is omitted from the staged overlay.
fn resolve_overlay_plugin_meta(
    overlay_dir: &Path,
    plugin: &str,
    cfg_path: Option<&Path>,
    disabled: &BTreeSet<String>,
    fallback_meta: Option<(MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>)>,
) -> Option<(MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>)> {
    let manifest_path = overlay_dir.join("plugin.toml");
    match std::fs::symlink_metadata(&manifest_path) {
        Ok(_) => {
            if !is_verified_plugin_dir(overlay_dir, plugin, cfg_path, disabled) {
                return None;
            }
            Some(cached_disk_plugin_toml_meta(overlay_dir))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => fallback_meta,
        Err(_) => None,
    }
}

fn record_plugin_dir(path: &str) -> Option<PathBuf> {
    if path.is_empty() {
        return None;
    }
    let p = PathBuf::from(path);
    if p.file_name().and_then(|n| n.to_str()) == Some("plugin.toml") {
        p.parent().map(Path::to_path_buf)
    } else {
        Some(p)
    }
}

type DiscoveredMvpPluginBundles = (
    Vec<MvpPluginBundle>,
    Vec<String>,
    Vec<crate::api_attachments::AttachmentSourceDescriptor>,
);

fn discover_mvp_plugin_bundles(
    lookup: &PluginAssetLookup<'_>,
) -> Result<DiscoveredMvpPluginBundles, String> {
    let PluginAssetLookup {
        cfg_path,
        builtin_roots,
        embedded_packs,
        overlay,
        ..
    } = *lookup;
    // Fail closed on malformed `config.toml` and include explicit `[plugins.<name>] enabled = false`
    // / `[[groups]]` disabled names even for embedded-only plugins (via `collect_disabled_names`).
    let reg = lookup.registry()?;
    let records = &reg.records;
    let disabled = &reg.disabled;

    let mut bundles: BTreeMap<String, MvpPluginBundle> = BTreeMap::new();
    let mut overlay_handled: BTreeSet<String> = BTreeSet::new();
    if overlay.root.is_some() {
        let mut known: BTreeSet<&str> = BTreeSet::new();
        for rec in records {
            if rec.record.enabled && !rec.record.removed {
                known.insert(rec.record.name.as_str());
            }
        }
        for pack in embedded_packs {
            known.insert(pack.plugin);
        }
        for name in known {
            if disabled.contains(name) || !is_valid_plugin_ident(name) {
                continue;
            }
            match overlay.overlay_plugin_dir_checked(name) {
                OverlayDir::Absent => {}
                OverlayDir::Rejected => {
                    overlay_handled.insert(name.to_string());
                }
                OverlayDir::Present(pdir) => {
                    overlay_handled.insert(name.to_string());
                    let emb_pack = embedded_packs.iter().find(|pack| pack.plugin == name);
                    let rec_dir = if emb_pack.is_some() {
                        None
                    } else {
                        records
                            .iter()
                            .filter(|r| {
                                r.record.name == name && r.record.enabled && !r.record.removed
                            })
                            .filter_map(|r| record_plugin_dir(&r.record.path))
                            .find(|d| is_verified_plugin_dir(d, name, cfg_path, disabled))
                    };
                    let fallback_meta = emb_pack
                        .map(cached_embedded_plugin_toml_meta)
                        .or_else(|| rec_dir.as_deref().map(cached_disk_plugin_toml_meta));
                    let Some((omnibox, layouts)) = resolve_overlay_plugin_meta(
                        &pdir,
                        name,
                        cfg_path,
                        disabled,
                        fallback_meta,
                    ) else {
                        continue;
                    };
                    let is_builtin = emb_pack.is_some()
                        || rec_dir
                            .as_ref()
                            .is_some_and(|d| builtin_roots.iter().any(|root| d.starts_with(root)));
                    if let Some(bundle) = load_cached_plugin_tree_disk(&pdir)
                        .and_then(|t| bundle_from_tree(name, t, is_builtin, omnibox, layouts))
                    {
                        bundles.insert(name.to_string(), bundle);
                    }
                }
            }
        }
    }
    for rec in records {
        let name = rec.record.name.as_str();
        if !rec.record.enabled
            || rec.record.removed
            || disabled.contains(name)
            || rec.record.path.is_empty()
            || bundles.contains_key(name)
            || overlay_handled.contains(name)
            || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let has_embedded_pack = embedded_packs.iter().any(|pack| pack.plugin == name);
        // When `IMP_UI_ASSETS_ROOT` is configured and this plugin is absent from the overlay,
        // isolate embedded plugins to their compiled-in pack instead of reading un-staged or
        // mid-sync `[plugins].paths` directories; non-embedded OOP plugins still load from disk.
        if overlay.root.is_some() && has_embedded_pack {
            continue;
        }
        let Some(plugin_dir) = record_plugin_dir(&rec.record.path) else {
            continue;
        };
        if !is_verified_plugin_dir(&plugin_dir, name, cfg_path, disabled) {
            continue;
        }
        let is_builtin = has_embedded_pack
            || builtin_roots
                .iter()
                .any(|root| plugin_dir.starts_with(root));
        let (omnibox, layouts) = cached_disk_plugin_toml_meta(&plugin_dir);
        if let Some(bundle) = load_cached_plugin_tree_disk(&plugin_dir)
            .and_then(|t| bundle_from_tree(name, t, is_builtin, omnibox, layouts))
        {
            bundles.insert(name.to_string(), bundle);
        }
    }
    for pack in embedded_packs {
        let name = pack.plugin;
        if bundles.contains_key(name)
            || overlay_handled.contains(name)
            || disabled.contains(name)
            || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let (omnibox, layouts) = cached_embedded_plugin_toml_meta(pack);
        if let Some(bundle) = load_cached_plugin_tree_embedded(pack)
            .and_then(|t| bundle_from_tree(name, t, true, omnibox, layouts))
        {
            bundles.insert(name.to_string(), bundle);
        }
    }
    let disabled_vec: Vec<String> = disabled.iter().cloned().collect();
    Ok((
        bundles.into_values().collect(),
        disabled_vec,
        reg.attachment_sources.clone(),
    ))
}

struct CachedVerifiedSpecName {
    dir_stamp: crate::services::PathMetaStamp,
    manifest_stamp: crate::services::PathMetaStamp,
    cfg_stamp: crate::services::ConfigFileStamp,
    spec_name: String,
}

fn is_verified_plugin_dir(
    plugin_dir: &Path,
    plugin: &str,
    cfg_path: Option<&Path>,
    disabled: &std::collections::BTreeSet<String>,
) -> bool {
    static VERIFIED_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedVerifiedSpecName>>> =
        OnceLock::new();
    if disabled.contains(plugin) {
        return false;
    }
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return false;
    }
    let manifest_path = plugin_dir.join("plugin.toml");
    if !std::fs::symlink_metadata(&manifest_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
    {
        return false;
    }
    let (Some(dir_stamp), Some(manifest_stamp)) = (
        crate::services::path_lstat_stamp(plugin_dir),
        crate::services::path_lstat_stamp(&manifest_path),
    ) else {
        return false;
    };
    let cfg_stamp = crate::services::config_content_stamp(cfg_path);
    let cache = VERIFIED_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&manifest_path) {
            if hit.dir_stamp == dir_stamp
                && hit.manifest_stamp == manifest_stamp
                && hit.cfg_stamp == cfg_stamp
            {
                return hit.spec_name == plugin && !disabled.contains(&hit.spec_name);
            }
        }
    }
    let Ok(spec) = load_spec_from_path(&manifest_path, cfg_path) else {
        return false;
    };
    let ok = spec.name == plugin && !disabled.contains(&spec.name);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(&manifest_path) {
            guard.clear();
        }
        guard.insert(
            manifest_path,
            CachedVerifiedSpecName {
                dir_stamp,
                manifest_stamp,
                cfg_stamp,
                spec_name: spec.name,
            },
        );
    }
    ok
}

fn resolve_plugin_asset_cached(
    lookup: &PluginAssetLookup<'_>,
    plugin: &str,
    requested_sha16: &str,
    rel_segs: &[String],
) -> Option<CachedAsset> {
    let PluginAssetLookup {
        cfg_path,
        embedded_packs,
        overlay,
        ..
    } = *lookup;
    let reg = lookup.registry().ok()?;
    let records = &reg.records;
    let disabled = &reg.disabled;
    if disabled.contains(plugin)
        || records
            .iter()
            .any(|r| r.record.name == plugin && (!r.record.enabled || r.record.removed))
    {
        return None;
    }
    let target_rel = rel_segs.join("/");
    let has_embedded_pack = embedded_packs.iter().any(|pack| pack.plugin == plugin);
    let is_known_enabled = has_embedded_pack
        || records
            .iter()
            .any(|r| r.record.name == plugin && r.record.enabled && !r.record.removed);
    if overlay.root.is_some() && is_known_enabled {
        match overlay.overlay_plugin_dir_checked(plugin) {
            OverlayDir::Absent => {}
            OverlayDir::Rejected => return None,
            OverlayDir::Present(pdir) => {
                let manifest_path = pdir.join("plugin.toml");
                match std::fs::symlink_metadata(&manifest_path) {
                    Ok(_) if !is_verified_plugin_dir(&pdir, plugin, cfg_path, disabled) => {
                        return None;
                    }
                    Err(e) if e.kind() != ErrorKind::NotFound => return None,
                    _ => {}
                }
                let tree = load_cached_plugin_tree_disk(&pdir)?;
                if tree.tree_sha16 == requested_sha16 {
                    return tree.get_asset(&target_rel);
                }
                return None;
            }
        }
    }
    // Serve exclusively from Store-seeded, enabled, non-removed plugins whose live on-disk
    // `plugin.toml` is a regular non-symlink file that parses cleanly with `spec.name == plugin`
    // and is not disabled by config or Store — closing malformed-manifest and directory-alias bypasses.
    // When `IMP_UI_ASSETS_ROOT` is set and the plugin is absent from the overlay, embedded plugins
    // skip un-staged `record.path` dirs and serve strictly from `embedded_packs` below.
    if !(overlay.root.is_some() && has_embedded_pack) {
        let mut candidate_dirs: Vec<PathBuf> = Vec::new();
        for rec in records {
            if rec.record.name == plugin
                && rec.record.enabled
                && !rec.record.removed
                && !rec.record.path.is_empty()
            {
                if let Some(d) = record_plugin_dir(&rec.record.path) {
                    if !candidate_dirs.contains(&d) {
                        candidate_dirs.push(d);
                    }
                }
            }
        }

        for plugin_dir in candidate_dirs {
            if !is_verified_plugin_dir(&plugin_dir, plugin, cfg_path, disabled) {
                continue;
            }
            if let Some(tree) = load_cached_plugin_tree_disk(&plugin_dir) {
                if tree.tree_sha16 == requested_sha16 {
                    if let Some(asset) = tree.get_asset(&target_rel) {
                        return Some(asset);
                    }
                }
            }
        }
    }
    for pack in embedded_packs {
        if pack.plugin != plugin {
            continue;
        }
        if let Some(tree) = load_cached_plugin_tree_embedded(pack) {
            if tree.tree_sha16 == requested_sha16 {
                if let Some(asset) = tree.get_asset(&target_rel) {
                    return Some(asset);
                }
            }
        }
    }
    None
}

/// Reads `base_dir/<segments...>` while rejecting symlinks at every traversed segment, enforcing
/// canonical containment within `base_dir`, requiring a regular file (with Unix `(dev, ino)`
/// `lstat`→`open` identity verification), and capping bytes read.
fn read_confined_file(base_dir: &Path, segments: &[&str], max_bytes: u64) -> Option<Vec<u8>> {
    read_confined_file_checked(base_dir, segments, max_bytes)
        .ok()
        .flatten()
}

pub(crate) fn read_confined_file_checked(
    base_dir: &Path,
    segments: &[&str],
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, String> {
    if segments.is_empty() {
        return Err("empty relative path".into());
    }
    let canon_base = match std::fs::canonicalize(base_dir) {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("canonicalize base: {e}")),
    };
    let mut cur = canon_base.clone();
    let mut leaf_meta = None;
    for (idx, seg) in segments.iter().enumerate() {
        if !is_clean_segment(seg) {
            return Err(format!("disallowed path segment '{seg}'"));
        }
        cur.push(seg);
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("stat '{seg}': {e}")),
        };
        if meta.file_type().is_symlink() {
            return Err(format!("symlink segment '{seg}' rejected"));
        }
        let is_last = idx + 1 == segments.len();
        if is_last {
            if !meta.is_file() {
                return Err(format!("'{seg}' is not a regular file"));
            }
            if meta.len() > max_bytes {
                return Err(format!("'{seg}' exceeds {max_bytes}B cap"));
            }
            leaf_meta = Some(meta);
        } else if !meta.is_dir() {
            return Ok(None);
        }
    }
    let lmeta = leaf_meta.ok_or_else(|| "missing leaf metadata".to_string())?;
    let canon_file = std::fs::canonicalize(&cur).map_err(|e| format!("canonicalize leaf: {e}"))?;
    if !canon_file.starts_with(&canon_base) {
        return Err("path escapes confined root".into());
    }
    let file = std::fs::File::open(&cur).map_err(|e| format!("open leaf: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("fstat leaf: {e}"))?;
    if !fmeta.is_file() || !same_file_identity(&lmeta, &fmeta) {
        return Err("file identity changed between lstat and open".into());
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("read leaf: {e}"))?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!("file exceeds {max_bytes}B cap"));
    }
    Ok(Some(buf))
}

#[cfg(unix)]
fn same_file_identity(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file_identity(_a: &std::fs::Metadata, _b: &std::fs::Metadata) -> bool {
    true
}

/// Parses and validates a raw (un-normalized) request path after `prefix`, rejecting dot-segments,
/// percent-encoded slashes/backslashes/nulls/dots, backslashes, empty segments, and hidden segments.
fn parse_strict_prefixed_path(raw_path: &str, prefix: &str) -> Option<Vec<String>> {
    let tail = raw_path.strip_prefix(prefix)?;
    if tail.is_empty() || tail.ends_with('/') {
        return None;
    }
    // Reject raw or percent-encoded separators/control bytes before splitting.
    let bytes = tail.as_bytes();
    if bytes
        .iter()
        .any(|&b| b == 0 || b == b'\\' || b <= 0x1f || b >= 0x7f)
    {
        return None;
    }
    let mut out = Vec::with_capacity(4);
    for raw_seg in tail.split('/') {
        if raw_seg.is_empty() || raw_seg == "." || raw_seg == ".." {
            return None;
        }
        let decoded = percent_decode_strict_ascii(raw_seg)?;
        if !is_clean_segment(&decoded) {
            return None;
        }
        out.push(decoded);
    }
    Some(out)
}

fn percent_decode_strict_ascii(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() {
                return None;
            }
            let hi = hex_nibble(b[i + 1])?;
            let lo = hex_nibble(b[i + 2])?;
            let ch = (hi << 4) | lo;
            // Reject encoded NUL, slash, backslash, or dot (defeats %2e%2e / %2f / %5c traversal).
            if matches!(ch, 0 | b'/' | b'\\' | b'.') || ch <= 0x1f || ch >= 0x7f {
                return None;
            }
            out.push(ch);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn validate_clean_segments(rel: &str) -> Option<Vec<String>> {
    if rel.is_empty() || rel.starts_with('/') || rel.ends_with('/') {
        return None;
    }
    let mut out = Vec::new();
    for seg in rel.split('/') {
        if !is_clean_segment(seg) {
            return None;
        }
        out.push(seg.to_string());
    }
    Some(out)
}

fn is_clean_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn is_sha16(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_sha64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn strict_asset_mime(path: &str) -> Option<&'static str> {
    let (_, ext) = path.rsplit_once('.')?;
    match ext {
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        "woff2" => Some("font/woff2"),
        "json" => Some("application/json; charset=utf-8"),
        "webmanifest" => Some("application/manifest+json; charset=utf-8"),
        "wasm" => Some("application/wasm"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_manifest_and_assets_verify_bidirectional_sha256_parity() {
        let m = embedded_asset_manifest();
        assert!(is_sha16(&m.asset_manifest_hash));
        assert_eq!(m.ui_version, m.asset_manifest_hash);
        assert_eq!(
            compute_asset_manifest_hash(&m.assets),
            m.asset_manifest_hash
        );
        assert!(m.assets.contains_key("ui/boot.js"));
        assert!(m.assets.contains_key("ui/theme.css"));
        assert!(m.theme_bootstrap.contains("imp:theme"));
        assert_eq!(m.assets.len(), embedded_ui_assets_bundle().asset_count);
        verify_embedded_assets_parity(m).expect("1:1 manifest <-> embedded parity");
    }

    #[test]
    fn strict_path_parser_rejects_traversal_and_encodings() {
        for bad in [
            "/assets/",
            "/assets/0123456789abcdef/ui/",
            "/assets/0123456789abcdef/ui/../Cargo.toml",
            "/assets/0123456789abcdef/ui/%2e%2e/Cargo.toml",
            "/assets/0123456789abcdef/ui/%2E%2E/Cargo.toml",
            "/assets/0123456789abcdef/ui/theme%2f..%2fCargo.toml",
            "/assets/0123456789abcdef/ui/theme%5cboot.js",
            "/assets/0123456789abcdef/ui/theme\\boot.js",
            "/assets/0123456789abcdef/ui/boot.js%00.css",
            "/assets/0123456789abcdef/ui//boot.js",
            "/assets/0123456789abcdef/ui/.env",
        ] {
            assert!(
                parse_strict_prefixed_path(bad, "/assets/").is_none(),
                "accepted {bad}"
            );
        }
        assert_eq!(
            parse_strict_prefixed_path(
                "/assets/0123456789abcdef/ui/theme/themes/warm-paper.css",
                "/assets/"
            ),
            Some(vec![
                "0123456789abcdef".into(),
                "ui".into(),
                "theme".into(),
                "themes".into(),
                "warm-paper.css".into(),
            ])
        );
    }

    #[test]
    fn csp_nonce_newtype_enforces_128_bit_entropy_and_rejects_injection() {
        let n1 = CspNonce::generate().expect("OS CSPRNG nonce");
        let n2 = CspNonce::generate().expect("OS CSPRNG nonce");
        assert_ne!(n1, n2);
        assert_eq!(CspNonce::parse(n1.as_str()).as_ref(), Ok(&n1));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(n1.as_str())
                .unwrap()
                .len(),
            16
        );
        for bad in [
            "",
            "short==",
            "AAAAAAAAAAAAAAAA", // only 12 bytes (96 bits) < 128 bits
            "AAAAAAAAAAAAAAAAAAAAAA==; script-src *",
            "AAAAAAAAAAAAAAAAAAAAAA==\r\nX-Evil: 1",
            "AAAAAAAAAAAAAAAAAAAAAA==' onload='alert(1)",
        ] {
            assert!(
                CspNonce::parse(bad).is_err(),
                "CspNonce::parse accepted {bad:?}"
            );
        }
        let csp = build_v2_shell_csp(&n1);
        assert!(csp.contains(&format!("script-src 'self' 'nonce-{n1}'")));
        assert!(csp.contains(&format!("style-src 'self' 'nonce-{n1}'")));
        assert!(!csp.contains("unsafe-inline"));
        assert!(!csp.contains("unsafe-eval"));
    }

    #[test]
    fn dev_gallery_html_links_boot_css_between_theme_and_harness() {
        let m = embedded_asset_manifest();
        let nonce = CspNonce::generate().expect("OS CSPRNG nonce");
        let ssr_theme = resolve_server_ui_theme(None, None, Some("theme=terminal&scheme=dark"));
        let html = render_dev_gallery_html(
            m,
            &nonce,
            &["fixtures/button.fixture.js".into()],
            true,
            &ssr_theme,
        )
        .expect("dev gallery HTML");
        assert!(html.contains("data-theme=\"terminal\" data-scheme=\"dark\""));
        assert!(html.contains("<meta name=\"color-scheme\" content=\"dark\">"));
        assert!(html.contains("<meta name=\"theme-color\" content=\"#0c1110\">"));
        let missing_cfg = std::env::temp_dir().join(format!(
            "imp-missing-ui-cfg-{}-default-ssr.toml",
            std::process::id()
        ));
        let default_ssr = resolve_server_ui_theme(Some(&missing_cfg), None, None);
        assert_eq!(default_ssr.theme, "terminal-one-dark");
        assert_eq!(default_ssr.scheme_pref, "dark");
        assert_eq!(default_ssr.surface1_hex, "#282c34");
        assert_eq!(default_ssr.manifest_href, "/manifest.webmanifest");
        let all_href = format!("/assets/{}/{UI_CSS_ALL_LOGICAL}", m.asset_manifest_hash);
        let all_pos = html
            .find(&format!("href=\"{all_href}\""))
            .expect("ui/all.css linked");
        let harness_pos = html
            .find("href=\"/__gallery/harness.css\"")
            .expect("harness.css linked");
        assert!(
            all_pos < harness_pos,
            "ui/all.css must precede /__gallery/harness.css"
        );
        // Verify exact cascade order inside `ui/all.css`: theme.css -> boot.css -> components/*.css,
        // and that `ui/bundle.css` omits lazy `canvas_annotator.css` while `ui/all.css` includes it.
        let all_asset = resolve_ui_asset_for_overlay(
            &UiAssetOverlay::default(),
            &m.asset_manifest_hash,
            UI_CSS_ALL_LOGICAL,
            "text/css; charset=utf-8",
        )
        .expect("resolve ui/all.css")
        .expect("ui/all.css present");
        let all_css = std::str::from_utf8(&all_asset.raw).expect("utf-8 css");
        let (_, theme_raw) = resolve_ui_manifest_entry_bytes(None, m, "ui/theme.css")
            .unwrap()
            .unwrap();
        let (_, boot_raw) = resolve_ui_manifest_entry_bytes(None, m, "ui/boot.css")
            .unwrap()
            .unwrap();
        let (_, btn_raw) = resolve_ui_manifest_entry_bytes(None, m, "ui/components/button.css")
            .unwrap()
            .unwrap();
        let t_pos = all_css
            .find(std::str::from_utf8(&theme_raw).unwrap().trim())
            .expect("theme in all.css");
        let b_pos = all_css
            .find(std::str::from_utf8(&boot_raw).unwrap().trim())
            .expect("boot in all.css");
        let c_pos = all_css
            .find(std::str::from_utf8(&btn_raw).unwrap().trim())
            .expect("button in all.css");
        assert!(t_pos < b_pos && b_pos < c_pos);
        assert!(all_asset
            .gzip
            .as_ref()
            .is_some_and(|gz| gz.len() * 3 < all_asset.raw.len()));

        let mvp_bundle = resolve_ui_asset_for_overlay(
            &UiAssetOverlay::default(),
            &m.asset_manifest_hash,
            UI_CSS_BUNDLE_LOGICAL,
            "text/css; charset=utf-8",
        )
        .expect("resolve ui/bundle.css")
        .expect("ui/bundle.css present");
        let mvp_css = std::str::from_utf8(&mvp_bundle.raw).expect("utf-8 css");
        let precache = collect_ui_precache_urls(m, true, &default_ssr, "");
        assert!(
            !precache.contains(&format!(
                "/assets/{}/ui/components/button.css",
                m.asset_manifest_hash
            )),
            "bundled button.css should not be duplicated in offline precache"
        );
        for lazy_css in LAZY_UI_CSS {
            let (_, raw) = resolve_ui_manifest_entry_bytes(None, m, lazy_css)
                .unwrap()
                .unwrap();
            let snippet = std::str::from_utf8(&raw).unwrap().trim();
            assert!(all_css.contains(snippet), "ui/all.css must include {lazy_css}");
            assert!(
                !mvp_css.contains(snippet),
                "ui/bundle.css must keep {lazy_css} strictly lazy"
            );
            assert!(
                precache.contains(&format!("/assets/{}/{lazy_css}", m.asset_manifest_hash)),
                "offline precache must retain lazy {lazy_css}"
            );
        }
        for lazy_js in LAZY_UI_JS {
            assert!(
                precache.contains(&format!("/assets/{}/{lazy_js}", m.asset_manifest_hash)),
                "offline precache must retain lazy {lazy_js}"
            );
        }

        // Even if a plugin entry imports a lazy UI module, modulepreload must never enqueue it.
        let mut files = HashMap::new();
        files.insert(
            "ui/dist/index.js".to_string(),
            CachedAsset::from_vec(
                "0123456789abcdef".to_string(),
                "text/javascript; charset=utf-8",
                b"import '@imp/components/diff_view.js'; import '@imp/components/canvas_annotator.js'; import '@imp/components/button.js';".to_vec(),
            ),
        );
        let mut module_imports = HashMap::new();
        module_imports.insert(
            "ui/dist/index.js".to_string(),
            vec![
                "@imp/components/diff_view.js".to_string(),
                "@imp/components/canvas_annotator.js".to_string(),
                "@imp/components/button.js".to_string(),
            ],
        );
        let sample_plugin = MvpPluginBundle {
            name: "sample".to_string(),
            tree_sha16: "0123456789abcdef".to_string(),
            boot_url: None,
            entry_url: Some("/plugin-assets/sample/0123456789abcdef/ui/dist/index.js".to_string()),
            layout_url: None,
            style_urls: Vec::new(),
            style_bundle_url: None,
            omnibox: MvpPluginOmniboxManifest::default(),
            layouts: Vec::new(),
            is_builtin: false,
            tree: Some(Arc::new(CachedPluginTree {
                tree_sha16: "0123456789abcdef".to_string(),
                keys: vec!["ui/dist/index.js".to_string()],
                files,
                style_bundle: None,
                module_imports,
            })),
        };
        let preloads = collect_mvp_modulepreloads(None, m, None, &[sample_plugin]);
        assert!(preloads.contains(&format!(
            "/assets/{}/ui/components/button.js",
            m.asset_manifest_hash
        )));
        for lazy_js in LAZY_UI_JS {
            assert!(
                !preloads.contains(&format!("/assets/{}/{lazy_js}", m.asset_manifest_hash)),
                "modulepreloads must exclude lazy {lazy_js}"
            );
        }
    }

    #[test]
    fn accepts_gzip_and_immutable_gzip_negotiation_honor_rfc9110() {
        let mut h = HeaderMap::new();
        assert!(!accepts_gzip(&h));
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br, deflate"),
        );
        assert!(!accepts_gzip(&h));
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0, *"),
        );
        assert!(!accepts_gzip(&h));
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br, gzip;q=0.8"),
        );
        assert!(accepts_gzip(&h));
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("*;q=0.5"));
        assert!(accepts_gzip(&h));
        assert!(!is_compressible_content_type(
            "text/event-stream; charset=utf-8"
        ));
        assert!(!is_compressible_content_type("image/png"));
        assert!(is_compressible_content_type("text/css; charset=utf-8"));
        assert!(is_compressible_content_type(
            "text/javascript; charset=utf-8"
        ));
        assert!(is_compressible_content_type(
            "application/json; charset=utf-8"
        ));
        assert!(is_compressible_content_type("image/svg+xml"));

        // Gzip response carries `Content-Encoding: gzip`, `Vary: Accept-Encoding`, and weak `W/"..."`
        // ETag, and revalidates to 304 Not Modified on `If-None-Match: W/"..."`.
        let asset = CachedAsset::from_vec(
            "0123456789abcdef".into(),
            "text/css; charset=utf-8",
            "imp-button { color: var(--imp-fg); }\n"
                .repeat(64)
                .into_bytes(),
        );
        let resp = build_cached_asset_response(
            &Method::GET,
            &h,
            "text/css; charset=utf-8",
            IMMUTABLE_PUBLIC_CC,
            asset.clone(),
        );
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(resp.headers().get(header::VARY).unwrap(), "Accept-Encoding");
        assert_eq!(
            resp.headers().get(header::ETAG).unwrap(),
            "W/\"0123456789abcdef\""
        );

        let mut cond = h.clone();
        cond.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("W/\"0123456789abcdef\""),
        );
        let r304 = build_cached_asset_response(
            &Method::GET,
            &cond,
            "text/css; charset=utf-8",
            IMMUTABLE_PUBLIC_CC,
            asset,
        );
        assert_eq!(r304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            r304.headers().get(header::ETAG).unwrap(),
            "W/\"0123456789abcdef\""
        );
        assert!(r304.headers().get(header::CONTENT_ENCODING).is_none());
    }

    #[test]
    fn static_esm_scanner_ignores_dynamic_imports_and_script_escape_is_safe() {
        let src = "import { a } from '@imp/core/reactive.js';\n\
                   import './side.js';\n\
                   export { b } from '../shared.js';\n\
                   // import './commented.js';\n\
                   const lazy = () => import('./canvas_annotator.js');\n";
        assert_eq!(
            extract_static_esm_specifiers(src),
            vec!["@imp/core/reactive.js", "./side.js", "../shared.js"],
        );
        let escaped = escape_json_for_html_script("{\"disabled\":[\"</script><!--\"]}");
        assert!(!escaped.contains("</script"));
        assert!(!escaped.contains("<!--"));
        let parsed: serde_json::Value = serde_json::from_str(&escaped).unwrap();
        assert_eq!(parsed["disabled"][0], "</script><!--");
    }

    #[tokio::test]
    async fn gzip_middleware_never_buffers_or_compresses_sse_and_honors_qvalues() {
        use std::convert::Infallible;
        use tokio_stream::wrappers::ReceiverStream;
        use tokio_stream::StreamExt as _;

        // RFC 9110 Accept-Encoding qvalue parsing.
        let hdr = |v: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(v).unwrap());
            m
        };
        assert!(accepts_gzip(&hdr("br, gzip, deflate")));
        assert!(accepts_gzip(&hdr("gzip;q=0.5")));
        assert!(accepts_gzip(&hdr("*;q=1")));
        assert!(!accepts_gzip(&hdr("gzip;q=0")));
        assert!(!accepts_gzip(&hdr("gzip;q=0.000, *;q=1")));
        assert!(!accepts_gzip(&hdr("identity")));
        assert!(!accepts_gzip(&hdr("br, zstd")));
        assert!(!is_compressible_content_type(
            "text/event-stream; charset=utf-8"
        ));
        assert!(!is_compressible_content_type("image/png"));
        assert!(is_compressible_content_type(
            "application/json; charset=utf-8"
        ));
        assert!(is_compressible_content_type("text/css; charset=utf-8"));
        assert!(is_compressible_content_type(
            "text/javascript; charset=utf-8"
        ));

        // Open-ended SSE stream must pass through immediately while `tx` stays open (never buffered/encoded).
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(4);
        tx.send(Ok(Bytes::from_static(
            b"event: hello\ndata: {\"seq\":1}\n\n",
        )))
        .await
        .unwrap();
        let sse_in = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .body(Body::from_stream(ReceiverStream::new(rx)))
            .unwrap();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            maybe_gzip_response(sse_in, true, false, true),
        )
        .await
        .expect("SSE response headers must not wait for EOF");
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers().get(header::CONTENT_ENCODING).is_none(),
            "text/event-stream must never be gzip-encoded"
        );
        let mut stream = resp.into_body().into_data_stream();
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
            .await
            .expect("first SSE frame must flush immediately while channel stays open")
            .unwrap()
            .unwrap();
        assert_eq!(&first[..], b"event: hello\ndata: {\"seq\":1}\n\n");
        drop(tx);

        // Unbounded chunked application/json (no exact size_hint) also passes through unbuffered.
        let (jtx, jrx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(2);
        jtx.send(Ok(Bytes::from(vec![b'a'; 1024]))).await.unwrap();
        let chunked_in = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReceiverStream::new(jrx)))
            .unwrap();
        let chunked_out = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            maybe_gzip_response(chunked_in, true, false, true),
        )
        .await
        .expect("unbounded stream must not block");
        assert!(chunked_out
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_none());
        drop(jtx);

        // Fixed-size JSON >= GZIP_MIN_BYTES compresses cleanly, weakens strong ETag, and sets Vary.
        let fixed_in = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .header(header::ETAG, "\"abc123\"")
            .body(Body::from("{\"k\":\"value\"},".repeat(120)))
            .unwrap();
        let fixed_out = maybe_gzip_response(fixed_in, true, false, true).await;
        assert_eq!(
            fixed_out.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            fixed_out.headers().get(header::ETAG).unwrap(),
            "W/\"abc123\""
        );
        assert_eq!(
            fixed_out.headers().get(header::VARY).unwrap(),
            "Accept-Encoding"
        );

        // Large fixed-size JSON >= 64 KiB exercises the `spawn_blocking` gzip path and round-trips byte-identically.
        let large_payload = "{\"row\":\"0123456789abcdef\"},".repeat(3000);
        assert!(large_payload.len() >= 64 * 1024);
        let large_in = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ETAG, "\"large64k\"")
            .body(Body::from(large_payload.clone()))
            .unwrap();
        let large_out = maybe_gzip_response(large_in, true, false, true).await;
        assert_eq!(
            large_out.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            large_out.headers().get(header::ETAG).unwrap(),
            "W/\"large64k\""
        );
        assert_eq!(
            large_out.headers().get(header::VARY).unwrap(),
            "Accept-Encoding"
        );
        let gz_bytes = axum::body::to_bytes(large_out.into_body(), large_payload.len())
            .await
            .unwrap();
        assert!(gz_bytes.len() < large_payload.len() / 5);
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(&gz_bytes[..])
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, large_payload);
    }

    #[test]
    fn parse_mvp_plugin_toml_meta_typed_dedup_and_error_reporting() {
        const VALID: &str = r#"
[[layouts]]
name = "default"
path = "ui/layouts/default.layout.json"
title = "Default layout"
description = "Reset layout"

[ui.omnibox]
enabled = true
node_tags = ["  alpha ", ""]
exclude_tags = ["telemetry_snapshot"]
exclude_tag_prefixes = ["state:"]

[[ui.layouts]]
id = "default"
title = "Duplicate should be ignored"

[[ui.layouts]]
id = "view_a"
title = "View A"
command = "demo.view.a"
args = { tab = "slots" }
requires_plugin = "alpha"
icon = "eye"
"#;
        let (omni, layouts) = parse_mvp_plugin_toml_meta_checked(VALID).expect("valid TOML");
        assert!(omni.enabled);
        assert_eq!(omni.node_tags, vec!["alpha"]);
        assert_eq!(omni.exclude_tags, vec!["telemetry_snapshot"]);
        assert_eq!(omni.exclude_tag_prefixes, vec!["state:"]);
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].id, "default");
        assert_eq!(layouts[0].title.as_deref(), Some("Default layout"));
        assert_eq!(layouts[1].id, "view_a");
        assert_eq!(layouts[1].command.as_deref(), Some("demo.view.a"));
        assert_eq!(layouts[1].args, Some(serde_json::json!({ "tab": "slots" })));
        assert_eq!(layouts[1].requires_plugin.as_deref(), Some("alpha"));
        assert_eq!(layouts[1].icon.as_deref(), Some("eye"));

        // Malformed TOML or wrong field type returns explicit error (never silent swallow).
        assert!(parse_mvp_plugin_toml_meta_checked("[ui.omnibox]\nenabled = \"yes\"\n").is_err());
        let (fallback_omni, fallback_layouts) =
            parse_mvp_plugin_toml_meta_logged("test-bad", "not valid === toml");
        assert!(!fallback_omni.enabled);
        assert!(fallback_layouts.is_empty());

        // Cached embedded lookup reuses parsed metadata across repeated calls.
        static PACK_ASSETS: &[(&str, &[u8])] = &[("plugin.toml", VALID.as_bytes())];
        let pack = EmbeddedPluginAssetPack {
            plugin: "unit_cache_test",
            assets: PACK_ASSETS,
        };
        let first = cached_embedded_plugin_toml_meta(&pack);
        let second = cached_embedded_plugin_toml_meta(&pack);
        assert_eq!(first, second);
        assert!(first.0.enabled);
    }
}
