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
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_services::blocks::BlockKindDecl;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

#[path = "mvp_blocks.rs"]
mod mvp_blocks;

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
const MAX_GZIP_ASSET_CACHE_ENTRIES: usize = 512;
const MAX_GZIP_ASSET_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_UI_ASSET_CACHE_ENTRIES: usize = 512;
const MAX_UI_ASSET_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_UI_ESM_PACK_CACHE_ENTRIES: usize = 8;
const MAX_UI_ESM_PACK_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MANIFEST_DISK_CACHE_ENTRIES: usize = 16;
const MAX_SHELL_FP_CACHE_ENTRIES: usize = 16;
const MAX_SHELL_STORE_CACHE_ENTRIES: usize = 32;
const MAX_SHELL_ETAG_CACHE_ENTRIES: usize = 64;
const MAX_STATIC_SHELL_CACHE_ENTRIES: usize = 8;
const MAX_IMMUTABLE_PLUGIN_TREE_ENTRIES: usize = 128;
const SHELL_PRIVATE_REVALIDATE_CC: &str = "private, max-age=0, must-revalidate";
const SERVER_TIMING_HEADER: HeaderName = HeaderName::from_static("server-timing");
const UI_BUILD_ID_HEADER: HeaderName = HeaderName::from_static("x-imp-ui-build-id");
const GZIP_MIN_BYTES: usize = 512;
const GZIP_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Concatenated, minified domain-free shell UI stylesheet (`ui/theme.css` + `ui/boot.css` + shell
/// `ui/components/*.css`) served under immutable `/assets/<manifest_hash>/ui/bundle.css`.
const UI_CSS_BUNDLE_LOGICAL: &str = "ui/bundle.css";
/// Concatenated, minified secondary UI component stylesheet (`EXTRA_UI_CSS`) served under
/// immutable `/assets/<manifest_hash>/ui/components-extra.css` (SSR-linked on routes that use
/// `@imp/components-extra`, and lazily attached on first `chunk-components-extra-*.js` import).
const UI_CSS_EXTRA_LOGICAL: &str = "ui/components-extra.css";
/// Concatenated full UI stylesheet (including `EXTRA_UI_CSS` and lazy `LAZY_UI_CSS` sheets) served
/// under immutable `/assets/<manifest_hash>/ui/all.css` so `/__gallery` paints every component
/// styled on frame 1.
const UI_CSS_ALL_LOGICAL: &str = "ui/all.css";
/// Strictly on-demand UI component assets (never pre-bundled or modulepreloaded on MVP shell).
const LAZY_ANNOTATOR_CSS: &str = "ui/components/canvas_annotator.css";
const LAZY_ANNOTATOR_JS: &str = "ui/components/canvas_annotator.js";
const LAZY_DIFF_VIEW_CSS: &str = "ui/components/diff_view.css";
const LAZY_DIFF_VIEW_JS: &str = "ui/components/diff_view.js";
const LAZY_WEBMCP_SERVER_JS: &str = "ui/core/host/webmcp_server.js";
const LAZY_UI_CSS: &[&str] = &[LAZY_ANNOTATOR_CSS, LAZY_DIFF_VIEW_CSS];
pub(crate) const LAZY_UI_JS: &[&str] =
    &[LAZY_ANNOTATOR_JS, LAZY_DIFF_VIEW_JS, LAZY_WEBMCP_SERVER_JS];
/// Secondary UI components and core helpers kept off the cold `/` shell path and packed into
/// `@imp/components-extra` + `ui/components-extra.css` (`skeleton` stays in shell so slow-feed
/// loading placeholders never pull the extra bundle).
const EXTRA_UI_CSS: &[&str] = &[
    "ui/components/callout.css",
    "ui/components/checkbox.css",
    "ui/components/composer.css",
    "ui/components/error_boundary.css",
    "ui/components/field.css",
    "ui/components/form.css",
    "ui/components/grid.css",
    "ui/components/kpi.css",
    "ui/components/meter.css",
    "ui/components/plot.css",
    "ui/components/progress.css",
    "ui/components/section.css",
    "ui/components/sheet.css",
    "ui/components/sparkline.css",
    "ui/components/spinner.css",
    "ui/components/statusbar.css",
    "ui/components/switch.css",
    "ui/components/table.css",
    "ui/components/tabs.css",
    "ui/components/textarea.css",
    "ui/components/toolbar.css",
];
pub(crate) const EXTRA_UI_JS: &[&str] = &[
    "ui/components/callout.js",
    "ui/components/checkbox.js",
    "ui/components/composer.js",
    "ui/components/error_boundary.js",
    "ui/components/field.js",
    "ui/components/form.js",
    "ui/components/grid.js",
    "ui/components/kpi.js",
    "ui/components/meter.js",
    "ui/components/plot.js",
    "ui/components/progress.js",
    "ui/components/section.js",
    "ui/components/sheet.js",
    "ui/components/sparkline.js",
    "ui/components/spinner.js",
    "ui/components/statusbar.js",
    "ui/components/switch.js",
    "ui/components/table.js",
    "ui/components/tabs.js",
    "ui/components/textarea.js",
    "ui/components/toolbar.js",
    "ui/core/plot_math.js",
    "ui/core/transports/memory.js",
    "ui/core/webmcp/browser.js",
];
/// Concatenated, minified per-plugin v2 stylesheet (`ui/*.css` + `ui/dist/*.css`) served under
/// authenticated immutable `/plugin-assets/<plugin>/<sha16>/ui/bundle.css` (and aliased at
/// `ui/style.bundle.css`).
const PLUGIN_CSS_BUNDLE_REL: &str = "ui/bundle.css";
const PLUGIN_CSS_BUNDLE_ALIAS_REL: &str = "ui/style.bundle.css";
/// Canonical hashed per-plugin primary JS entry alias (`ui/dist/boot.js` or `ui/dist/index.js`).
const PLUGIN_ENTRY_BUNDLE_ALIAS_REL: &str = "ui/dist/entry.bundle.js";
const SOURCEMAP_MIME: &str = "application/json; charset=utf-8";
const IMMUTABLE_PUBLIC_CC: &str = "public, max-age=31536000, immutable";
pub(crate) const IMMUTABLE_PRIVATE_CC: &str = "private, max-age=31536000, immutable";
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";
const PERMISSIONS_POLICY_MIC_SELF: &str =
    "camera=(), microphone=(self), geolocation=(), payment=(), usb=()";
pub(crate) const SANDBOX_ASSET_CSP: &str = "default-src 'none'; sandbox";
const SW_MANIFEST_PLACEHOLDER: &str = "__IMP_ASSET_MANIFEST_HASH__";
const SW_HOT_RELOAD_PLACEHOLDER: &str = "__IMP_HOT_RELOAD__";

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
    // Distinguish a real UNIX_EPOCH mtime (`0`, common on read-only/virtual/FUSE filesystems)
    // from an unavailable timestamp (`u128::MAX`, which `is_racy_mtime` always treats as racy).
    let mtime_ns = match meta.modified() {
        Ok(t) => t
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        Err(_) => u128::MAX,
    };
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;
    (meta.len(), mtime_ns, ino)
}

/// Returns true when `stamp`'s mtime is unavailable, in the future, or within the last 50ms,
/// guarding against coarse kernel filesystem timestamps keeping `(len, mtime_ns, ino)` identical
/// across rapid same-length in-place overwrites (classic racy-mtime guard).
///
/// An explicit `UNIX_EPOCH` timestamp (`mtime_ns == 0`) is treated as non-racy because virtual and
/// synthetic filesystems report epoch `0` permanently for unmodified entries; edits still change
/// `mtime_ns`, `len`, or `ino` (and `file_meta_stamp` encodes missing `modified()` as `u128::MAX`).
pub(crate) fn is_racy_mtime(stamp: FileMetaStamp) -> bool {
    if stamp.1 == 0 {
        return false;
    }
    let now_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    now_ns.saturating_sub(stamp.1) < 50_000_000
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
    pub server_version: String,
    pub server_update: Option<impromptu_services::auto_update::ServerUpdateSummary>,
    pub ui_version: String,
    pub ui_build_id: String,
    pub css_build_id: String,
    pub hot_reload_watching: bool,
    pub asset_manifest_hash: String,
    pub schema_version: u64,
    pub min_client_schema: u64,
    pub read_only: bool,
    pub plugins: Vec<impromptu_services::auto_update::PluginVersionReport>,
}

static EMBEDDED_MANIFEST: OnceLock<AssetManifest> = OnceLock::new();

/// Returns the embedded asset manifest when the binary/test has registered UI assets
/// (always `Some` in unit tests), without panicking in standalone callers.
pub(crate) fn try_embedded_asset_manifest() -> Option<&'static AssetManifest> {
    #[cfg(test)]
    {
        Some(embedded_asset_manifest())
    }
    #[cfg(not(test))]
    {
        REGISTERED_UI_ASSETS.get().map(|_| embedded_asset_manifest())
    }
}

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
        _ => format!("{}-{asset_manifest_hash}", crate::upgrade::build_version()),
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
img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; worker-src 'self'; \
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
pub(crate) fn build_v2_static_shell_csp(
    script_hashes: &[String],
    style_hashes: &[String],
) -> String {
    let hashes = script_hashes.join(" ");
    let sep = if hashes.is_empty() { "" } else { " " };
    let st_hashes = style_hashes.join(" ");
    let st_sep = if st_hashes.is_empty() { "" } else { " " };
    format!(
        "default-src 'self'; script-src 'self'{sep}{hashes}; style-src 'self'{st_sep}{st_hashes}; \
img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; worker-src 'self'; \
frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

/// Domain-free, theme-token-matched inline CSS for the pre-JS chrome skeleton inside `#imp-root`.
/// Scoped exclusively to `.imp-boot-skel` (no `@layer` declaration and no rules on `html`, `body`,
/// or `#imp-root`) so cascade layer order and post-hydration computed styles stay untouched.
const SHELL_SKELETON_CSS: &str = "\
.imp-boot-skel{--_is:var(--imp-inset-left,0px);--_s1:var(--imp-surface-1,light-dark(#f4f5f7,#282c34));--_s2:var(--imp-surface-2,light-dark(#fefefe,#2c313c));--_bd:var(--imp-border-subtle,transparent);--_bw:var(--imp-border-width,1px);position:relative;display:grid;grid-template-rows:auto minmax(0,1fr) auto;grid-template-columns:auto minmax(0,1fr);inline-size:100%;block-size:100vh;block-size:100dvh;box-sizing:border-box;overflow:clip;contain:strict;background:var(--_s1)}\
.imp-boot-skel:dir(rtl){--_is:var(--imp-inset-right,0px)}\
.imp-boot-skel>[data-part=\"rail\"]{grid-row:1/4;grid-column:1;box-sizing:border-box;inline-size:calc(12rem + var(--_is));background:var(--_s1);border-inline-end:var(--_bw) solid var(--_bd);padding-block:var(--imp-inset-top,0px) var(--imp-inset-bottom,0px)}\
.imp-boot-skel>[data-part=\"topbar\"]{grid-row:1;grid-column:2;display:flex;align-items:center;box-sizing:border-box;min-inline-size:0;min-block-size:calc(var(--imp-control-md,2rem) + var(--imp-space-2,0.5rem) + var(--_bw) + var(--imp-inset-top,0px));padding-block-start:var(--imp-inset-top,0px);padding-inline:var(--imp-space-4,1rem);background:var(--_s1);border-block-end:var(--_bw) solid var(--_bd)}\
.imp-boot-skel>[data-part=\"main\"]{grid-row:2;grid-column:2;min-inline-size:0;min-block-size:0;background:var(--_s2)}\
.imp-boot-skel>[data-part=\"bottombar\"]{display:none}\
.imp-boot-skel svg{display:block;fill:var(--_bd);opacity:.55}\
@media (width < 1024px){.imp-boot-skel>[data-part=\"rail\"]{inline-size:calc(var(--imp-touch-min,2.75rem) + 2 * var(--imp-space-1,0.25rem) + var(--_bw) + var(--_is))}}\
@media (width <= 768px){.imp-boot-skel>[data-part=\"rail\"]{display:none}.imp-boot-skel>[data-part=\"topbar\"],.imp-boot-skel>[data-part=\"main\"]{grid-column:1/-1}.imp-boot-skel>[data-part=\"bottombar\"]{display:block;grid-row:3;grid-column:1/-1;box-sizing:border-box;min-block-size:calc(var(--imp-control-md,2rem) + var(--imp-space-2,0.5rem) + var(--imp-inset-bottom,0px));background:var(--_s1);border-block-start:var(--_bw) solid var(--_bd)}}";

/// Zero-CLS static chrome skeleton rendered inside `#imp-root` and replaced atomically via
/// `root.replaceChildren(...)` on shell hydration. Includes a single sized placeholder `<svg>` so
/// the first visible UI element registers at FP/FCP before `boot.js` runs without adding text.
const SHELL_SKELETON_HTML: &str = "<div class=\"imp-boot-skel\" data-imp-boot-skeleton=\"1\" aria-hidden=\"true\"><div data-part=\"rail\"></div><div data-part=\"topbar\"><svg width=\"96\" height=\"12\" viewBox=\"0 0 96 12\" aria-hidden=\"true\"><rect width=\"96\" height=\"12\" rx=\"4\"/></svg></div><div data-part=\"main\"></div><div data-part=\"bottombar\"></div></div>";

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

fn dur_ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn server_timing_route_kind(rel_path: &str) -> Option<&'static str> {
    match rel_path {
        "" | "/" | "/index.html" | "/shell.html" => Some("shell"),
        p if p.starts_with("/plugin-assets/") => Some("asset"),
        p if p == "/api" || p.starts_with("/api/") => Some("api"),
        _ => None,
    }
}

fn set_header_if_valid(headers: &mut HeaderMap, name: HeaderName, val: &str) {
    if let Ok(hv) = HeaderValue::from_str(val) {
        headers.insert(name, hv);
    }
}

fn stamp_server_timing(
    headers: &mut HeaderMap,
    kind: &'static str,
    status: StatusCode,
    elapsed: std::time::Duration,
) {
    let ms = dur_ms(elapsed);
    let value = match headers
        .get(&SERVER_TIMING_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        Some(existing) if !existing.is_empty() => format!("{existing}, total;dur={ms:.2}"),
        _ if status == StatusCode::NOT_MODIFIED => format!("{kind};dur={ms:.2}, cache;desc=hit"),
        _ => format!("{kind};dur={ms:.2}"),
    };
    set_header_if_valid(headers, SERVER_TIMING_HEADER, &value);
}

/// Top-level response hardening middleware (`X-Content-Type-Options: nosniff`,
/// `Referrer-Policy: same-origin`), preserving any explicit stricter route header, and emitting
/// compact `Server-Timing` headers on `/`, `/shell.html`, `/plugin-assets/*`, and `/api/*`.
pub(crate) async fn security_headers_middleware(
    State(s): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let timing_kind = crate::settings::strip_base_path(req.uri().path(), &s.cfg.base_path)
        .and_then(server_timing_route_kind);
    let started = timing_kind.map(|_| std::time::Instant::now());
    let mut resp = next.run(req).await;
    let status = resp.status();
    let headers = resp.headers_mut();
    stamp_hardening_headers(headers);
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        && !headers.contains_key(header::CACHE_CONTROL)
    {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if let (Some(kind), Some(t0)) = (timing_kind, started) {
        stamp_server_timing(headers, kind, status, t0.elapsed());
    }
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

/// Bounded LRU cache of pre-gzipped immutable asset bytes keyed by full 256-bit content SHA-256.
///
/// Keying by content hash guarantees instant invalidation whenever an on-disk asset changes while
/// preserving zero-recompression hits for unchanged files across manifest rebuilds and hot reloads.
struct BoundedContentGzipCache {
    entries: HashMap<[u8; 32], Option<Bytes>>,
    order: VecDeque<[u8; 32]>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl BoundedContentGzipCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(GZIP_MIN_BYTES),
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }

    fn touch(&mut self, key: [u8; 32]) {
        if self.order.back().copied() == Some(key) {
            return;
        }
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    fn get(&mut self, key: [u8; 32]) -> Option<Option<Bytes>> {
        let val = self.entries.get(&key)?.clone();
        self.touch(key);
        #[cfg(test)]
        {
            self.hits += 1;
        }
        Some(val)
    }

    fn insert(&mut self, key: [u8; 32], value: Option<Bytes>) {
        let entry_bytes = value.as_ref().map_or(0, Bytes::len);
        if entry_bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self
                .total_bytes
                .saturating_sub(prev.as_ref().map_or(0, Bytes::len));
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(entry_bytes) > self.max_bytes)
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(removed.as_ref().map_or(0, Bytes::len));
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.insert(key, value);
        self.order.push_back(key);
    }
}

fn content_gzip_cache() -> &'static Mutex<BoundedContentGzipCache> {
    static GZIP_CACHE: OnceLock<Mutex<BoundedContentGzipCache>> = OnceLock::new();
    GZIP_CACHE.get_or_init(|| {
        Mutex::new(BoundedContentGzipCache::new(
            MAX_GZIP_ASSET_CACHE_ENTRIES,
            MAX_GZIP_ASSET_CACHE_BYTES,
        ))
    })
}

fn cached_gzip_for_digest(content_sha256: [u8; 32], raw: &[u8]) -> Option<Bytes> {
    if raw.len() < GZIP_MIN_BYTES {
        return None;
    }
    if let Ok(mut guard) = content_gzip_cache().lock() {
        if let Some(hit) = guard.get(content_sha256) {
            return hit;
        }
        #[cfg(test)]
        {
            guard.misses += 1;
        }
    }
    // Immutable assets are compressed once per content SHA-256 digest; use level 9 to
    // minimize cold-boot wire bytes (matching `verifiers/perf_ratchet.toml` gzip-9).
    let compressed = gzip_bytes(raw, Compression::best());
    if let Ok(mut guard) = content_gzip_cache().lock() {
        guard.insert(content_sha256, compressed.clone());
    }
    compressed
}

#[derive(Clone)]
pub(crate) struct CachedAsset {
    etag_sha16: String,
    raw: Bytes,
    gzip: Option<Bytes>,
    source_map: Option<Arc<str>>,
}

impl CachedAsset {
    fn from_vec(etag_sha16: String, mime: &str, raw: Vec<u8>) -> Self {
        let digest: [u8; 32] = Sha256::digest(&raw).into();
        Self::from_vec_with_digest(digest, etag_sha16, mime, raw)
    }

    fn from_vec_with_digest(
        content_sha256: [u8; 32],
        etag_sha16: String,
        mime: &str,
        raw: Vec<u8>,
    ) -> Self {
        let gzip = if is_compressible_content_type(mime) {
            cached_gzip_for_digest(content_sha256, &raw)
        } else {
            None
        };
        Self {
            etag_sha16,
            raw: Bytes::from(raw),
            gzip,
            source_map: None,
        }
    }

    fn with_source_map(mut self, url: impl Into<Arc<str>>) -> Self {
        self.source_map = Some(url.into());
        self
    }

    fn approx_bytes(&self) -> usize {
        self.raw
            .len()
            .saturating_add(self.gzip.as_ref().map_or(0, Bytes::len))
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
    hot_reload: bool,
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
                || txt.contains(SW_BASE_PATH_PLACEHOLDER)
                || txt.contains(SW_HOT_RELOAD_PLACEHOLDER) =>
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
                .replace(
                    SW_HOT_RELOAD_PLACEHOLDER,
                    if hot_reload { "1" } else { "" },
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

/// `GET /api/version` — returns server, UI, schema, and bounded plugin version/update metadata
/// with `Cache-Control: no-store`, `Vary: Cookie, Authorization`, and zero outbound probes.
pub(crate) async fn handle_get_version(
    State(s): State<AppState>,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let read_only = matches!(
        auth.as_ref().map(|e| &e.0),
        Some(crate::auth::AuthContext::Device(d))
            if !d.has_scope(crate::device_auth::DeviceScope::Owner)
    );
    let server_update = s.effective_checker.as_ref().map(|_| {
        let st = crate::upgrade::normalize_update_status(
            s.cfg.allow_remote,
            s.cfg.upgrade.allow_remote,
            s.update_status.borrow().clone(),
        );
        impromptu_services::auto_update::summarize_server_update(&st, !read_only)
    });
    let active_store_id = s.active.borrow().store_id.clone();
    let versions = s.plugin_host.versions().clone();
    let mut resp = run_json_for_store(
        &s,
        q.get("store_id").map(String::as_str),
        move |cfg, target| {
            let meta = target.store.sync_meta()?;
            let overlay = cfg.ui_asset_overlay();
            let manifest = load_asset_manifest_for_overlay(&overlay)?;
            let fp = crate::hot_reload::compute_ui_build_fingerprint(cfg);
            let build_id = build_id_for_manifest(&manifest.asset_manifest_hash);
            let registered = if target.store_id == active_store_id {
                versions.snapshot()
            } else {
                versions.host_snapshot()
            };
            let plugins =
                crate::plugin_graph::collect_plugin_version_reports(&target.store, cfg, &registered);
            Ok((
                StatusCode::OK,
                ApiVersionResponse {
                    build_id,
                    server_version: crate::upgrade::build_version().to_string(),
                    server_update,
                    ui_version: fp.ui_build_id.clone(),
                    ui_build_id: fp.ui_build_id,
                    css_build_id: fp.css_build_id,
                    hot_reload_watching: cfg.hot_reload,
                    asset_manifest_hash: manifest.asset_manifest_hash.clone(),
                    schema_version: meta.schema_version,
                    min_client_schema: MIN_CLIENT_SCHEMA_VERSION,
                    read_only,
                    plugins,
                },
            ))
        },
    )
    .await?;
    resp.headers_mut().insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Authorization"),
    );
    Ok(resp)
}

pub(crate) struct ShellRenderArgs<'a> {
    pub(crate) manifest: &'a AssetManifest,
    pub(crate) ui_build_id: &'a str,
    pub(crate) instance_id: &'a str,
    pub(crate) schema_version: u64,
    pub(crate) hot_reload: bool,
    pub(crate) nonce: &'a CspNonce,
    pub(crate) shell_plugin: Option<&'a MvpPluginBundle>,
    pub(crate) enabled_plugins: &'a [MvpPluginBundle],
    pub(crate) disabled_plugins: &'a [String],
    pub(crate) plugins_payload: &'a str,
    pub(crate) modulepreloads: &'a [String],
    pub(crate) ui_css_bundled: bool,
    pub(crate) ui_esm: Option<&'a CachedUiEsmPack>,
    pub(crate) ssr_theme: &'a ResolvedServerUiTheme,
    pub(crate) viewer_user: &'a str,
    pub(crate) viewer_from_header: bool,
    pub(crate) base_path: &'a str,
    pub(crate) requested_view: Option<&'a str>,
    pub(crate) configured_default_view: Option<&'a str>,
}

pub(crate) struct StaticShellRenderArgs<'a> {
    pub(crate) manifest: &'a AssetManifest,
    pub(crate) ui_build_id: &'a str,
    pub(crate) instance_id: &'a str,
    pub(crate) ui_css_bundled: bool,
    pub(crate) ui_esm: Option<&'a CachedUiEsmPack>,
    pub(crate) base_path: &'a str,
    pub(crate) hot_reload: bool,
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
    feedback_destination: bool,
}

fn collect_ui_precache_urls(
    manifest: &AssetManifest,
    ui_css_bundled: bool,
    ui_esm: Option<&CachedUiEsmPack>,
    ssr_theme: &ResolvedServerUiTheme,
    base_path: &str,
) -> Vec<String> {
    let hash = &manifest.asset_manifest_hash;
    let pfx = |p: &str| crate::settings::prefix_base_path(base_path, p);
    let mut urls = BTreeSet::new();
    if ui_css_bundled {
        urls.insert(format!("{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}"));
        if !ordered_ui_css_keys(manifest, UiCssBundleKind::Extra).is_empty() {
            urls.insert(format!("{base_path}/assets/{hash}/{UI_CSS_EXTRA_LOGICAL}"));
        }
    }
    if let Some(pack) = ui_esm {
        for chunk_lp in pack.chunks.keys() {
            urls.insert(format!("{base_path}/assets/{hash}/{chunk_lp}"));
        }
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
        // When coarse UI ESM chunks are active, skip absorbed/aliased modules while keeping
        // standalone workers, boot/shell_boot, lazy components, and fallback modules cached.
        if ui_esm.is_some_and(|pack| pack.replaced_modules.contains(key)) {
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

fn build_importmap_json(
    base_path: &str,
    hash: &str,
    ui_esm: Option<&CachedUiEsmPack>,
) -> Result<String, String> {
    let mut imports = BTreeMap::new();
    imports.insert(
        "@imp/theme".to_string(),
        format!("{base_path}/assets/{hash}/ui/theme/index.js"),
    );
    imports.insert(
        "@imp/core/".to_string(),
        format!("{base_path}/assets/{hash}/ui/core/"),
    );
    imports.insert(
        "@imp/components/".to_string(),
        format!("{base_path}/assets/{hash}/ui/components/"),
    );
    if let Some(pack) = ui_esm {
        for (alias, target) in &pack.entry_aliases {
            imports.insert(
                alias.clone(),
                format!("{base_path}/assets/{hash}/{target}"),
            );
        }
        for (orig, target) in &pack.module_map {
            let target_url = format!("{base_path}/assets/{hash}/{target}");
            // Map both bare `@imp/*` specifiers and canonical root-relative URLs so
            // relative imports from standalone/lazy modules share the single chunk instance.
            imports.insert(
                format!("{base_path}/assets/{hash}/{orig}"),
                target_url.clone(),
            );
            if orig == "ui/theme/index.js" {
                imports.insert("@imp/theme".to_string(), target_url);
            } else if let Some(rel) = orig.strip_prefix("ui/core/") {
                imports.insert(format!("@imp/core/{rel}"), target_url);
            } else if let Some(rel) = orig.strip_prefix("ui/components/") {
                imports.insert(format!("@imp/components/{rel}"), target_url);
            }
        }
    }
    serde_json::to_string(&serde_json::json!({ "imports": imports }))
        .map(|s| s.replace('<', "\\u003c"))
        .map_err(|e| format!("serialize importmap: {e}"))
}

/// Renders the non-personalized, cacheable `GET /shell.html` document and its nonce-free
/// SHA-256-hashed `Content-Security-Policy` (`specs/offline.md` §4.1, `specs/mobile-native.md` §3.3).
/// Contains zero user data, zero plugin inventory, zero live store schema state, and zero cookies.
pub(crate) fn render_static_shell_html(
    args: StaticShellRenderArgs<'_>,
) -> Result<(String, String), String> {
    let StaticShellRenderArgs {
        manifest,
        ui_build_id,
        instance_id,
        ui_css_bundled,
        ui_esm,
        base_path,
        hot_reload,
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
    let importmap_json = build_importmap_json(base_path, hash, ui_esm)?;
    let csp = build_v2_static_shell_csp(
        &[
            csp_sha256_source(bootstrap),
            csp_sha256_source(&importmap_json),
        ],
        &[csp_sha256_source(SHELL_SKELETON_CSS)],
    );
    let mut head_links = String::new();
    if ui_css_bundled {
        head_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
        ));
    } else {
        for key in ordered_ui_css_keys(manifest, UiCssBundleKind::NonLazy) {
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
    let hot_reload_meta = if hot_reload {
        "  <meta name=\"imp-hot-reload\" content=\"1\">\n"
    } else {
        ""
    };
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
  <meta name=\"imp-static-shell\" content=\"1\">\n\
{hot_reload_meta}\
  <title>Impromptu</title>\n\
  <script>{bootstrap}</script>\n\
  <script type=\"importmap\">{importmap_json}</script>\n\
  <style>{SHELL_SKELETON_CSS}</style>\n\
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
  <div id=\"imp-root\" data-imp-shell=\"mvp\">{SHELL_SKELETON_HTML}</div>\n\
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
        nonce,
        shell_plugin,
        enabled_plugins,
        disabled_plugins,
        plugins_payload,
        modulepreloads,
        ui_css_bundled,
        ui_esm,
        ssr_theme,
        viewer_user,
        viewer_from_header,
        base_path,
        requested_view,
        configured_default_view,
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
    let importmap_json = build_importmap_json(base_path, hash, ui_esm)?;

    // Link only the shell plugin, the active route's 1P plugin (zero-FOUC deep-links like
    // `/?view=tasks`), and pure CSS-only 1P plugins without a JS `entry_url`; inactive Ring 1
    // plugins attach their stylesheets lazily via `ensurePluginStyles` alongside `import(entryUrl)`.
    let shell_name = shell_plugin
        .filter(|b| b.is_first_party())
        .map(|b| b.name.as_str());
    let active_plugin_bundle = resolve_active_route_preload_plugin(
        enabled_plugins,
        requested_view,
        configured_default_view,
    )
    .and_then(|idx| enabled_plugins.get(idx))
    .filter(|b| b.is_first_party() && Some(b.name.as_str()) != shell_name);
    let active_plugin = active_plugin_bundle.map(|b| b.name.as_str());

    // Single immutable domain-free shell stylesheet bundle (`ui/theme.css` + optional non-inlined
    // theme overrides + `ui/boot.css` + sorted shell `ui/components/*.css`), optional
    // `ui/components-extra.css` when the active route imports `@imp/components-extra`, plus one
    // immutable bundle per active plugin (`@layer widgets`), falling back to individual `<link>`
    // tags if any sheet contains top-level `@import`/`url()`/`@namespace`.
    let mut head_links = String::new();
    if ui_css_bundled {
        head_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
        ));
        let asset_prefix = format!("/assets/{hash}/");
        let needs_extra_css = modulepreloads.iter().any(|u| {
            u.contains("/ui/components/chunk-components-extra-")
                || u.strip_prefix(&asset_prefix)
                    .is_some_and(|lp| EXTRA_UI_JS.contains(&lp))
        }) || active_plugin_bundle.is_some_and(plugin_uses_extra_ui);
        if needs_extra_css && !ordered_ui_css_keys(manifest, UiCssBundleKind::Extra).is_empty() {
            head_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/{UI_CSS_EXTRA_LOGICAL}\" data-imp-ui-extra-bundle=\"1\">\n"
            ));
        }
    } else {
        for key in ordered_ui_css_keys(manifest, UiCssBundleKind::NonLazy) {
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
    if let Some(bundle) = shell_plugin.filter(|b| b.is_first_party()) {
        append_plugin_css(&mut head_links, bundle);
    }
    for bundle in enabled_plugins {
        if !bundle.is_first_party() || Some(bundle.name.as_str()) == shell_name {
            continue;
        }
        let is_active = active_plugin == Some(bundle.name.as_str());
        let is_css_only = bundle.entry_url.is_none() && bundle.boot_url.is_none();
        if is_active || is_css_only {
            append_plugin_css(&mut head_links, bundle);
        }
    }
    // Flatten multi-hop ES module waterfalls into one parallel fetch wave (excluding lazy assets).
    for href in modulepreloads {
        let prefixed = pfx(href);
        head_links.push_str(&format!("  <link rel=\"modulepreload\" href=\"{prefixed}\">\n"));
    }

    let plugins_script = format!(
        "  <script type=\"application/json\" id=\"imp-mvp-plugins\" nonce=\"{nonce}\">{}</script>\n",
        escape_json_for_html_script(plugins_payload),
    );
    let entry_tag = match shell_plugin
        .filter(|b| b.is_first_party())
        .and_then(|b| b.boot_url.as_deref())
    {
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
  <style nonce=\"{nonce}\">{SHELL_SKELETON_CSS}</style>\n\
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
  <div id=\"imp-root\" data-imp-shell=\"mvp\">{SHELL_SKELETON_HTML}</div>\n\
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
    if !bundle.is_first_party() {
        // Never advertise main-frame JS/CSS URLs for sandboxed plugins (`G1`). Only confined,
        // non-executable declarative `spec_ref` resources surviving Stage-A are precache-safe.
        if let Some(tree) = bundle.tree.as_deref() {
            for block in &bundle.blocks {
                for rep in &block.representations {
                    let Some(spec_ref) = rep.spec_ref.as_deref() else {
                        continue;
                    };
                    let segs: Vec<String> = spec_ref.split('/').map(str::to_string).collect();
                    if tree.files.contains_key(spec_ref)
                        && strict_asset_mime(spec_ref).is_some()
                        && bundle.provenance.check_asset_access(&segs, false).is_ok()
                    {
                        urls.insert(pfx(&format!("{base}/{spec_ref}")));
                    }
                }
            }
        }
        return urls.into_iter().collect();
    }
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
    if let Some(pack) = bundle.esm_pack.as_deref() {
        for rel in pack.chunks.keys() {
            urls.insert(pfx(&format!("{base}/{rel}")));
        }
    }
    if let Some(tree) = bundle.tree.as_deref() {
        for k in &tree.keys {
            let is_dist_js =
                k.starts_with("ui/dist/") && (k.ends_with(".js") || k.ends_with(".mjs"));
            if is_dist_js
                && bundle
                    .esm_pack
                    .as_deref()
                    .is_some_and(|p| p.inlined.contains(k) && !p.chunks.contains_key(k))
            {
                continue;
            }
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
            let first_party = b.is_first_party();
            let entry_url = if first_party {
                b.entry_url.as_deref()
            } else {
                None
            };
            let boot_url = if first_party {
                b.boot_url.as_deref()
            } else {
                None
            };
            let has_frame_page = b.pages.iter().any(|p| {
                p.mode == crate::mvp_pages::MvpPageMode::Frame && p.frame_url.is_some()
            });
            let declarative_only = b.provenance.tainted
                || b.provenance.ring == impromptu_services::blocks::TrustRing::Ring3b;
            if first_party {
                if entry_url.is_none()
                    && boot_url.is_none()
                    && !has_frame_page
                    && b.blocks.is_empty()
                    && (declarative_only || b.shortcuts.is_empty())
                {
                    return None;
                }
            } else if !b.provenance.allows_sandboxed_ui()
                || (b.blocks.is_empty() && !has_frame_page)
            {
                return None;
            }
            let style_urls: Vec<String> = if first_party {
                b.style_urls.iter().map(|u| pfx(u)).collect()
            } else {
                Vec::new()
            };
            let asset_urls = collect_plugin_precache_urls(b, base_path);
            let mut obj = serde_json::Map::with_capacity(14);
            obj.insert("name".into(), serde_json::json!(b.name));
            obj.insert("sha16".into(), serde_json::json!(b.tree_sha16));
            obj.insert("trust".into(), serde_json::json!(b.provenance.trust));
            obj.insert("ring".into(), serde_json::json!(b.provenance.ring));
            if b.provenance.tainted {
                obj.insert("tainted".into(), serde_json::json!(true));
            }
            // Enforce G1 (`specs/blocks.md`, `OD-5(A)`): omit main-frame `entryUrl`,
            // `bootUrl`, `layoutUrl`, and `styleBundleUrl` whenever `trust !== "first-party"`.
            if first_party {
                if let Some(eu) = entry_url {
                    obj.insert("entryUrl".into(), serde_json::json!(pfx(eu)));
                }
                if let Some(bu) = boot_url {
                    obj.insert("bootUrl".into(), serde_json::json!(pfx(bu)));
                }
                if let Some(layout_url) = b.layout_url.as_deref() {
                    obj.insert("layoutUrl".into(), serde_json::json!(pfx(layout_url)));
                }
            }
            obj.insert("styleUrls".into(), serde_json::json!(style_urls));
            if first_party {
                if let Some(style_bundle_url) = b.style_bundle_url.as_deref() {
                    obj.insert(
                        "styleBundleUrl".into(),
                        serde_json::json!(pfx(style_bundle_url)),
                    );
                }
            }
            obj.insert("assetUrls".into(), serde_json::json!(asset_urls));
            obj.insert("omnibox".into(), serde_json::json!(b.omnibox));
            if first_party && !b.layouts.is_empty() {
                obj.insert("layouts".into(), serde_json::json!(b.layouts));
            }
            let wire_pages: Vec<crate::mvp_pages::MvpPluginPageDecl> = if b.pages.is_empty() {
                Vec::new()
            } else {
                b.pages
                    .iter()
                    .filter(|p| {
                        first_party
                            || (!declarative_only
                                && p.mode == crate::mvp_pages::MvpPageMode::Frame
                                && p.frame_url.is_some())
                    })
                    .map(|p| p.for_wire(base_path))
                    .collect()
            };
            if !wire_pages.is_empty() {
                obj.insert("pages".into(), serde_json::json!(wire_pages));
            }
            if !b.shortcuts.is_empty() && !declarative_only {
                let mut ignored = Vec::new();
                let wire_shortcuts = crate::mvp_shortcuts::filter_shortcuts_for_provenance(
                    &crate::mvp_shortcuts::ShortcutProvenance {
                        plugin: &b.name,
                        source: "wire",
                        first_party,
                        widgets_granted: b.provenance.widgets_granted,
                        declarative_only,
                        pages: &wire_pages,
                        blocks: &b.blocks,
                    },
                    b.shortcuts.clone(),
                    &mut ignored,
                );
                if !wire_shortcuts.is_empty() {
                    obj.insert("shortcuts".into(), serde_json::json!(wire_shortcuts));
                }
            }
            obj.insert("blocks".into(), serde_json::json!(b.blocks));
            Some(serde_json::Value::Object(obj))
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
        "feedback_destination": precache.feedback_destination,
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

#[derive(Clone, PartialEq, Eq, Hash)]
struct StaticShellCacheKey {
    instance_id: String,
    base_path: String,
    hot_reload: bool,
    logo_v: String,
    favicon_v: String,
    logo_override_attrs: String,
}

struct CachedStaticShell {
    html: Bytes,
    csp: HeaderValue,
    etag: String,
}

/// Stamp-gated cache entry for shell manifest, UI build fingerprint, CSS bundle availability,
/// and configured `plugins.workbench.default_view`.
struct CachedShellAssets {
    manifest: Arc<AssetManifest>,
    manifest_renderable: bool,
    fp: crate::hot_reload::UiBuildFingerprint,
    ui_bundled: bool,
    ui_esm: Arc<CachedUiEsmPack>,
    cacheable: bool,
    default_view: Option<String>,
    feedback_destination: bool,
    dir_stamps: Vec<(PathBuf, Option<FileMetaStamp>)>,
    file_stamps: Vec<(PathBuf, Option<FileMetaStamp>)>,
    static_shell_cache: Mutex<HashMap<StaticShellCacheKey, Arc<CachedStaticShell>>>,
}

struct ShellAssetStamps {
    dirs: Vec<(PathBuf, Option<FileMetaStamp>)>,
    files: Vec<(PathBuf, Option<FileMetaStamp>)>,
    any_racy: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ShellAssetsScopeKey {
    frontend_dir: Option<PathBuf>,
    overlay_root: Option<PathBuf>,
    overlay_canon_root: Option<PathBuf>,
    overlay_plugin_subdirs: Vec<PathBuf>,
    cfg_stamp: crate::services::ConfigFileStamp,
    stack_env: Option<String>,
    plugin_roots: Vec<PathBuf>,
    builtin_roots: Vec<PathBuf>,
    embedded_packs_sig: Vec<(&'static str, usize, usize)>,
}

fn non_symlink_stamp(path: &Path) -> (Option<FileMetaStamp>, bool) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_symlink() => {
            let st = file_meta_stamp(&m);
            (Some(st), is_racy_mtime(st))
        }
        Ok(_) => (Some((u64::MAX, 0, u64::MAX)), true),
        Err(e) if e.kind() == ErrorKind::NotFound => (None, false),
        Err(_) => (Some((u64::MAX, 1, u64::MAX)), true),
    }
}

fn stamps_still_fresh(stamps: &[(PathBuf, Option<FileMetaStamp>)]) -> bool {
    stamps.iter().all(|(path, expected)| {
        let (cur, racy) = non_symlink_stamp(path);
        !racy && cur == *expected
    })
}

fn record_dir_and_files(
    dir: &Path,
    exts: &[&str],
    named: &[&str],
    out: &mut ShellAssetStamps,
) {
    let (dst, dr) = non_symlink_stamp(dir);
    out.any_racy |= dr;
    out.dirs.push((dir.to_path_buf(), dst));
    if dst.is_none() {
        return;
    }
    if !exts.is_empty() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut children: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .and_then(std::ffi::OsStr::to_str)
                        .is_some_and(|e| exts.contains(&e))
                })
                .collect();
            children.sort();
            for child in children {
                let (fst, fr) = non_symlink_stamp(&child);
                out.any_racy |= fr;
                out.files.push((child, fst));
            }
        }
    }
    for name in named {
        let child = dir.join(name);
        let (fst, fr) = non_symlink_stamp(&child);
        out.any_racy |= fr;
        out.files.push((child, fst));
    }
}

fn record_asset_tree(root: &Path, out: &mut ShellAssetStamps) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let (dst, dr) = non_symlink_stamp(&dir);
        out.any_racy |= dr;
        out.dirs.push((dir.clone(), dst));
        if dst.is_none() || dr {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(std::ffi::OsStr::to_str) else {
                continue;
            };
            if matches!(name, "tests" | "node_modules" | "target") || name.starts_with('.') {
                continue;
            }
            match std::fs::symlink_metadata(&child) {
                Ok(m) if m.file_type().is_symlink() => {
                    out.any_racy = true;
                    out.files.push((child, Some((u64::MAX, 0, u64::MAX))));
                }
                Ok(m) if m.is_dir() => stack.push(child),
                Ok(m) if m.is_file() => {
                    let ext = child
                        .extension()
                        .and_then(std::ffi::OsStr::to_str)
                        .unwrap_or("");
                    if strict_asset_mime(name).is_some()
                        || matches!(ext, "ts" | "mts" | "html" | "json" | "txt" | "webmanifest")
                    {
                        let st = file_meta_stamp(&m);
                        out.any_racy |= is_racy_mtime(st);
                        out.files.push((child, Some(st)));
                    }
                }
                _ => {}
            }
        }
    }
}

fn add_ui_dir_stamps(ui_dir: &Path, out: &mut ShellAssetStamps) {
    record_dir_and_files(ui_dir, &[], &["manifest.webmanifest"], out);
    if out.dirs.last().is_some_and(|(_, st)| st.is_none()) {
        return;
    }
    record_dir_and_files(&ui_dir.join("static"), &[], &["manifest.webmanifest"], out);
    for root in ui_roots_for_frontend_dir(ui_dir) {
        record_dir_and_files(
            &root.join("dist"),
            &["css", "js", "mjs"],
            &["asset_manifest.json", "custom-elements.json", "llms.txt"],
            out,
        );
        for sub in ["theme", "components", "core", "sdk"] {
            record_asset_tree(&root.join(sub), out);
        }
    }
}

fn add_plugin_dir_stamps(pdir: &Path, skip_ui_assets: bool, out: &mut ShellAssetStamps) {
    let manifest_p = pdir.join("plugin.toml");
    let (pst, pr) = non_symlink_stamp(&manifest_p);
    out.any_racy |= pr;
    out.files.push((manifest_p, pst));
    if !skip_ui_assets {
        record_asset_tree(&pdir.join("ui"), out);
        record_asset_tree(&pdir.join("assets"), out);
    }
}

fn is_shadowed_plugin_dir(pdir: &Path, shadowed: &BTreeSet<String>) -> bool {
    !shadowed.is_empty()
        && pdir
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|n| shadowed.contains(n))
}

fn add_plugin_root_stamps(
    proot: &Path,
    shadowed: &BTreeSet<String>,
    out: &mut ShellAssetStamps,
) {
    let (rst, rr) = non_symlink_stamp(proot);
    out.any_racy |= rr;
    out.dirs.push((proot.to_path_buf(), rst));
    if rst.is_none() {
        return;
    }
    let is_plugin_dir = proot.join("plugin.toml").exists();
    if is_plugin_dir {
        add_plugin_dir_stamps(proot, is_shadowed_plugin_dir(proot, shadowed), out);
    }
    if let Ok(rd) = std::fs::read_dir(proot) {
        let mut subs: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        subs.sort();
        for sub in subs {
            if is_plugin_dir
                && sub
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|n| {
                        matches!(
                            n,
                            "src"
                                | "ui"
                                | "assets"
                                | "tests"
                                | "node_modules"
                                | "target"
                                | "skills"
                                | "verifiers"
                        ) || n.starts_with('.')
                    })
            {
                continue;
            }
            if std::fs::symlink_metadata(&sub)
                .is_ok_and(|m| m.is_dir() || m.file_type().is_symlink())
            {
                add_plugin_dir_stamps(&sub, is_shadowed_plugin_dir(&sub, shadowed), out);
            }
        }
    }
}

fn capture_shell_asset_stamps(
    overlay: &UiAssetOverlay,
    overlay_canon_root: Option<&Path>,
    fp_scope: &crate::hot_reload::UiWatchScope,
    stack_env: Option<&str>,
) -> ShellAssetStamps {
    let cfg_path = fp_scope.config_path.as_deref();
    let plugin_roots = &fp_scope.plugin_roots;
    let builtin_roots = &fp_scope.builtin_plugin_roots;
    let mut out = ShellAssetStamps {
        dirs: Vec::new(),
        files: Vec::new(),
        any_racy: false,
    };
    let no_shadow = BTreeSet::new();
    // Mirror `hot_reload::compute_ui_build_fingerprint_with_overlay`: when `IMP_UI_ASSETS_ROOT` is
    // configured, overlay and embedded plugins do not serve un-staged on-disk `ui/`/`assets/`.
    // `load_shell_store_state_cached` still stamps `ui/`/`assets/` for any non-isolated disk copy.
    let mut shadowed_names = BTreeSet::new();
    if overlay.root.is_some() {
        for d in overlay.overlay_plugin_dirs() {
            if let Some(n) = d.file_name().and_then(std::ffi::OsStr::to_str) {
                shadowed_names.insert(n.to_string());
            }
        }
        for pack in &fp_scope.embedded_plugin_assets {
            shadowed_names.insert(pack.plugin.to_string());
        }
    }

    if let Some(ref root) = overlay.root {
        if let Some(canon) = overlay_canon_root {
            let (rst, rr) = non_symlink_stamp(canon);
            out.any_racy |= rr;
            out.dirs.push((canon.to_path_buf(), rst));
            add_ui_dir_stamps(&canon.join("ui"), &mut out);
            let default_sub = [PathBuf::from("plugins")];
            let subdirs: &[PathBuf] = if overlay.plugin_subdirs.is_empty() {
                &default_sub
            } else {
                &overlay.plugin_subdirs
            };
            for sub in subdirs {
                add_plugin_root_stamps(&canon.join(sub), &no_shadow, &mut out);
            }
        } else {
            let (rst, rr) = non_symlink_stamp(root);
            out.any_racy |= rr;
            out.dirs.push((root.clone(), rst));
        }
    } else if let Some(ref fe) = overlay.frontend_dir {
        add_ui_dir_stamps(fe, &mut out);
        if let Some(sib) = fe.parent().map(|p| p.join("plugins")) {
            add_plugin_root_stamps(&sib, &no_shadow, &mut out);
        }
    }
    for r in plugin_roots.iter().chain(builtin_roots.iter()) {
        add_plugin_root_stamps(r, &shadowed_names, &mut out);
    }
    if let Ok(extra) = crate::load_plugin_roots(cfg_path) {
        for r in &extra {
            add_plugin_root_stamps(r, &shadowed_names, &mut out);
        }
    }
    if let Some(cp) = cfg_path.filter(|p| p.is_file()) {
        if let Ok(val) = impromptu_core::config::try_load_config::<serde_json::Value>(cp) {
            if let Ok(entries) = impromptu_core::stack::parse_stack_entries(&val, cp.parent()) {
                if !entries.is_empty() {
                    let active = match stack_env {
                        Some(sel) => impromptu_core::stack::resolve_bootstrap_stack(
                            Some(sel),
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
                                add_plugin_dir_stamps(
                                    pdir,
                                    is_shadowed_plugin_dir(pdir, &shadowed_names),
                                    &mut out,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    out.dirs.sort_by(|a, b| a.0.cmp(&b.0));
    out.dirs.dedup_by(|a, b| a.0 == b.0);
    out.files.sort_by(|a, b| a.0.cmp(&b.0));
    out.files.dedup_by(|a, b| a.0 == b.0);
    out
}

#[cfg(test)]
fn load_shell_assets_cached(
    overlay: &UiAssetOverlay,
    fp_scope: &crate::hot_reload::UiWatchScope,
    cfg_stamp: &crate::services::ConfigFileStamp,
) -> Result<Arc<CachedShellAssets>, String> {
    load_shell_assets_cached_with_hit(overlay, fp_scope, cfg_stamp).map(|(a, _)| a)
}

fn load_shell_assets_cached_with_hit(
    overlay: &UiAssetOverlay,
    fp_scope: &crate::hot_reload::UiWatchScope,
    cfg_stamp: &crate::services::ConfigFileStamp,
) -> Result<(Arc<CachedShellAssets>, bool), String> {
    static SHELL_FP_CACHE: OnceLock<Mutex<HashMap<ShellAssetsScopeKey, Arc<CachedShellAssets>>>> =
        OnceLock::new();
    let overlay_canon_root = overlay.canonical_root();
    let stack_env = std::env::var(impromptu_core::stack::STACK_ENV_VAR)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let key = ShellAssetsScopeKey {
        frontend_dir: overlay.frontend_dir.clone(),
        overlay_root: overlay.root.clone(),
        overlay_canon_root: overlay_canon_root.clone(),
        overlay_plugin_subdirs: overlay.plugin_subdirs.clone(),
        cfg_stamp: cfg_stamp.clone(),
        stack_env: stack_env.clone(),
        plugin_roots: fp_scope.plugin_roots.clone(),
        builtin_roots: fp_scope.builtin_plugin_roots.clone(),
        embedded_packs_sig: fp_scope
            .embedded_plugin_assets
            .iter()
            .map(|p| (p.plugin, p.assets.as_ptr() as usize, p.assets.len()))
            .collect(),
    };
    let lock = SHELL_FP_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let candidate = lock.lock().ok().and_then(|g| g.get(&key).cloned());
    if let Some(hit) = candidate {
        if stamps_still_fresh(&hit.dir_stamps) && stamps_still_fresh(&hit.file_stamps) {
            return Ok((hit, true));
        }
    }
    let stamps = capture_shell_asset_stamps(
        overlay,
        overlay_canon_root.as_deref(),
        fp_scope,
        stack_env.as_deref(),
    );
    let manifest = load_asset_manifest_for_overlay(overlay)?;
    let manifest_renderable = manifest.asset_url("ui/theme.css").is_some()
        && manifest.asset_url("ui/boot.js").is_some()
        && !manifest.theme_bootstrap.to_ascii_lowercase().contains("</script");
    let fp = crate::hot_reload::compute_ui_build_fingerprint_scope(fp_scope);
    let ui_bundled = resolve_ui_asset_for_overlay(
        overlay,
        &manifest.asset_manifest_hash,
        UI_CSS_BUNDLE_LOGICAL,
        "text/css; charset=utf-8",
    )
    .ok()
    .flatten()
    .is_some();
    let effective_ui = overlay.effective_ui_dir();
    let ui_esm = load_ui_esm_pack_cached(
        effective_ui.as_deref(),
        overlay.root.is_some(),
        &manifest,
    );
    let default_view = load_configured_default_view(fp_scope.config_path.as_deref());
    let feedback_destination =
        load_configured_feedback_destination(fp_scope.config_path.as_deref());
    let cacheable = !stamps.any_racy
        && stamps_still_fresh(&stamps.dirs)
        && stamps_still_fresh(&stamps.files);
    let entry = Arc::new(CachedShellAssets {
        manifest,
        manifest_renderable,
        fp,
        ui_bundled,
        ui_esm,
        cacheable,
        default_view,
        feedback_destination,
        dir_stamps: stamps.dirs,
        file_stamps: stamps.files,
        static_shell_cache: Mutex::new(HashMap::new()),
    });
    if cacheable {
        if let Ok(mut guard) = lock.lock() {
            if guard.len() >= MAX_SHELL_FP_CACHE_ENTRIES && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&entry));
        }
    }
    Ok((entry, false))
}

/// Bounded out-of-process SQLite probe cadence (`M0.3` / `P2-1`): when the backing SQLite/WAL
/// stamp changes without an in-process `mvp_epoch` bump (e.g. heartbeats/traces vs an external CLI
/// plugin/channel commit), `SHELL_STORE_CACHE` probes [`probe_shell_registry_rev`] at most once per
/// `2 s` (and immediately on DB inode replacement) instead of busting on every WAL write.
const SHELL_REGISTRY_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_SHELL_ROUTE_PRELOAD_ENTRIES: usize = 16;

#[derive(Clone, PartialEq, Eq, Hash)]
struct ShellStoreCacheKey {
    read_cache_id: usize,
    store_path: PathBuf,
    store_id: String,
}

/// Lightweight registry revision fingerprint for `GET /` out-of-process SQLite invalidation.
/// Captures Store identity/DDL plus plugin and channel registry state while staying completely
/// invariant to messages, heartbeats, traces, tasks, inbox items, and dispatch state writes.
#[derive(Clone, PartialEq, Eq, Debug)]
struct ShellRegistryRev {
    store_uid: String,
    schema_version: u64,
    plugins_stamp: (bool, u64),
    channels_stamp: u64,
}

#[derive(Clone, Copy)]
struct ShellRegistryProbeState {
    checked_db_stamp: crate::services::SqliteFileStamp,
    checked_db_ino: u64,
    last_probed_at: std::time::Instant,
}

fn read_channels_registry_stamp(store: &impromptu_store::Store) -> Result<u64, String> {
    use std::hash::{Hash, Hasher};
    let nodes = store
        .node_query(impromptu_store::NodeQuery {
            any_tags: vec![
                impromptu_swarm::TAG_PLUGIN_CHANNEL.to_string(),
                impromptu_swarm::TAG_USER_CHANNEL.to_string(),
            ],
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    let mut entries: Vec<(String, u64, i64, bool, Vec<String>, String)> = nodes
        .into_iter()
        .map(|n| {
            let mut tags = n.tags;
            tags.sort_unstable();
            let body = serde_json::to_string(&n.body).unwrap_or_default();
            (n.id, n.version, n.updated_at, n.deleted, tags, body)
        })
        .collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    entries.hash(&mut h);
    Ok(h.finish())
}

fn probe_shell_registry_rev(store: &impromptu_store::Store) -> Result<ShellRegistryRev, String> {
    let sm = store.sync_meta().map_err(|e| e.to_string())?;
    let plugins_stamp = crate::server::etag_cache::read_plugins_table_full_rev(store)?;
    let channels_stamp = read_channels_registry_stamp(store)?;
    Ok(ShellRegistryRev {
        store_uid: sm.store_uid,
        schema_version: sm.schema_version,
        plugins_stamp,
        channels_stamp,
    })
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ShellEtagCacheKey {
    viewer_scope: String,
    auth_required: bool,
    instance_id: String,
    base_path: String,
    hot_reload: bool,
    rel_path: String,
    raw_query: String,
    theme_req_key: String,
    viewer_user: String,
    viewer_from_header: bool,
    promoted_sig: u64,
    settings_epoch: u64,
    logo_cfg_stamp: u64,
}

#[derive(Clone)]
struct CachedShellEtag {
    etag: String,
    permissions_policy: &'static str,
}

fn compute_logo_cfg_stamp(cfg: &crate::ServerConfig, cfg_path: Option<&Path>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let paths = crate::api_settings::resolve_settings_paths(cfg);
    for p in [paths.bundle_path.as_deref(), paths.user_path.as_deref()] {
        match p {
            Some(path) if Some(path) != cfg_path => {
                1u8.hash(&mut h);
                path.hash(&mut h);
                crate::services::config_content_stamp(Some(path)).hash(&mut h);
            }
            Some(_) => 2u8.hash(&mut h),
            None => 0u8.hash(&mut h),
        }
    }
    for ov in cfg.env_overrides.iter().chain(cfg.cli_overrides.iter()) {
        if matches!(ov.path.as_str(), "ui.logo_fg" | "ui.logo_bg" | "ui.logo_accent") {
            ov.path.hash(&mut h);
            ov.value.as_str().hash(&mut h);
        }
    }
    h.finish()
}

/// Viewer-independent snapshot of a store's discovered plugin bundles, `(store_uid, schema_version)`,
/// and per-route `modulepreload` closures, invalidated strictly on `(mvp_epoch, frontend_gen,
/// cfg_stamp_hash)` + asset file stamps plus a bounded `2 s` `shell_registry_rev` probe when
/// out-of-process SQLite writes advance `cur_db != checked_db_stamp`.
struct CachedShellStoreState {
    shell_assets: Arc<CachedShellAssets>,
    cfg_stamp_hash: u64,
    mvp_epoch: u64,
    frontend_gen: u64,
    shell_registry_rev: ShellRegistryRev,
    probe: Mutex<ShellRegistryProbeState>,
    extra_dirs: Vec<(PathBuf, Option<FileMetaStamp>)>,
    extra_files: Vec<(PathBuf, Option<FileMetaStamp>)>,
    store_uid: String,
    schema_version: u64,
    bundles: Vec<MvpPluginBundle>,
    disabled: Vec<String>,
    attachment_sources: Vec<crate::api_attachments::AttachmentSourceDescriptor>,
    route_preloads: Mutex<HashMap<Option<String>, Arc<Vec<String>>>>,
    etag_cache: Mutex<HashMap<ShellEtagCacheKey, CachedShellEtag>>,
}

impl CachedShellStoreState {
    fn modulepreloads_for_route(
        &self,
        effective_ui: Option<&Path>,
        requested_view: Option<&str>,
    ) -> Arc<Vec<String>> {
        let key = requested_view.map(str::to_string);
        if let Some(hit) = self
            .route_preloads
            .lock()
            .ok()
            .and_then(|g| g.get(&key).cloned())
        {
            return hit;
        }
        let shell_idx = self
            .bundles
            .iter()
            .position(|b| b.is_first_party() && b.boot_url.is_some());
        let computed = Arc::new(collect_mvp_modulepreloads_for_route(
            effective_ui,
            &self.shell_assets.manifest,
            Some(&self.shell_assets.ui_esm),
            shell_idx.and_then(|i| self.bundles.get(i)),
            &self.bundles,
            requested_view,
            self.shell_assets.default_view.as_deref(),
        ));
        if let Ok(mut g) = self.route_preloads.lock() {
            if g.len() >= MAX_SHELL_ROUTE_PRELOAD_ENTRIES && !g.contains_key(&key) {
                g.clear();
            }
            g.insert(key, Arc::clone(&computed));
        }
        computed
    }
}

fn db_stamp_with_ino(store_path: &Path) -> Option<(crate::services::SqliteFileStamp, u64)> {
    let stamp = crate::services::db_file_stamp(store_path)?;
    let meta = std::fs::symlink_metadata(store_path).ok()?;
    Some((stamp, file_meta_stamp(&meta).2))
}

#[cfg(test)]
fn load_shell_store_state_cached(
    lookup: &PluginAssetLookup<'_>,
    store_id: &str,
    shell_assets: &Arc<CachedShellAssets>,
    cfg_stamp_hash: u64,
) -> Arc<CachedShellStoreState> {
    load_shell_store_state_cached_with_hit(lookup, store_id, shell_assets, cfg_stamp_hash).0
}

fn load_shell_store_state_cached_with_hit(
    lookup: &PluginAssetLookup<'_>,
    store_id: &str,
    shell_assets: &Arc<CachedShellAssets>,
    cfg_stamp_hash: u64,
) -> (Arc<CachedShellStoreState>, bool) {
    static SHELL_STORE_CACHE: OnceLock<
        Mutex<HashMap<ShellStoreCacheKey, Arc<CachedShellStoreState>>>,
    > = OnceLock::new();
    let lock = SHELL_STORE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = ShellStoreCacheKey {
        read_cache_id: std::ptr::from_ref(lookup.read_cache) as usize,
        store_path: lookup.store_path.to_path_buf(),
        store_id: store_id.to_string(),
    };
    let mut mvp_epoch = lookup.read_cache.mvp_plugins_epoch();
    let frontend_gen = lookup.read_cache.current_frontend_gen();
    let pre_db = shell_assets
        .cacheable
        .then(|| db_stamp_with_ino(lookup.store_path))
        .flatten();
    if let Some((cur_db, cur_ino)) = pre_db {
        let candidate = lock.lock().ok().and_then(|g| g.get(&key).cloned());
        if let Some(hit) = candidate {
            if hit.mvp_epoch == mvp_epoch
                && hit.frontend_gen == frontend_gen
                && hit.cfg_stamp_hash == cfg_stamp_hash
                && Arc::ptr_eq(&hit.shell_assets, shell_assets)
                && stamps_still_fresh(&hit.extra_dirs)
                && stamps_still_fresh(&hit.extra_files)
                && lookup.read_cache.mvp_plugins_epoch() == mvp_epoch
            {
                let probe_snap = hit.probe.lock().ok().map(|g| *g);
                if let Some(ps) = probe_snap {
                    let ino_changed = cur_ino != ps.checked_db_ino;
                    let db_changed = ino_changed || cur_db != ps.checked_db_stamp;
                    if !db_changed
                        || (!ino_changed && ps.last_probed_at.elapsed() < SHELL_REGISTRY_PROBE_INTERVAL)
                    {
                        return (hit, true);
                    }
                    match probe_shell_registry_rev(lookup.store) {
                        Ok(ref cur_rev) if cur_rev == &hit.shell_registry_rev => {
                            if let Ok(mut g) = hit.probe.lock() {
                                g.checked_db_stamp = cur_db;
                                g.checked_db_ino = cur_ino;
                                g.last_probed_at = std::time::Instant::now();
                            }
                            if lookup.read_cache.mvp_plugins_epoch() == mvp_epoch
                                && lookup.read_cache.current_frontend_gen() == frontend_gen
                            {
                                return (hit, true);
                            }
                        }
                        Ok(ref cur_rev) => {
                            // External out-of-process CLI mutation detected: purge downstream
                            // plugin/mvp read caches so `lookup.registry()` and `/api/mvp/plugins`
                            // immediately observe the committed SQLite state.
                            if cur_rev.plugins_stamp != hit.shell_registry_rev.plugins_stamp
                                || cur_rev.store_uid != hit.shell_registry_rev.store_uid
                                || cur_rev.schema_version != hit.shell_registry_rev.schema_version
                            {
                                lookup.read_cache.invalidate_catalog();
                            } else {
                                lookup.read_cache.invalidate_mvp_plugins();
                            }
                            mvp_epoch = lookup.read_cache.mvp_plugins_epoch();
                        }
                        Err(_) => {
                            lookup.read_cache.invalidate_mvp_plugins();
                            mvp_epoch = lookup.read_cache.mvp_plugins_epoch();
                        }
                    }
                }
            }
        }
    }

    let pre_rev = pre_db
        .is_some()
        .then(|| probe_shell_registry_rev(lookup.store).ok())
        .flatten();

    // Fail closed if `config.toml` or Store plugin discovery errors: mount zero plugin bundles
    // (falling back to stock `ui/boot.js`) rather than advertising disabled plugins as enabled.
    let (bundles, disabled, attachment_sources, disc_ok) = match discover_mvp_plugin_bundles(lookup)
    {
        Ok((e, d, a)) => (e, d, a, true),
        Err(err) => {
            eprintln!("[ui] discover_mvp_plugin_bundles (/) failed closed: {err}");
            (Vec::new(), Vec::new(), Vec::new(), false)
        }
    };
    // Read `sync_meta` after plugin discovery so lazy first-request plugin-table DDL is
    // reflected in both the emitted `imp-schema-version` meta tag and the initial shell ETag.
    let (store_uid, schema_version, meta_ok) = match lookup.store.sync_meta() {
        Ok(sm) => (sm.store_uid, sm.schema_version, true),
        Err(_) => (String::new(), 1, false),
    };

    let mut extra = ShellAssetStamps {
        dirs: Vec::new(),
        files: Vec::new(),
        any_racy: false,
    };
    let mut reg_ok = false;
    if disc_ok && meta_ok && pre_db.is_some() {
        if let Ok(reg) = lookup.registry() {
            reg_ok = true;
            let cfg_snap = lookup
                .overlay
                .root
                .is_some()
                .then(|| mvp_blocks::ConfigPolicySnapshot::load(lookup.cfg_path).ok())
                .flatten();
            for rec in &reg.records {
                if rec.record.path.is_empty() {
                    continue;
                }
                let pdir = Path::new(&rec.record.path);
                let has_emb = lookup
                    .embedded_packs
                    .iter()
                    .any(|p| p.plugin == rec.record.name);
                let skip_ui = cfg_snap.as_ref().is_some_and(|snap| {
                    mvp_blocks::should_isolate_embedded_from_disk(
                        true,
                        has_emb,
                        &rec.record.name,
                        Some(pdir),
                        lookup.cfg_path,
                        lookup.store_path,
                        snap,
                    )
                });
                let mp = pdir.join("plugin.toml");
                let has_mp = shell_assets
                    .file_stamps
                    .binary_search_by(|(p, _)| p.cmp(&mp))
                    .is_ok();
                let needs_ui = !skip_ui
                    && shell_assets
                        .dir_stamps
                        .binary_search_by(|(p, _)| p.cmp(&pdir.join("ui")))
                        .is_err();
                if !has_mp {
                    add_plugin_dir_stamps(pdir, skip_ui, &mut extra);
                } else if needs_ui {
                    record_asset_tree(&pdir.join("ui"), &mut extra);
                    record_asset_tree(&pdir.join("assets"), &mut extra);
                }
            }
        }
    }
    let post_db = if reg_ok && !extra.any_racy {
        db_stamp_with_ino(lookup.store_path)
    } else {
        None
    };
    let post_rev = if post_db.is_some() {
        probe_shell_registry_rev(lookup.store).ok()
    } else {
        None
    };
    // Allow caching even when unrelated concurrent WAL writes (heartbeats/traces/messages)
    // advanced `post_db != pre_db`, provided `shell_registry_rev` remained unchanged across
    // discovery; if a registry mutation raced mid-build, skip caching so the next GET reloads.
    let rev_consistent = post_rev.as_ref().is_some_and(|rev| {
        rev.store_uid == store_uid
            && rev.schema_version == schema_version
            && pre_rev.as_ref() == Some(rev)
    });
    let can_cache = pre_db.is_some()
        && post_db.is_some()
        && rev_consistent
        && lookup.read_cache.mvp_plugins_epoch() == mvp_epoch
        && lookup.read_cache.current_frontend_gen() == frontend_gen;
    let (checked_db_stamp, checked_db_ino) = post_db.unwrap_or((
        crate::services::SqliteFileStamp {
            db_len: 0,
            db_mtime_ns: 0,
            wal_len: 0,
            wal_mtime_ns: 0,
            change_sig: 0,
        },
        0,
    ));
    let shell_registry_rev = post_rev.unwrap_or_else(|| ShellRegistryRev {
        store_uid: store_uid.clone(),
        schema_version,
        plugins_stamp: (false, 0),
        channels_stamp: 0,
    });
    let entry = Arc::new(CachedShellStoreState {
        shell_assets: Arc::clone(shell_assets),
        cfg_stamp_hash,
        mvp_epoch,
        frontend_gen,
        shell_registry_rev,
        probe: Mutex::new(ShellRegistryProbeState {
            checked_db_stamp,
            checked_db_ino,
            last_probed_at: std::time::Instant::now(),
        }),
        extra_dirs: extra.dirs,
        extra_files: extra.files,
        store_uid,
        schema_version,
        bundles,
        disabled,
        attachment_sources,
        route_preloads: Mutex::new(HashMap::new()),
        etag_cache: Mutex::new(HashMap::new()),
    });
    if can_cache {
        if let Ok(mut guard) = lock.lock() {
            if guard.len() >= MAX_SHELL_STORE_CACHE_ENTRIES && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&entry));
        }
    }
    (entry, false)
}

fn decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_query_param(query: Option<&str>, want_key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_query_component(k) == want_key {
            return Some(decode_query_component(v));
        }
    }
    None
}

fn load_configured_default_view(cfg_path: Option<&Path>) -> Option<String> {
    let cfg = impromptu_core::config::load_config_json(cfg_path?).ok()?;
    let raw = cfg
        .get("plugins")?
        .get("workbench")?
        .get("default_view")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();
    crate::mvp_pages::is_valid_page_id(&raw).then_some(raw)
}

fn load_configured_feedback_destination(cfg_path: Option<&Path>) -> bool {
    if let Ok((_, fb)) = crate::settings::load_ui_feedback_config(cfg_path) {
        let has_channel = fb.channel.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_script = fb.script.as_deref().is_some_and(|s| !s.trim().is_empty());
        return has_channel || has_script;
    }
    let Some(resolved) = impromptu_core::config::resolve_config_path(cfg_path) else {
        return false;
    };
    let Ok(cfg) = impromptu_core::config::load_config_json(&resolved) else {
        return false;
    };
    let Some(fb) = cfg.get("ui").and_then(|u| u.get("feedback")) else {
        return false;
    };
    let non_empty = |key: &str| {
        fb.get(key)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
    };
    non_empty("channel") || non_empty("script")
}

struct ShellEtagInputs<'a> {
    viewer_scope: &'a str,
    auth_required: bool,
    instance_id: &'a str,
    base_path: &'a str,
    hot_reload: bool,
    rel_path: &'a str,
    raw_query: &'a str,
    store_id: &'a str,
    store_uid: &'a str,
    schema_version: u64,
    cfg_stamp_hash: u64,
    manifest_hash: &'a str,
    theme_bootstrap: &'a str,
    ui_build_id: &'a str,
    css_build_id: &'a str,
    ui_bundled: bool,
    ui_esm_sig: &'a str,
    theme_req_key: &'a str,
    ssr_theme: &'a ResolvedServerUiTheme,
    viewer_user: &'a str,
    viewer_from_header: bool,
    shell_boot_url: Option<&'a str>,
    enabled_plugins: &'a [MvpPluginBundle],
    preloads: &'a [String],
    plugins_payload: &'a str,
    permissions_policy: &'a str,
}

fn compute_shell_weak_etag(inp: &ShellEtagInputs<'_>) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-shell-etag-v2\0");
    let put = |h: &mut Sha256, val: &[u8]| {
        h.update((val.len() as u64).to_le_bytes());
        h.update(val);
    };
    h.update([
        u8::from(inp.auth_required),
        u8::from(inp.hot_reload),
        u8::from(inp.ui_bundled),
        u8::from(inp.viewer_from_header),
    ]);
    h.update(inp.schema_version.to_le_bytes());
    h.update(inp.cfg_stamp_hash.to_le_bytes());
    let logo_key = inp.ssr_theme.logo.cache_key();
    let fav_key = inp.ssr_theme.live_favicon.cache_key();
    let logo_attrs = inp.ssr_theme.logo_overrides.html_data_attrs();
    for field in [
        inp.instance_id,
        inp.base_path,
        inp.rel_path,
        inp.raw_query,
        inp.store_id,
        inp.store_uid,
        inp.manifest_hash,
        inp.theme_bootstrap,
        inp.ui_build_id,
        inp.css_build_id,
        inp.ui_esm_sig,
        inp.theme_req_key,
        inp.ssr_theme.theme,
        inp.ssr_theme.scheme_pref,
        inp.ssr_theme.contrast_pref,
        inp.ssr_theme.color_scheme_meta,
        inp.ssr_theme.surface1_hex,
        inp.ssr_theme.manifest_href.as_str(),
        logo_key.as_str(),
        fav_key.as_str(),
        logo_attrs.as_str(),
        inp.viewer_user,
        inp.shell_boot_url.unwrap_or(""),
        inp.permissions_policy,
    ] {
        put(&mut h, field.as_bytes());
    }
    let fp_count = inp
        .enabled_plugins
        .iter()
        .filter(|b| b.is_first_party())
        .count();
    h.update((fp_count as u32).to_le_bytes());
    for b in inp.enabled_plugins.iter().filter(|b| b.is_first_party()) {
        put(&mut h, b.name.as_bytes());
        put(&mut h, b.style_bundle_url.as_deref().unwrap_or("").as_bytes());
        h.update((b.style_urls.len() as u32).to_le_bytes());
        for css in &b.style_urls {
            put(&mut h, css.as_bytes());
        }
    }
    h.update((inp.preloads.len() as u32).to_le_bytes());
    for href in inp.preloads {
        put(&mut h, href.as_bytes());
    }
    put(&mut h, inp.plugins_payload.as_bytes());
    let digest = h.finalize();
    crate::server::weak_content_etag(
        "shell",
        inp.viewer_scope,
        &[inp.store_id, inp.store_uid, inp.manifest_hash, inp.ui_build_id],
        &digest,
    )
}

struct ShellTiming {
    assets_dur: std::time::Duration,
    store_dur: std::time::Duration,
    cache_hit: bool,
}

impl ShellTiming {
    fn header_value(&self, shell_dur: std::time::Duration) -> String {
        let desc = if self.cache_hit { "hit" } else { "miss" };
        format!(
            "assets;dur={:.2}, store;dur={:.2}, shell;dur={:.2}, cache;desc={desc}",
            dur_ms(self.assets_dur),
            dur_ms(self.store_dur),
            dur_ms(shell_dur),
        )
    }
}

struct ShellPreparedFull {
    shell_assets: Arc<CachedShellAssets>,
    cfg_stamp_hash: u64,
    store_state: Arc<CachedShellStoreState>,
    promoted_bundles: Option<Vec<MvpPluginBundle>>,
    preloads: Arc<Vec<String>>,
    ssr_theme: ResolvedServerUiTheme,
    etag_key: ShellEtagCacheKey,
    etag_cacheable: bool,
    timing: ShellTiming,
}

enum ShellPrepared {
    NotModified {
        etag: String,
        permissions_policy: &'static str,
        ui_build_id: String,
        timing: ShellTiming,
    },
    Full(Box<ShellPreparedFull>),
}

fn build_shell_not_modified(
    etag_hdr: HeaderValue,
    pp: &'static str,
    ui_build_id: &str,
    server_timing: &str,
) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NOT_MODIFIED;
    let h = resp.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(SHELL_PRIVATE_REVALIDATE_CC),
    );
    h.insert(
        header::VARY,
        HeaderValue::from_static(crate::server::PRIVATE_API_VARY),
    );
    h.insert(
        HeaderName::from_static("accept-ch"),
        HeaderValue::from_static("Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(header::ETAG, etag_hdr);
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(pp),
    );
    set_header_if_valid(h, UI_BUILD_ID_HEADER, ui_build_id);
    set_header_if_valid(h, SERVER_TIMING_HEADER, server_timing);
    resp
}

/// `GET | HEAD /` (and `/index.html`) — auth-fenced `bfcache`-eligible canonical Workbench shell
/// with viewer/store/route/theme/config/manifest-scoped weak `ETag` (`304 Not Modified` on
/// matching `If-None-Match`), fresh per-`200` 128-bit CSP nonce, and active-route `modulepreload`.
pub(crate) async fn handle_shell(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
) -> Result<Response, ApiErr> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ApiErr(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".into(),
        ));
    }
    let rel_path = crate::settings::strip_base_path(uri.path(), &s.cfg.base_path)
        .unwrap_or("/")
        .to_string();
    let raw_query = uri.query().unwrap_or("").to_string();
    let requested_view = extract_query_param(uri.query(), "view")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    let requested_store_id = extract_query_param(uri.query(), "store_id")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let target_store = match requested_store_id.as_deref() {
        Some(sid) => crate::multistore::resolve_target_store(&s, Some(sid)).ok(),
        None => None,
    };
    let (store_id, store_handle, store_path) = match target_store {
        Some(ms) => (ms.store_id, ms.store, ms.store_path),
        None => {
            let act = s.active.borrow().clone();
            (act.store_id, act.store, act.store_path)
        }
    };
    let auth_required = crate::auth::is_auth_required(&s);
    let viewer_scope =
        crate::server::compute_viewer_etag_scope(&s.cfg, &headers, auth.as_ref().map(|e| &e.0));
    let theme_req_key = crate::server::request_theme_cache_key(&headers);
    let (viewer_user, viewer_from_header) =
        crate::resolve_request_human_user_with_source(&s.cfg, &headers);
    let viewer_principal = crate::views_rpc::resolve_views_viewer_principal(
        &s.cfg,
        &headers,
        auth.as_ref().map(|e| &e.0),
    );
    let overlay = s.cfg.ui_asset_overlay();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let t_shell = std::time::Instant::now();
    let read_cache = Arc::clone(&s.read_cache);
    let rev_table = s.rev_hub.get_or_register(&store_id, &store_path);
    let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&s.cfg);
    let req_view_for_preloads = requested_view.clone();
    let store_id_for_cache = store_id.clone();
    let cfg_for_theme = s.cfg.clone();
    let headers_for_theme = headers.clone();
    let has_inm = headers.contains_key(header::IF_NONE_MATCH);
    let mut etag_key = ShellEtagCacheKey {
        viewer_scope: viewer_scope.clone(),
        auth_required,
        instance_id: s.instance_id.clone(),
        base_path: s.cfg.base_path.clone(),
        hot_reload: s.cfg.hot_reload,
        rel_path: rel_path.clone(),
        raw_query: raw_query.clone(),
        theme_req_key: theme_req_key.clone(),
        viewer_user: viewer_user.clone(),
        viewer_from_header,
        promoted_sig: 0,
        settings_epoch: 0,
        logo_cfg_stamp: 0,
    };
    let prepared = blocking(move || {
        use std::hash::{Hash, Hasher};
        let t_assets = std::time::Instant::now();
        let cfg_stamp = crate::services::config_content_stamp(cfg_path.as_deref());
        let mut cfg_hasher = std::collections::hash_map::DefaultHasher::new();
        cfg_stamp.hash(&mut cfg_hasher);
        let cfg_stamp_hash = cfg_hasher.finish();
        let (shell_assets, assets_hit) =
            load_shell_assets_cached_with_hit(&overlay, &fp_scope, &cfg_stamp)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let assets_dur = t_assets.elapsed();
        let t_store = std::time::Instant::now();
        let (store_state, store_hit) = load_shell_store_state_cached_with_hit(
            &PluginAssetLookup {
                store: &store_handle,
                store_path: &store_path,
                read_cache: &read_cache,
                cfg_path: cfg_path.as_deref(),
                plugin_roots: &plugin_roots,
                builtin_roots: &builtin_roots,
                embedded_packs: &embedded_packs,
                overlay: &overlay,
            },
            &store_id_for_cache,
            &shell_assets,
            cfg_stamp_hash,
        );
        let mut promoted = Vec::new();
        let mut promoted_sig = 0u64;
        let mut etag_cacheable = true;
        let mut views_hit = true;
        if !viewer_principal.is_empty()
            && !store_state.disabled.iter().any(|d| d == "views")
            && store_state
                .bundles
                .iter()
                .any(|b| b.name == "views" && b.is_first_party())
        {
            if rev_table.is_in_memory_fresh(false, false) {
                let scope = crate::views_rpc::PromotedViewsCacheScope {
                    store_path: &store_path,
                    store_uid: &store_state.store_uid,
                    rev_table: &rev_table,
                    mvp_epoch: read_cache.mvp_plugins_epoch(),
                };
                let (pages, sig, hit) = crate::views_rpc::collect_promoted_view_pages_cached(
                    &store_handle,
                    &scope,
                    cfg_path.as_deref(),
                    &viewer_principal,
                );
                promoted = pages;
                promoted_sig = sig;
                views_hit = hit;
            } else {
                // Pending external WAL commit: run the single indexed promoted-page query directly
                // instead of blocking `GET /` on `reconcile_store_sync` (which acquires
                // `reconcile_gate` and scans silent tables), and never cache under a stale
                // `views_rev`. Empty results keep `promoted_sig = 0` so `etag_cache` still hits;
                // non-empty results bypass `etag_cache` to avoid colliding with `0`.
                promoted = crate::views_rpc::collect_promoted_view_pages(
                    &store_handle,
                    cfg_path.as_deref(),
                    &viewer_principal,
                );
                etag_cacheable = promoted.is_empty();
                views_hit = false;
            }
        }
        let store_dur = t_store.elapsed();
        let timing = ShellTiming {
            assets_dur,
            store_dur,
            cache_hit: assets_hit && store_hit && views_hit,
        };
        etag_key.promoted_sig = promoted_sig;
        etag_key.settings_epoch = read_cache.settings_epoch();
        etag_key.logo_cfg_stamp = compute_logo_cfg_stamp(&cfg_for_theme, cfg_path.as_deref());
        // Short-circuit matching conditional GET/HEAD before cloning bundles, parsing theme
        // config, serializing `#imp-mvp-plugins` JSON, or rendering HTML.
        if has_inm && etag_cacheable && shell_assets.manifest_renderable {
            if let Some(cached) = store_state
                .etag_cache
                .lock()
                .ok()
                .and_then(|g| g.get(&etag_key).cloned())
            {
                if crate::server::if_none_match_weak(&headers_for_theme, &cached.etag) {
                    return Ok::<_, ApiErr>(ShellPrepared::NotModified {
                        etag: cached.etag,
                        permissions_policy: cached.permissions_policy,
                        ui_build_id: shell_assets.fp.ui_build_id.clone(),
                        timing,
                    });
                }
            }
        }
        let promoted_bundles = if promoted.is_empty() {
            None
        } else {
            let mut cloned = store_state.bundles.clone();
            crate::mvp_pages::append_promoted_view_pages(&mut cloned, promoted);
            Some(cloned)
        };
        let effective_ui = overlay.effective_ui_dir();
        // Strictly restrict main-frame shell `boot.js` execution to `first-party` Ring 1 plugins (`G1`).
        let preloads = match promoted_bundles.as_deref() {
            Some(eff)
                if req_view_for_preloads
                    .as_deref()
                    .is_some_and(|v| v.starts_with("v_")) =>
            {
                let shell_idx = eff
                    .iter()
                    .position(|b| b.is_first_party() && b.boot_url.is_some());
                Arc::new(collect_mvp_modulepreloads_for_route(
                    effective_ui.as_deref(),
                    &shell_assets.manifest,
                    Some(&shell_assets.ui_esm),
                    shell_idx.and_then(|i| eff.get(i)),
                    eff,
                    req_view_for_preloads.as_deref(),
                    shell_assets.default_view.as_deref(),
                ))
            }
            _ => store_state.modulepreloads_for_route(
                effective_ui.as_deref(),
                req_view_for_preloads.as_deref(),
            ),
        };
        let mut ssr_theme =
            resolve_server_ui_theme(cfg_path.as_deref(), Some(&headers_for_theme), None);
        ssr_theme.apply_server_logo_config(&cfg_for_theme);
        Ok::<_, ApiErr>(ShellPrepared::Full(Box::new(ShellPreparedFull {
            shell_assets,
            cfg_stamp_hash,
            store_state,
            promoted_bundles,
            preloads,
            ssr_theme,
            etag_key,
            etag_cacheable,
            timing,
        })))
    })
    .await?;
    let full = match prepared {
        ShellPrepared::NotModified {
            etag,
            permissions_policy,
            ui_build_id,
            timing,
        } => {
            let etag_hdr = HeaderValue::from_str(&etag).map_err(|_| {
                ApiErr(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid shell ETag".into(),
                )
            })?;
            return Ok(build_shell_not_modified(
                etag_hdr,
                permissions_policy,
                &ui_build_id,
                &timing.header_value(t_shell.elapsed()),
            ));
        }
        ShellPrepared::Full(full) => *full,
    };
    let ShellPreparedFull {
        shell_assets,
        cfg_stamp_hash,
        store_state,
        promoted_bundles,
        preloads,
        ssr_theme,
        etag_key,
        etag_cacheable,
        timing,
    } = full;
    let manifest = &shell_assets.manifest;
    let fp = &shell_assets.fp;
    let ui_bundled = shell_assets.ui_bundled;
    let store_uid = store_state.store_uid.as_str();
    let schema_version = store_state.schema_version;
    let bundles = promoted_bundles
        .as_deref()
        .unwrap_or(store_state.bundles.as_slice());
    let disabled = store_state.disabled.as_slice();
    let attachment_sources = store_state.attachment_sources.as_slice();
    let shell_plugin = bundles
        .iter()
        .find(|b| b.is_first_party() && b.boot_url.is_some());
    let pp = if bundles
        .iter()
        .any(|b| b.is_first_party() && b.name == "speech2text")
        && !disabled.iter().any(|d| d == "speech2text")
    {
        PERMISSIONS_POLICY_MIC_SELF
    } else {
        PERMISSIONS_POLICY
    };
    let precache = MvpPluginsPrecache {
        ui_version: &fp.ui_build_id,
        asset_manifest_hash: &manifest.asset_manifest_hash,
        shell_url: crate::settings::prefix_base_path(&s.cfg.base_path, "/shell.html"),
        // Keep `GET /` compact and free of lazy `canvas_annotator` references; the full
        // `ui_assets` precache inventory is served on `GET /api/mvp/plugins` (`specs/offline.md`).
        ui_assets: None,
        auth_required,
        feedback_destination: shell_assets.feedback_destination,
    };
    let plugins_payload = serialize_mvp_plugins_json(
        bundles,
        disabled,
        attachment_sources,
        &viewer_user,
        &s.cfg.base_path,
        &precache,
    )
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("serialize mvp plugins: {e}")))?;
    let etag = compute_shell_weak_etag(&ShellEtagInputs {
        viewer_scope: &viewer_scope,
        auth_required,
        instance_id: &s.instance_id,
        base_path: &s.cfg.base_path,
        hot_reload: s.cfg.hot_reload,
        rel_path: &rel_path,
        raw_query: &raw_query,
        store_id: &store_id,
        store_uid,
        schema_version,
        cfg_stamp_hash,
        manifest_hash: &manifest.asset_manifest_hash,
        theme_bootstrap: &manifest.theme_bootstrap,
        ui_build_id: &fp.ui_build_id,
        css_build_id: &fp.css_build_id,
        ui_bundled,
        ui_esm_sig: &shell_assets.ui_esm.signature,
        theme_req_key: &theme_req_key,
        ssr_theme: &ssr_theme,
        viewer_user: &viewer_user,
        viewer_from_header,
        shell_boot_url: shell_plugin.and_then(|b| b.boot_url.as_deref()),
        enabled_plugins: bundles,
        preloads: &preloads,
        plugins_payload: &plugins_payload,
        permissions_policy: pp,
    });
    let etag_hdr = HeaderValue::from_str(&etag).map_err(|_| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid shell ETag".into(),
        )
    })?;
    if etag_cacheable && shell_assets.manifest_renderable {
        if let Ok(mut guard) = store_state.etag_cache.lock() {
            if guard.len() >= MAX_SHELL_ETAG_CACHE_ENTRIES && !guard.contains_key(&etag_key) {
                guard.clear();
            }
            guard.insert(
                etag_key,
                CachedShellEtag {
                    etag: etag.clone(),
                    permissions_policy: pp,
                },
            );
        }
        if crate::server::if_none_match_weak(&headers, &etag) {
            return Ok(build_shell_not_modified(
                etag_hdr,
                pp,
                &fp.ui_build_id,
                &timing.header_value(t_shell.elapsed()),
            ));
        }
    }
    let nonce = CspNonce::generate().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csp = build_v2_shell_csp(&nonce);
    let html = render_shell_html(ShellRenderArgs {
        manifest,
        ui_build_id: &fp.ui_build_id,
        instance_id: &s.instance_id,
        schema_version,
        hot_reload: s.cfg.hot_reload,
        nonce: &nonce,
        shell_plugin,
        enabled_plugins: bundles,
        disabled_plugins: disabled,
        plugins_payload: &plugins_payload,
        modulepreloads: &preloads,
        ui_css_bundled: ui_bundled,
        ui_esm: Some(&shell_assets.ui_esm),
        ssr_theme: &ssr_theme,
        viewer_user: &viewer_user,
        viewer_from_header,
        base_path: &s.cfg.base_path,
        requested_view: requested_view.as_deref(),
        configured_default_view: shell_assets.default_view.as_deref(),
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
        HeaderValue::from_static(SHELL_PRIVATE_REVALIDATE_CC),
    );
    h.insert(
        header::VARY,
        HeaderValue::from_static(crate::server::PRIVATE_API_VARY),
    );
    h.insert(
        HeaderName::from_static("accept-ch"),
        HeaderValue::from_static("Sec-CH-Prefers-Color-Scheme"),
    );
    h.insert(header::ETAG, etag_hdr);
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(pp),
    );
    set_header_if_valid(h, UI_BUILD_ID_HEADER, &fp.ui_build_id);
    set_header_if_valid(
        h,
        SERVER_TIMING_HEADER,
        &timing.header_value(t_shell.elapsed()),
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
    let t_shell = std::time::Instant::now();
    let overlay = s.cfg.ui_asset_overlay();
    let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&s.cfg);
    let cfg_for_logo = s.cfg.clone();
    let (shell_assets, assets_hit, logo_overrides) = blocking(move || {
        let cfg_stamp = crate::services::config_content_stamp(fp_scope.config_path.as_deref());
        let (assets, hit) = load_shell_assets_cached_with_hit(&overlay, &fp_scope, &cfg_stamp)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let logo = crate::logo::resolve_server_logo_overrides(&cfg_for_logo);
        Ok::<_, ApiErr>((assets, hit, logo))
    })
    .await?;
    let fp = &shell_assets.fp;
    let key = StaticShellCacheKey {
        instance_id: s.instance_id.clone(),
        base_path: s.cfg.base_path.clone(),
        hot_reload: s.cfg.hot_reload,
        logo_v: logo_overrides.resolve().cache_key(),
        favicon_v: logo_overrides
            .resolve_for_theme("terminal-one-dark", "dark", "normal")
            .cache_key(),
        logo_override_attrs: logo_overrides.html_data_attrs(),
    };
    let cached = shell_assets
        .static_shell_cache
        .lock()
        .ok()
        .and_then(|g| g.get(&key).cloned());
    let (rendered, html_hit) = if let Some(hit) = cached {
        (hit, true)
    } else {
        let (html, csp) = render_static_shell_html(StaticShellRenderArgs {
            manifest: &shell_assets.manifest,
            ui_build_id: &fp.ui_build_id,
            instance_id: &key.instance_id,
            ui_css_bundled: shell_assets.ui_bundled,
            ui_esm: Some(&shell_assets.ui_esm),
            base_path: &key.base_path,
            hot_reload: key.hot_reload,
            logo_v: &key.logo_v,
            favicon_v: &key.favicon_v,
            logo_override_attrs: &key.logo_override_attrs,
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
        let entry = Arc::new(CachedStaticShell {
            html: Bytes::from(html),
            csp: csp_hdr,
            etag,
        });
        if let Ok(mut guard) = shell_assets.static_shell_cache.lock() {
            if guard.len() >= MAX_STATIC_SHELL_CACHE_ENTRIES && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&entry));
        }
        (entry, false)
    };
    let timing_hdr = format!(
        "shell;dur={:.2}, cache;desc={}",
        dur_ms(t_shell.elapsed()),
        if assets_hit && html_hit { "hit" } else { "miss" },
    );
    const STATIC_SHELL_CC: &str = "public, max-age=0, must-revalidate";
    if if_none_match_hit(&headers, &rendered.etag) {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static(STATIC_SHELL_CC));
        set_header_if_valid(h, header::ETAG, &rendered.etag);
        set_header_if_valid(h, UI_BUILD_ID_HEADER, &fp.ui_build_id);
        set_header_if_valid(h, SERVER_TIMING_HEADER, &timing_hdr);
        return Ok(resp);
    }
    let html_len = rendered.html.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(rendered.html.clone())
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
    set_header_if_valid(h, header::ETAG, &rendered.etag);
    h.insert(header::CONTENT_SECURITY_POLICY, rendered.csp.clone());
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    set_header_if_valid(h, UI_BUILD_ID_HEADER, &fp.ui_build_id);
    set_header_if_valid(h, SERVER_TIMING_HEADER, &timing_hdr);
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
        for key in ordered_ui_css_keys(manifest, UiCssBundleKind::All) {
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

fn collect_mvp_plugins_watch_paths(
    overlay: &UiAssetOverlay,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
) -> Vec<PathBuf> {
    fn add_tree(out: &mut BTreeSet<PathBuf>, dir: &Path) {
        out.insert(dir.to_path_buf());
        let mut stack = vec![(dir.to_path_buf(), 0u8)];
        while let Some((cur, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&cur) else { continue };
            for p in rd.filter_map(|e| e.ok().map(|d| d.path())) {
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| matches!(n, "tests" | "node_modules" | "target") || n.starts_with('.'))
                {
                    continue;
                }
                let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
                if m.is_dir() && !m.file_type().is_symlink() && depth < 4 {
                    out.insert(p.clone());
                    stack.push((p, depth + 1));
                } else {
                    out.insert(p);
                }
            }
        }
    }
    fn add_plugin_dir(out: &mut BTreeSet<PathBuf>, pdir: &Path) {
        out.insert(pdir.to_path_buf());
        out.insert(pdir.join("plugin.toml"));
        for sub in ["assets", "ui"] {
            let s = pdir.join(sub);
            if std::fs::symlink_metadata(&s).is_ok() {
                add_tree(out, &s);
            }
        }
    }
    fn add_plugin_root(out: &mut BTreeSet<PathBuf>, root: &Path) {
        out.insert(root.to_path_buf());
        if root.join("plugin.toml").exists() {
            add_plugin_dir(out, root);
            return;
        }
        if let Ok(rd) = std::fs::read_dir(root) {
            for sub in rd.filter_map(|e| e.ok().map(|d| d.path())) {
                if std::fs::symlink_metadata(&sub).is_ok_and(|m| m.is_dir() || m.file_type().is_symlink()) {
                    add_plugin_dir(out, &sub);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    if let Some(ref r) = overlay.root {
        out.insert(r.clone());
        let ui = r.join("ui");
        if std::fs::symlink_metadata(&ui).is_ok() {
            add_tree(&mut out, &ui);
        }
        for sub in &overlay.plugin_subdirs {
            add_plugin_root(&mut out, &r.join(sub));
        }
    }
    if let Some(ref fe) = overlay.frontend_dir {
        for r in ui_roots_for_frontend_dir(fe) {
            add_tree(&mut out, &r);
        }
    }
    for r in plugin_roots.iter().chain(builtin_roots.iter()) {
        add_plugin_root(&mut out, r);
    }
    if let Ok(extra) = crate::load_plugin_roots(cfg_path) {
        for r in &extra {
            add_plugin_root(&mut out, r);
        }
    }
    out.into_iter().collect()
}

/// `GET /api/mvp/plugins` — authenticated domain-free inventory of enabled plugin UI bundles and
/// disabled plugin names so the MVP shell skips disabled plugins with zero 404 requests.
pub(crate) async fn handle_mvp_plugins(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
) -> Result<Response, ApiErr> {
    let active = s.active.borrow().clone();
    let cfg = s.cfg.clone();
    let read_cache = Arc::clone(&s.read_cache);
    let viewer_user = crate::resolve_request_human_user(&cfg, &headers);
    let viewer_principal = crate::views_rpc::resolve_views_viewer_principal(
        &cfg,
        &headers,
        auth.as_ref().map(|e| &e.0),
    );
    let viewer_scope =
        crate::server::compute_viewer_etag_scope(&cfg, &headers, auth.as_ref().map(|e| &e.0));
    let auth_required = crate::auth::is_auth_required(&s);
    let theme_key = crate::server::request_theme_cache_key(&headers);
    let cache_key = crate::services::MvpPluginsCacheKey {
        store_path: active.store_path.clone(),
        store_id: active.store_id.clone(),
        base_path: cfg.base_path.clone(),
        auth_required,
        viewer_user: format!("{viewer_user}\0{viewer_principal}"),
        theme_key,
        stack_env: std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok(),
        overlay_root: cfg.ui_assets_root.clone(),
    };
    let store_id = active.store_id.clone();
    let req_headers = headers.clone();
    let hit = blocking(move || {
        let cfg_stamp = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
        if let Some(hit) = read_cache.get_mvp_plugins_cached(&cache_key, &active.store, &cfg_stamp) {
            return Ok::<_, ApiErr>(hit);
        }
        let epoch = read_cache.mvp_plugins_epoch();
        let frontend_gen = read_cache.current_frontend_gen();
        let mut ssr_theme =
            resolve_server_ui_theme(cfg.config_path.as_deref(), Some(&req_headers), None);
        ssr_theme.apply_server_logo_config(&cfg);
        let overlay = cfg.ui_asset_overlay();
        let watched_paths = collect_mvp_plugins_watch_paths(
            &overlay,
            cfg.config_path.as_deref(),
            &cfg.plugin_roots,
            &cfg.builtin_plugin_roots,
        );
        let watched_stamp = crate::services::hash_plugin_registry_paths(&watched_paths);
        let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&cfg);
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
        let pre_plugins_stamp = crate::views_rpc::read_mvp_plugins_stamp(&active.store);
        let (mut enabled, disabled, attachment_sources) =
            discover_mvp_plugin_bundles(&PluginAssetLookup {
                store: &active.store,
                store_path: &active.store_path,
                read_cache: &read_cache,
                cfg_path: cfg.config_path.as_deref(),
                plugin_roots: &cfg.plugin_roots,
                builtin_roots: &cfg.builtin_plugin_roots,
                embedded_packs: &cfg.embedded_plugin_assets,
                overlay: &overlay,
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if !disabled.iter().any(|d| d == "views")
            && enabled.iter().any(|b| b.name == "views" && b.is_first_party())
        {
            let promoted = crate::views_rpc::collect_promoted_view_pages(
                &active.store,
                cfg.config_path.as_deref(),
                &viewer_principal,
            );
            crate::mvp_pages::append_promoted_view_pages(&mut enabled, promoted);
        }
        let effective_ui = overlay.effective_ui_dir();
        let ui_esm = load_ui_esm_pack_cached(
            effective_ui.as_deref(),
            overlay.root.is_some(),
            &manifest,
        );
        let feedback_destination =
            load_configured_feedback_destination(cfg.config_path.as_deref());
        let precache = MvpPluginsPrecache {
            ui_version: &fp.ui_build_id,
            asset_manifest_hash: &manifest.asset_manifest_hash,
            shell_url: crate::settings::prefix_base_path(&cfg.base_path, "/shell.html"),
            ui_assets: Some(collect_ui_precache_urls(
                &manifest,
                ui_bundled,
                Some(&ui_esm),
                &ssr_theme,
                &cfg.base_path,
            )),
            auth_required,
            feedback_destination,
        };
        let raw = Bytes::from(
            serialize_mvp_plugins_json(
                &enabled,
                &disabled,
                &attachment_sources,
                &viewer_user,
                &cfg.base_path,
                &precache,
            )
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .into_bytes(),
        );
        let gzip = gzip_bytes(&raw, flate2::Compression::fast());
        let payload = crate::flywheel_index::EncodedPayload { raw, gzip };
        let body_digest = crate::services::payload_sha256_hex(&payload.raw);
        let db_stamp = crate::services::db_file_stamp(&active.store_path);
        let store_uid = active.store.sync_meta().ok().map(|m| m.store_uid);
        let plugins_table_stamp = crate::views_rpc::read_mvp_plugins_stamp(&active.store);
        let hit = crate::services::CachedProjectionHit {
            payload: payload.clone(),
            store_uid: store_uid.clone().unwrap_or_default(),
            body_digest: body_digest.clone(),
        };
        if plugins_table_stamp == pre_plugins_stamp
            && crate::tasks_cache::TasksConfigStamp::capture(&cfg) == cfg_stamp
            && crate::services::hash_plugin_registry_paths(&watched_paths) == watched_stamp
        {
            read_cache.put_mvp_plugins_cached(
                epoch,
                cache_key,
                crate::services::MvpPluginsCacheSlot {
                    payload,
                    body_digest,
                    store_uid,
                    frontend_gen,
                    cfg_stamp,
                    db_stamp: std::sync::Mutex::new(db_stamp),
                    plugins_table_stamp,
                    watched_paths,
                    watched_stamp,
                    cached_at: std::time::Instant::now(),
                },
            );
        }
        Ok(hit)
    })
    .await?;
    let etag = crate::server::weak_content_etag(
        "plugins",
        &viewer_scope,
        &[&store_id, &hit.store_uid],
        hit.body_digest.as_bytes(),
    );
    Ok(crate::server::build_private_weak_etag_response(
        &method,
        &headers,
        etag,
        hit.payload.raw,
        hit.payload.gzip,
    ))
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
    let Some(mime) = strict_asset_mime(&logical_path)
        .or_else(|| is_synthetic_ui_sourcemap(&logical_path).then_some(SOURCEMAP_MIME))
    else {
        return asset_not_found();
    };

    let frame_excluded = crate::frame::is_frame_excluded_core_asset(&logical_path)
        || crate::esm_bundle::is_ui_esm_chunk_path(&logical_path)
        || logical_path
            .strip_suffix(".map")
            .is_some_and(crate::esm_bundle::is_ui_esm_chunk_path);
    let overlay = s.cfg.ui_asset_overlay();
    let resolved = if let Some(hit) = lookup_embedded_ui_asset_cached(&overlay, &sha16, &logical_path)
    {
        Some(hit)
    } else {
        match tokio::task::spawn_blocking(move || {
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
        }
    };
    let Some(asset) = resolved else {
        return asset_not_found();
    };

    if method == Method::OPTIONS {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NO_CONTENT;
        let h = resp.headers_mut();
        if frame_excluded {
            stamp_same_origin_corp_header(h);
            return resp;
        }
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
    if frame_excluded {
        stamp_same_origin_corp_header(h);
    } else {
        stamp_public_cors_headers(h);
    }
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
    let plugin = segs[0].clone();
    let sha16 = segs[1].clone();
    let rel_segs = segs[2..].to_vec();
    let Some(mime) = strict_asset_mime(rel_segs.last().map(String::as_str).unwrap_or(""))
        .or_else(|| is_synthetic_plugin_sourcemap(&rel_segs.join("/")).then_some(SOURCEMAP_MIME))
    else {
        return asset_not_found();
    };

    let t_asset = std::time::Instant::now();
    let Ok(resolved) = lookup_plugin_asset_checked(&s, plugin, sha16, rel_segs, false).await else {
        return asset_not_found();
    };
    let timing_hdr = if resolved.cache_hit {
        format!("asset;dur={:.2}, cache;desc=hit", dur_ms(t_asset.elapsed()))
    } else {
        format!(
            "store;dur={:.2}, asset;dur={:.2}, cache;desc=miss",
            dur_ms(resolved.store_dur),
            dur_ms(t_asset.elapsed()),
        )
    };

    let mut resp = build_cached_asset_response(
        &method,
        &headers,
        mime,
        IMMUTABLE_PRIVATE_CC,
        resolved.asset,
    );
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
    set_header_if_valid(h, SERVER_TIMING_HEADER, &timing_hdr);
    resp
}

#[derive(Debug)]
pub(crate) enum PluginAssetLookupError {
    NotFound,
    Forbidden(&'static str),
}

struct PluginAssetResolution {
    asset: CachedAsset,
    cache_hit: bool,
    store_dur: std::time::Duration,
}

/// Resolves a verified plugin asset for `<imp-frame>` minting/serving (`for_frame = true`),
/// distinguishing capability/trust denial (`Forbidden`) from missing assets (`NotFound`).
pub(crate) async fn lookup_plugin_asset_for_frame(
    s: &AppState,
    plugin: String,
    sha16: String,
    rel_segs: Vec<String>,
) -> Result<CachedAsset, PluginAssetLookupError> {
    lookup_plugin_asset_checked(s, plugin, sha16, rel_segs, true)
        .await
        .map(|r| r.asset)
}

async fn lookup_plugin_asset_checked(
    s: &AppState,
    plugin: String,
    sha16: String,
    rel_segs: Vec<String>,
    for_frame: bool,
) -> Result<PluginAssetResolution, PluginAssetLookupError> {
    let active = s.active.borrow().clone();
    let rev_table = s.rev_hub.get(&active.store_id);
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let read_cache = Arc::clone(&s.read_cache);
    let overlay = s.cfg.ui_asset_overlay();
    tokio::task::spawn_blocking(move || {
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
            rev_table.as_deref(),
            &plugin,
            &sha16,
            &rel_segs,
            for_frame,
        )
    })
    .await
    .unwrap_or(Err(PluginAssetLookupError::NotFound))
}

pub(crate) fn build_cached_asset_response(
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
        if let Some(sm) = asset.source_map.as_deref() {
            if let Ok(v) = HeaderValue::from_str(sm) {
                h.insert(HeaderName::from_static("sourcemap"), v);
            }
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

pub(crate) fn stamp_public_cors_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
}

fn stamp_same_origin_corp_header(headers: &mut HeaderMap) {
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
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
        stamp: FileMetaStamp,
        manifest: Arc<AssetManifest>,
    }
    static EMBEDDED_ARC: OnceLock<Arc<AssetManifest>> = OnceLock::new();
    static DISK_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDiskManifest>>> = OnceLock::new();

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
            let lock = DISK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if !is_racy_mtime(stamp) {
                if let Ok(guard) = lock.lock() {
                    if let Some(hit) = guard.get(&p) {
                        if hit.stamp == stamp {
                            return Ok(Arc::clone(&hit.manifest));
                        }
                    }
                }
            }
            let parsed = Arc::new(load_asset_manifest(Some(dir))?);
            if let Ok(mut guard) = lock.lock() {
                if guard.len() >= MAX_MANIFEST_DISK_CACHE_ENTRIES && !guard.contains_key(&p) {
                    guard.clear();
                }
                guard.insert(
                    p,
                    CachedDiskManifest {
                        stamp,
                        manifest: Arc::clone(&parsed),
                    },
                );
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

struct BoundedUiAssetCache {
    entries: HashMap<(String, String), CachedAsset>,
    order: VecDeque<(String, String)>,
    total_bytes: usize,
}

impl BoundedUiAssetCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn get(&mut self, manifest_hash: &str, logical_path: &str) -> Option<CachedAsset> {
        let key = (manifest_hash.to_string(), logical_path.to_string());
        let asset = self.entries.get(&key)?.clone();
        if self.order.back() != Some(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
        }
        Some(asset)
    }

    fn insert(&mut self, manifest_hash: String, logical_path: String, asset: CachedAsset) {
        let size = asset.approx_bytes();
        if size > MAX_UI_ASSET_CACHE_BYTES {
            return;
        }
        let key = (manifest_hash, logical_path);
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.approx_bytes());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_UI_ASSET_CACHE_ENTRIES
                || self.total_bytes.saturating_add(size) > MAX_UI_ASSET_CACHE_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.entries.insert(key.clone(), asset);
        self.order.push_back(key);
    }
}

fn ui_asset_cache() -> &'static Mutex<BoundedUiAssetCache> {
    static UI_CACHE: OnceLock<Mutex<BoundedUiAssetCache>> = OnceLock::new();
    UI_CACHE.get_or_init(|| Mutex::new(BoundedUiAssetCache::new()))
}

/// Pre-gzipped, deterministic coarse ESM chunk pack for a `ui/` asset manifest.
#[derive(Clone, Default)]
pub(crate) struct CachedUiEsmPack {
    chunks: BTreeMap<String, CachedAsset>,
    source_maps: BTreeMap<String, CachedAsset>,
    chunk_members: BTreeMap<String, Vec<String>>,
    chunk_imports: BTreeMap<String, Vec<String>>,
    module_map: BTreeMap<String, String>,
    entry_aliases: BTreeMap<String, String>,
    replaced_modules: BTreeSet<String>,
    signature: String,
    approx_bytes: usize,
    #[cfg(test)]
    fallbacks: Vec<crate::esm_bundle::BundleError>,
}

#[derive(Default)]
struct BoundedUiEsmPackCache {
    entries: HashMap<[u8; 32], Arc<CachedUiEsmPack>>,
    order: VecDeque<[u8; 32]>,
    total_bytes: usize,
}

impl BoundedUiEsmPackCache {
    fn get(&mut self, key: [u8; 32]) -> Option<Arc<CachedUiEsmPack>> {
        let hit = self.entries.get(&key).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
        Some(hit)
    }

    fn insert(&mut self, key: [u8; 32], pack: Arc<CachedUiEsmPack>) {
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        }
        if pack.approx_bytes > MAX_UI_ESM_PACK_CACHE_BYTES {
            return;
        }
        while (self.entries.len() >= MAX_UI_ESM_PACK_CACHE_ENTRIES
            || self.total_bytes.saturating_add(pack.approx_bytes) > MAX_UI_ESM_PACK_CACHE_BYTES)
            && !self.order.is_empty()
        {
            if let Some(evict) = self.order.pop_front() {
                if let Some(old) = self.entries.remove(&evict) {
                    self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
                }
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(pack.approx_bytes);
        self.entries.insert(key, pack);
        self.order.push_back(key);
    }
}

fn ui_esm_pack_cache() -> &'static Mutex<BoundedUiEsmPackCache> {
    static CACHE: OnceLock<Mutex<BoundedUiEsmPackCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedUiEsmPackCache::default()))
}

fn ui_manifest_js_digest(manifest: &AssetManifest) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(crate::esm_bundle::ESM_PACK_VERSION.as_bytes());
    h.update(b"\0");
    for (key, entry) in &manifest.assets {
        if key.ends_with(".js") || key.ends_with(".mjs") {
            h.update(key.as_bytes());
            h.update(b"\0");
            h.update(entry.sha256.as_bytes());
            h.update(b"\n");
        }
    }
    h.finalize().into()
}

fn seed_ui_asset_cache_with_esm(manifest_hash: &str, pack: &CachedUiEsmPack) {
    if pack.chunks.is_empty() {
        return;
    }
    if let Ok(mut guard) = ui_asset_cache().lock() {
        for (lp, asset) in &pack.chunks {
            guard.insert(manifest_hash.to_string(), lp.clone(), asset.clone());
        }
    }
}

fn load_ui_esm_pack_cached(
    frontend_dir: Option<&Path>,
    has_overlay_root: bool,
    manifest: &AssetManifest,
) -> Arc<CachedUiEsmPack> {
    let digest = ui_manifest_js_digest(manifest);
    let cached = ui_esm_pack_cache().lock().ok().and_then(|mut g| g.get(digest));
    if let Some(hit) = cached {
        let disk_clean = has_overlay_root
            || frontend_dir.is_none_or(|dir| {
                manifest
                    .assets
                    .keys()
                    .filter(|k| {
                        !k.starts_with("ui/gallery/") && (k.ends_with(".js") || k.ends_with(".mjs"))
                    })
                    .all(|k| ui_entry_matches_cached_hash(dir, manifest, k))
            });
        if disk_clean {
            seed_ui_asset_cache_with_esm(&manifest.asset_manifest_hash, &hit);
            return hit;
        }
    }

    let mut sources = BTreeMap::new();
    let mut existing_keys = BTreeSet::new();
    let mut complete = true;
    for key in manifest.assets.keys() {
        if !(key.ends_with(".js") || key.ends_with(".mjs")) {
            continue;
        }
        existing_keys.insert(key.clone());
        if key.starts_with("ui/gallery/") {
            continue;
        }
        match resolve_ui_manifest_entry_bytes(frontend_dir, manifest, key) {
            Ok(Some((_, bytes))) => {
                if let Ok(text) = String::from_utf8(bytes) {
                    sources.insert(key.clone(), text);
                }
            }
            _ => complete = false,
        }
    }
    let has_extra_css = !ordered_ui_css_keys(manifest, UiCssBundleKind::Extra).is_empty();
    let plan = crate::esm_bundle::pack_ui_chunks(
        &sources,
        &crate::esm_bundle::UiPackOptions {
            lazy_js: LAZY_UI_JS,
            extra_js: EXTRA_UI_JS,
            has_extra_css,
        },
        &existing_keys,
    );
    for err in &plan.fallbacks {
        eprintln!("[impromptu-ui] ui esm chunk fallback: {err}");
    }
    let mut chunks = BTreeMap::new();
    let mut source_maps = BTreeMap::new();
    let mut chunk_members = BTreeMap::new();
    let mut chunk_imports = BTreeMap::new();
    let mut approx_bytes = 0usize;
    for (lp, ch) in plan.chunks {
        let file_name = lp.rsplit('/').next().unwrap_or(&lp);
        let map_name = format!("{file_name}.map");
        let map_bytes = ch.source_map_bytes(file_name);
        let map_sha16 = sha256_hex(&map_bytes)[..16].to_string();
        let map_asset = CachedAsset::from_vec(map_sha16, SOURCEMAP_MIME, map_bytes);
        let asset = CachedAsset::from_vec_with_digest(
            ch.sha256,
            ch.sha16,
            "text/javascript; charset=utf-8",
            ch.bytes,
        )
        .with_source_map(map_name);
        approx_bytes = approx_bytes
            .saturating_add(asset.approx_bytes())
            .saturating_add(map_asset.approx_bytes());
        source_maps.insert(format!("{lp}.map"), map_asset);
        chunks.insert(lp.clone(), asset);
        chunk_members.insert(lp.clone(), ch.members);
        chunk_imports.insert(lp, ch.external_imports);
    }
    let pack = Arc::new(CachedUiEsmPack {
        chunks,
        source_maps,
        chunk_members,
        chunk_imports,
        module_map: plan.module_map,
        entry_aliases: plan.entry_aliases,
        replaced_modules: plan.replaced_modules,
        signature: plan.signature,
        approx_bytes,
        #[cfg(test)]
        fallbacks: plan.fallbacks,
    });
    if complete {
        if let Ok(mut guard) = ui_esm_pack_cache().lock() {
            guard.insert(digest, Arc::clone(&pack));
        }
        seed_ui_asset_cache_with_esm(&manifest.asset_manifest_hash, &pack);
    }
    pack
}

fn lookup_embedded_ui_asset_cached(
    overlay: &UiAssetOverlay,
    requested_sha16: &str,
    logical_path: &str,
) -> Option<CachedAsset> {
    if overlay.root.is_some() || overlay.frontend_dir.is_some() {
        return None;
    }
    let manifest = embedded_asset_manifest();
    if requested_sha16 != manifest.asset_manifest_hash {
        return None;
    }
    ui_asset_cache()
        .lock()
        .ok()
        .and_then(|mut g| g.get(requested_sha16, logical_path))
}

fn resolve_ui_asset_for_overlay(
    overlay: &UiAssetOverlay,
    requested_sha16: &str,
    logical_path: &str,
    mime: &'static str,
) -> Result<Option<CachedAsset>, String> {
    if overlay.root.is_some() && overlay.overlay_ui_dir_checked() == OverlayDir::Rejected {
        return Ok(None);
    }
    let manifest = load_asset_manifest_for_overlay(overlay)?;
    let effective_ui = overlay.effective_ui_dir();
    let frontend_dir = effective_ui.as_deref();
    // `<sha16>` in `/assets/<sha16>/ui/*` is the build's canonical `asset_manifest_hash`,
    // which commits to every entry's SHA-256 and keeps relative `./` imports and prefix
    // importmaps under one immutable prefix while per-file `entry.sha256` gates bytes.
    if requested_sha16 != manifest.asset_manifest_hash {
        return Ok(None);
    }
    let css_bundle_req = parse_ui_css_bundle_path(logical_path)
        .filter(|_| !manifest.assets.contains_key(logical_path));
    let esm_chunk_req: Option<(&str, bool)> = if manifest.assets.contains_key(logical_path) {
        None
    } else if crate::esm_bundle::is_ui_esm_chunk_path(logical_path) {
        Some((logical_path, false))
    } else {
        logical_path
            .strip_suffix(".map")
            .filter(|base| crate::esm_bundle::is_ui_esm_chunk_path(base))
            .map(|base| (base, true))
    };
    let cached = ui_asset_cache()
        .lock()
        .ok()
        .and_then(|mut guard| guard.get(&manifest.asset_manifest_hash, logical_path));
    if let Some(hit) = cached {
        // When `frontend_dir` is active without an overlay, re-verify outside the cache lock that
        // an un-rotated on-disk override was not tampered with in place (must 404, never stale).
        let disk_clean = frontend_dir.is_none_or(|dir| {
            if overlay.root.is_some() {
                return true;
            }
            if let Some((kind, _)) = css_bundle_req {
                return ordered_ui_css_keys(&manifest, kind)
                    .into_iter()
                    .all(|key| ui_entry_matches_cached_hash(dir, &manifest, key));
            }
            if let Some((chunk_lp, _)) = esm_chunk_req {
                let pack = load_ui_esm_pack_cached(Some(dir), false, &manifest);
                return pack.chunk_members.get(chunk_lp).is_some_and(|members| {
                    members
                        .iter()
                        .all(|key| ui_entry_matches_cached_hash(dir, &manifest, key))
                });
            }
            ui_entry_matches_cached_hash(dir, &manifest, logical_path)
        });
        if disk_clean {
            return Ok(Some(hit));
        }
    }

    let built = if let Some((kind, want_map)) = css_bundle_req {
        build_ui_css_bundle(frontend_dir, &manifest, kind)?
            .map(|(css, map)| if want_map { map } else { css })
    } else if let Some((_, want_map)) = esm_chunk_req {
        let pack = load_ui_esm_pack_cached(frontend_dir, overlay.root.is_some(), &manifest);
        if want_map {
            pack.source_maps.get(logical_path).cloned()
        } else {
            pack.chunks.get(logical_path).cloned()
        }
    } else if strict_asset_mime(logical_path).is_some() {
        resolve_ui_manifest_entry_bytes(frontend_dir, &manifest, logical_path)?
            .map(|(sha16, bytes)| CachedAsset::from_vec(sha16, mime, bytes))
    } else {
        None
    };

    if let Some(ref asset) = built {
        if let Ok(mut guard) = ui_asset_cache().lock() {
            guard.insert(
                manifest.asset_manifest_hash.clone(),
                logical_path.to_string(),
                asset.clone(),
            );
        }
    }
    Ok(built)
}

fn ui_entry_matches_cached_hash(
    frontend_dir: &Path,
    manifest: &AssetManifest,
    logical_path: &str,
) -> bool {
    let Some(entry) = manifest.assets.get(logical_path) else {
        return false;
    };
    let candidates = map_logical_ui_path_to_disk(logical_path);
    for ui_root in ui_roots_for_frontend_dir(frontend_dir) {
        for disk_segs in &candidates {
            let seg_refs: Vec<&str> = disk_segs.iter().map(String::as_str).collect();
            match stat_confined_file(&ui_root, &seg_refs, MAX_UI_ASSET_BYTES) {
                Ok(None) => continue,
                Ok(Some((path, stamp))) => {
                    return overlay_file_digest_cached(
                        &ui_root,
                        &seg_refs,
                        &path,
                        stamp,
                        &entry.sha256,
                    )
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.sha256 == entry.sha256);
                }
                Err(_) => return false,
            }
        }
    }
    embedded_asset_manifest()
        .assets
        .get(logical_path)
        .is_some_and(|e| e.sha256 == entry.sha256)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiCssBundleKind {
    Shell,
    Extra,
    All,
    NonLazy,
}

impl UiCssBundleKind {
    fn file_name(self) -> &'static str {
        match self {
            Self::Shell | Self::NonLazy => "bundle.css",
            Self::Extra => "components-extra.css",
            Self::All => "all.css",
        }
    }
}

fn parse_ui_css_bundle_path(logical_path: &str) -> Option<(UiCssBundleKind, bool)> {
    let (base, is_map) = match logical_path.strip_suffix(".map") {
        Some(b) => (b, true),
        None => (logical_path, false),
    };
    let kind = match base {
        UI_CSS_BUNDLE_LOGICAL => UiCssBundleKind::Shell,
        UI_CSS_EXTRA_LOGICAL => UiCssBundleKind::Extra,
        UI_CSS_ALL_LOGICAL => UiCssBundleKind::All,
        _ => return None,
    };
    Some((kind, is_map))
}

fn is_synthetic_ui_sourcemap(logical_path: &str) -> bool {
    parse_ui_css_bundle_path(logical_path).is_some_and(|(_, is_map)| is_map)
        || logical_path
            .strip_suffix(".map")
            .is_some_and(crate::esm_bundle::is_ui_esm_chunk_path)
}

fn is_synthetic_plugin_sourcemap(rel: &str) -> bool {
    let Some(base) = rel.strip_suffix(".map") else {
        return false;
    };
    base == PLUGIN_CSS_BUNDLE_REL
        || base == PLUGIN_CSS_BUNDLE_ALIAS_REL
        || base == PLUGIN_ENTRY_BUNDLE_ALIAS_REL
        || (base.starts_with("ui/dist/") && (base.ends_with(".js") || base.ends_with(".mjs")))
}

/// Returns `true` when the active plugin's eager `ui/dist/index.js` static-import
/// closure reaches `@imp/components-extra` (mirroring `collect_mvp_modulepreloads_for_route`
/// and `verifiers/perf_ratchet.sh` `closure_nodes`). Dynamically imported lazy chunks are
/// excluded so they do not force eager SSR `ui/components-extra.css` on cold routes; their
/// companion stylesheet is attached by `chunk-components-extra-*.js` on first import.
fn plugin_uses_extra_ui(bundle: &MvpPluginBundle) -> bool {
    if bundle.entry_url.is_none() {
        return false;
    }
    let Some(tree) = bundle.tree.as_deref() else {
        return false;
    };
    let pack = bundle.esm_pack.as_deref();
    let exists = |rel: &str| {
        tree.files.contains_key(rel) || pack.is_some_and(|p| p.chunks.contains_key(rel))
    };
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    let entry = "ui/dist/index.js".to_string();
    if exists(&entry) {
        seen.insert(entry.clone());
        queue.push_back(entry);
    }
    while let Some(rel) = queue.pop_front() {
        let Some(specs) = pack
            .and_then(|p| p.chunk_imports.get(&rel))
            .or_else(|| tree.module_imports.get(&rel))
        else {
            continue;
        };
        for spec in specs {
            if spec.starts_with("./") || spec.starts_with("../") {
                if let Some(mut resolved) = resolve_relative_posix(&rel, spec) {
                    if !resolved.ends_with(".js") && !resolved.ends_with(".mjs") {
                        resolved.push_str(".js");
                    }
                    if exists(&resolved) && seen.insert(resolved.clone()) {
                        queue.push_back(resolved);
                    }
                }
            } else if spec == "@imp/components-extra"
                || crate::esm_bundle::resolve_ui_specifier("", spec).is_some_and(|lp| {
                    !LAZY_UI_JS.contains(&lp.as_str()) && EXTRA_UI_JS.contains(&lp.as_str())
                })
            {
                return true;
            }
        }
    }
    false
}

fn is_css_ident_like(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%') || b >= 0x80
}

fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
}

fn css_drop_space(prev: u8, next: u8) -> bool {
    // Preserve `--x: ;` (single-space custom property value) and `var(--x, )`.
    if prev == b':' && matches!(next, b';' | b'}' | b')') {
        return false;
    }
    if prev == b',' && next == b')' {
        return false;
    }
    // Never strip around `+`/`-` (required by `calc()`/`min()`/`max()`/`clamp()`),
    // before `:` (`div :hover`), before `(` (`and (`), or after `)` (`:not(.a) .b`).
    matches!(prev, b'{' | b'}' | b';' | b',' | b'>' | b'~' | b':' | b'(')
        || matches!(next, b'{' | b'}' | b';' | b',' | b'>' | b'~' | b')')
}

/// Appends a single UTF-8 CSS sheet minified onto one line (preserving strings, `url(...)`,
/// `calc()` operator spacing, selector descendant whitespace, and `--x: ;`), recording
/// deterministic Source Map v3 segments at the start of each non-empty source line.
fn append_minified_css_chunk(
    out: &mut Vec<u8>,
    bytes: &[u8],
    src_idx: usize,
    gen_line: &mut usize,
    segments: &mut Vec<crate::esm_bundle::SourceMapSegment>,
) {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let Ok(src) = std::str::from_utf8(body) else {
        return;
    };
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
        *gen_line += 1;
    }
    let start_len = out.len();
    let raw = src.as_bytes();
    let n = raw.len();
    let mut i = 0usize;
    let mut src_line = 0usize;
    let mut src_col = 0usize;
    let mut gen_col = 0usize;
    let mut pending_ws = false;
    let mut last_mapped_src_line: Option<usize> = None;

    let step_src = |ch: char, sl: &mut usize, sc: &mut usize| {
        if ch == '\n' {
            *sl += 1;
            *sc = 0;
        } else {
            *sc += ch.len_utf16();
        }
    };
    let push_char = |out: &mut Vec<u8>, ch: char, gl: &mut usize, gc: &mut usize| {
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        if ch == '\n' {
            *gl += 1;
            *gc = 0;
        } else {
            *gc += ch.len_utf16();
        }
    };

    while i < n {
        let b = raw[i];
        if is_css_ws(b) {
            pending_ws = true;
            step_src(b as char, &mut src_line, &mut src_col);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < n && raw[i + 1] == b'*' {
            let prev_ident = out.len() > start_len && out.last().is_some_and(|&p| is_css_ident_like(p));
            src_col += 2;
            i += 2;
            while i < n {
                if raw[i] == b'*' && i + 1 < n && raw[i + 1] == b'/' {
                    src_col += 2;
                    i += 2;
                    break;
                }
                let ch = src[i..].chars().next().unwrap_or('\0');
                step_src(ch, &mut src_line, &mut src_col);
                i += ch.len_utf8();
            }
            if prev_ident && i < n && is_css_ident_like(raw[i]) {
                pending_ws = true;
            }
            continue;
        }
        if pending_ws {
            if out.len() > start_len && out.last().is_some_and(|&prev| !css_drop_space(prev, b)) {
                out.push(b' ');
                gen_col += 1;
            }
            pending_ws = false;
        }
        if b == b'}' && out.len() > start_len && out.last() == Some(&b';') {
            out.pop();
            gen_col = gen_col.saturating_sub(1);
        }
        if last_mapped_src_line != Some(src_line) {
            segments.push(crate::esm_bundle::SourceMapSegment {
                gen_line: *gen_line,
                gen_col,
                src_idx,
                src_line,
                src_col,
            });
            last_mapped_src_line = Some(src_line);
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            push_char(out, quote as char, gen_line, &mut gen_col);
            src_col += 1;
            i += 1;
            while i < n {
                let ch = src[i..].chars().next().unwrap_or('\0');
                push_char(out, ch, gen_line, &mut gen_col);
                step_src(ch, &mut src_line, &mut src_col);
                i += ch.len_utf8();
                if ch == '\\' && i < n {
                    let esc = src[i..].chars().next().unwrap_or('\0');
                    push_char(out, esc, gen_line, &mut gen_col);
                    step_src(esc, &mut src_line, &mut src_col);
                    i += esc.len_utf8();
                } else if ch as u32 == quote as u32 {
                    break;
                }
            }
            continue;
        }
        if b == b'\\' {
            push_char(out, '\\', gen_line, &mut gen_col);
            src_col += 1;
            i += 1;
            if i < n {
                let esc = src[i..].chars().next().unwrap_or('\0');
                push_char(out, esc, gen_line, &mut gen_col);
                step_src(esc, &mut src_line, &mut src_col);
                i += esc.len_utf8();
            }
            continue;
        }
        // Preserve unquoted `url(...)` payloads verbatim (quoted ones fall through above).
        if i + 4 <= n
            && raw[i..i + 4].eq_ignore_ascii_case(b"url(")
            && !(out.len() > start_len && out.last().is_some_and(|&p| is_css_ident_like(p)))
        {
            let mut j = i + 4;
            while j < n && is_css_ws(raw[j]) {
                j += 1;
            }
            if j < n && raw[j] != b'"' && raw[j] != b'\'' {
                while i < n {
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    push_char(out, ch, gen_line, &mut gen_col);
                    step_src(ch, &mut src_line, &mut src_col);
                    i += ch.len_utf8();
                    if ch == '\\' && i < n {
                        let esc = src[i..].chars().next().unwrap_or('\0');
                        push_char(out, esc, gen_line, &mut gen_col);
                        step_src(esc, &mut src_line, &mut src_col);
                        i += esc.len_utf8();
                    } else if ch == ')' {
                        break;
                    }
                }
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        push_char(out, ch, gen_line, &mut gen_col);
        step_src(ch, &mut src_line, &mut src_col);
        i += ch.len_utf8();
    }
    if out.len() > start_len && !out.ends_with(b"\n") {
        out.push(b'\n');
        *gen_line += 1;
    }
}

fn finalize_css_bundle(
    file_name: &str,
    combined: Vec<u8>,
    sources: &[String],
    segments: &[crate::esm_bundle::SourceMapSegment],
) -> (CachedAsset, CachedAsset) {
    let map_name = format!("{file_name}.map");
    let mappings = crate::esm_bundle::encode_sourcemap_mappings(segments);
    let map_bytes = crate::esm_bundle::render_sourcemap_v3(file_name, sources, &mappings);
    let map_sha16 = sha256_hex(&map_bytes)[..16].to_string();
    let map_asset = CachedAsset::from_vec(map_sha16, SOURCEMAP_MIME, map_bytes);
    let sha16 = sha256_hex(&combined)[..16].to_string();
    let css_asset = CachedAsset::from_vec(sha16, "text/css; charset=utf-8", combined)
        .with_source_map(map_name);
    (css_asset, map_asset)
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

fn ordered_ui_css_keys(manifest: &AssetManifest, kind: UiCssBundleKind) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::with_capacity(manifest.assets.len());
    if !manifest.assets.contains_key("ui/theme.css") {
        return keys;
    }
    if kind != UiCssBundleKind::Extra {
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
    }
    for key in manifest.assets.keys() {
        if !(key.starts_with("ui/components/") && key.ends_with(".css")) {
            continue;
        }
        let k = key.as_str();
        let include = match kind {
            UiCssBundleKind::Shell => !LAZY_UI_CSS.contains(&k) && !EXTRA_UI_CSS.contains(&k),
            UiCssBundleKind::Extra => EXTRA_UI_CSS.contains(&k),
            UiCssBundleKind::All => true,
            UiCssBundleKind::NonLazy => !LAZY_UI_CSS.contains(&k),
        };
        if include {
            keys.push(k);
        }
    }
    keys
}

/// Builds the exact cascade-ordered, minified domain-free UI stylesheet bundle and its
/// deterministic v3 source map.
fn build_ui_css_bundle(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    kind: UiCssBundleKind,
) -> Result<Option<(CachedAsset, CachedAsset)>, String> {
    let ordered_keys = ordered_ui_css_keys(manifest, kind);
    if ordered_keys.is_empty() {
        return Ok(None);
    }
    // When building `ui/bundle.css`, also verify every `EXTRA_UI_CSS` entry is bundle-safe so
    // `ui/components-extra.css` can never 404 while `data-imp-ui-bundle="1"` is active.
    if kind == UiCssBundleKind::Shell {
        for key in ordered_ui_css_keys(manifest, UiCssBundleKind::Extra) {
            let Some((_, bytes)) = resolve_ui_manifest_entry_bytes(frontend_dir, manifest, key)?
            else {
                return Ok(None);
            };
            if !css_chunk_is_bundle_safe(&bytes) {
                return Ok(None);
            }
        }
    }
    let mut combined = Vec::with_capacity(256 * 1024);
    let mut sources = Vec::with_capacity(ordered_keys.len());
    let mut segments = Vec::new();
    let mut gen_line = 0usize;
    for (src_idx, key) in ordered_keys.into_iter().enumerate() {
        let Some((_, bytes)) = resolve_ui_manifest_entry_bytes(frontend_dir, manifest, key)? else {
            return Ok(None);
        };
        if !css_chunk_is_bundle_safe(&bytes) {
            return Ok(None);
        }
        let rel = key.strip_prefix("ui/").unwrap_or(key);
        sources.push(format!("./{rel}"));
        append_minified_css_chunk(&mut combined, &bytes, src_idx, &mut gen_line, &mut segments);
    }
    Ok(Some(finalize_css_bundle(
        kind.file_name(),
        combined,
        &sources,
        &segments,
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

struct CachedPluginEsmPack {
    packed_sha16: String,
    chunks: BTreeMap<String, CachedAsset>,
    source_maps: BTreeMap<String, CachedAsset>,
    chunk_imports: BTreeMap<String, Vec<String>>,
    inlined: BTreeSet<String>,
}

struct CachedPluginTree {
    tree_sha16: String,
    keys: Vec<String>,
    files: HashMap<String, CachedAsset>,
    style_bundle: Option<CachedAsset>,
    style_bundle_map: Option<CachedAsset>,
    module_imports: HashMap<String, Vec<String>>,
    esm_pack: OnceLock<Option<Arc<CachedPluginEsmPack>>>,
}

impl CachedPluginTree {
    fn primary_entry_rel(&self) -> Option<&'static str> {
        if self.files.contains_key("ui/dist/boot.js") {
            Some("ui/dist/boot.js")
        } else if self.files.contains_key("ui/dist/index.js") {
            Some("ui/dist/index.js")
        } else {
            None
        }
    }

    fn get_asset(&self, rel: &str) -> Option<CachedAsset> {
        if let Some(hit) = self.files.get(rel) {
            return Some(hit.clone());
        }
        if rel == PLUGIN_CSS_BUNDLE_REL {
            return self.style_bundle.clone();
        }
        if rel == PLUGIN_CSS_BUNDLE_ALIAS_REL {
            return self
                .style_bundle
                .clone()
                .map(|a| a.with_source_map("style.bundle.css.map"));
        }
        None
    }

    /// Lazily packs a first-party plugin's eager `ui/dist/` ESM closure once per
    /// immutable tree snapshot. Never invoked for Ring 2/3 or user asset trees.
    fn first_party_esm_pack(&self) -> Option<Arc<CachedPluginEsmPack>> {
        self.esm_pack
            .get_or_init(|| {
                let mut dist_js = BTreeMap::new();
                for k in &self.keys {
                    if k.starts_with("ui/dist/") && (k.ends_with(".js") || k.ends_with(".mjs")) {
                        let asset = self.files.get(k)?;
                        let src = std::str::from_utf8(&asset.raw).ok()?;
                        dist_js.insert(k.clone(), src);
                    }
                }
                let plan = match crate::esm_bundle::pack_plugin_chunks(&self.tree_sha16, &dist_js) {
                    Ok(Some(plan)) => plan,
                    Ok(None) => return None,
                    Err(err) => {
                        eprintln!("[impromptu-ui] plugin esm chunk fallback: {err}");
                        return None;
                    }
                };
                let mut chunks = BTreeMap::new();
                let mut source_maps = BTreeMap::new();
                let mut chunk_imports = BTreeMap::new();
                for (rel, ch) in plan.chunks {
                    let file_name = rel.rsplit('/').next().unwrap_or(&rel);
                    let map_name = format!("{file_name}.map");
                    let map_bytes = ch.source_map_bytes(file_name);
                    let map_sha16 = sha256_hex(&map_bytes)[..16].to_string();
                    source_maps.insert(
                        format!("{rel}.map"),
                        CachedAsset::from_vec(map_sha16, SOURCEMAP_MIME, map_bytes),
                    );
                    chunks.insert(
                        rel.clone(),
                        CachedAsset::from_vec_with_digest(
                            ch.sha256,
                            ch.sha16,
                            "text/javascript; charset=utf-8",
                            ch.bytes,
                        )
                        .with_source_map(map_name),
                    );
                    chunk_imports.insert(rel, ch.external_imports);
                }
                Some(Arc::new(CachedPluginEsmPack {
                    packed_sha16: plan.packed_sha16,
                    chunks,
                    source_maps,
                    chunk_imports,
                    inlined: plan.inlined,
                }))
            })
            .clone()
    }

    fn matches_sha16(&self, requested_sha16: &str, is_first_party: bool) -> bool {
        if self.tree_sha16 == requested_sha16 {
            return true;
        }
        is_first_party
            && self
                .first_party_esm_pack()
                .is_some_and(|p| p.packed_sha16 == requested_sha16)
    }

    fn get_asset_for_sha(
        &self,
        requested_sha16: &str,
        rel: &str,
        is_first_party: bool,
        for_frame: bool,
    ) -> Option<CachedAsset> {
        let pack = if self.tree_sha16 == requested_sha16 {
            None
        } else {
            if !is_first_party {
                return None;
            }
            let p = self.first_party_esm_pack()?;
            if p.packed_sha16 != requested_sha16 {
                return None;
            }
            Some(p)
        };
        if !for_frame {
            if rel == "ui/bundle.css.map"
                || (rel == "ui/style.bundle.css.map"
                    && !self.files.contains_key(PLUGIN_CSS_BUNDLE_ALIAS_REL))
            {
                return self.style_bundle_map.clone();
            }
            if let Some(ref p) = pack {
                if let Some(chunk) = p.chunks.get(rel) {
                    return Some(chunk.clone());
                }
                if let Some(map) = p.source_maps.get(rel) {
                    return Some(map.clone());
                }
            }
            if is_first_party
                && rel == PLUGIN_ENTRY_BUNDLE_ALIAS_REL
                && !self.files.contains_key(rel)
            {
                let primary = self.primary_entry_rel()?;
                let entry = pack
                    .as_ref()
                    .and_then(|p| p.chunks.get(primary))
                    .or_else(|| self.files.get(primary))?
                    .clone();
                return Some(entry.with_source_map("entry.bundle.js.map"));
            }
            if is_first_party
                && rel == "ui/dist/entry.bundle.js.map"
                && !self.files.contains_key(PLUGIN_ENTRY_BUNDLE_ALIAS_REL)
            {
                let primary = self.primary_entry_rel()?;
                if let Some(map) = pack
                    .as_ref()
                    .and_then(|p| p.source_maps.get(&format!("{primary}.map")))
                {
                    return Some(map.clone());
                }
                let src_name = primary.rsplit('/').next().unwrap_or(primary);
                let map_bytes = crate::esm_bundle::render_sourcemap_v3(
                    "entry.bundle.js",
                    &[format!("./{src_name}")],
                    "AAAA",
                );
                let map_sha16 = sha256_hex(&map_bytes)[..16].to_string();
                return Some(CachedAsset::from_vec(map_sha16, SOURCEMAP_MIME, map_bytes));
            }
        }
        let mut asset = self.get_asset(rel)?;
        if for_frame {
            asset.source_map = None;
        }
        Some(asset)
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

/// Domain-free descriptor for an enabled plugin contributing a v2 UI bundle or Stage-A blocks
/// under canonical `/`.
#[derive(Clone)]
pub(crate) struct MvpPluginBundle {
    pub name: String,
    pub tree_sha16: String,
    provenance: mvp_blocks::PluginProvenance,
    pub boot_url: Option<String>,
    pub entry_url: Option<String>,
    pub layout_url: Option<String>,
    pub style_urls: Vec<String>,
    pub style_bundle_url: Option<String>,
    pub omnibox: MvpPluginOmniboxManifest,
    pub layouts: Vec<MvpPluginLayoutDecl>,
    pub pages: Vec<crate::mvp_pages::MvpPluginPageDecl>,
    pub blocks: Vec<BlockKindDecl>,
    pub shortcuts: Vec<crate::mvp_shortcuts::MvpPluginShortcutDecl>,
    tree: Option<Arc<CachedPluginTree>>,
    esm_pack: Option<Arc<CachedPluginEsmPack>>,
}

impl MvpPluginBundle {
    pub(crate) const fn is_first_party(&self) -> bool {
        self.provenance.is_first_party()
    }

    pub(crate) const fn trust_ring(&self) -> impromptu_services::blocks::TrustRing {
        self.provenance.ring
    }

    pub(crate) const fn browser_trust(&self) -> impromptu_services::blocks::BrowserTrust {
        self.provenance.trust
    }

    pub(crate) const fn is_tainted(&self) -> bool {
        self.provenance.tainted
    }

    pub(crate) const fn widgets_granted(&self) -> bool {
        self.provenance.widgets_granted
    }

    pub(crate) fn read_tree_asset_utf8(&self, rel: &str, max_bytes: usize) -> Option<String> {
        let asset = self.tree.as_deref()?.get_asset(rel)?;
        if asset.raw.len() > max_bytes {
            return None;
        }
        std::str::from_utf8(&asset.raw).ok().map(str::to_string)
    }

    pub(crate) fn has_tree_key(&self, rel: &str) -> bool {
        self.tree
            .as_deref()
            .is_some_and(|t| t.keys.binary_search_by(|k| k.as_str().cmp(rel)).is_ok())
    }

    pub(crate) fn view_json_tree_keys(&self) -> Vec<String> {
        let Some(t) = self.tree.as_deref() else {
            return Vec::new();
        };
        t.keys
            .iter()
            .filter(|k| {
                k.strip_prefix("ui/views/")
                    .is_some_and(|rest| !rest.contains('/') && rest.ends_with(".view.json"))
            })
            .cloned()
            .collect()
    }
}

/// Strict manifest-declared declarative View entry (`[[ui.views]]` in `plugin.toml`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestUiViewDecl {
    pub id: String,
    pub spec_ref: String,
    #[serde(default)]
    pub paradigm: Option<String>,
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub surfaces: Vec<String>,
    #[serde(default)]
    pub default_size_slot: Option<String>,
}

fn parse_manifest_ui_views(plugin: &str, raw_toml: &str) -> Vec<ManifestUiViewDecl> {
    #[derive(Default, Deserialize)]
    struct UiViewsOnly {
        #[serde(default)]
        views: Vec<serde_json::Value>,
    }
    #[derive(Default, Deserialize)]
    struct RootViewsOnly {
        #[serde(default)]
        ui: UiViewsOnly,
    }
    let Ok(root) = impromptu_core::config::parse_toml_str::<RootViewsOnly>(raw_toml) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in root.ui.views.into_iter().take(MAX_DISCOVERED_VIEW_FILES).enumerate() {
        match serde_json::from_value::<ManifestUiViewDecl>(item) {
            Ok(decl) => out.push(decl),
            Err(e) => eprintln!(
                "[impromptu-ui] warning: skipping invalid [[ui.views]][{idx}] in plugin '{plugin}': {e}"
            ),
        }
    }
    out
}

/// Discovered prebuilt view carrier for an enabled plugin (wraps its cached `MvpPluginBundle` plus
/// any confined `widgets/*.view.json`, `[[ui.views]]`, and inline `mode = "spec"` `[[widgets]]`).
#[derive(Clone)]
pub(crate) struct DiscoveredPluginViewsSource {
    pub bundle: MvpPluginBundle,
    pub extra_view_files: Vec<(String, String)>,
    pub inline_spec_widgets: Vec<impromptu_core::plugin::WidgetDecl>,
    pub legacy_widget_kinds: BTreeSet<String>,
    pub declared_views: Vec<ManifestUiViewDecl>,
}

const MAX_DISCOVERED_VIEW_FILES: usize = 64;

fn collect_tree_widget_view_specs(tree: &CachedPluginTree, label: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for k in &tree.keys {
        if !k
            .strip_prefix("widgets/")
            .is_some_and(|rest| !rest.contains('/') && rest.ends_with(".view.json"))
        {
            continue;
        }
        if out.len() >= MAX_DISCOVERED_VIEW_FILES {
            break;
        }
        if let Some(asset) = tree.get_asset(k) {
            if asset.raw.len() > crate::surface_verify::MAX_VIEW_SPEC_BYTES {
                eprintln!(
                    "[impromptu-ui] warning: skipping '{k}' in {label}: {} B exceeds {} B limit",
                    asset.raw.len(),
                    crate::surface_verify::MAX_VIEW_SPEC_BYTES
                );
                continue;
            }
            match std::str::from_utf8(&asset.raw) {
                Ok(s) => out.push((k.clone(), s.to_string())),
                Err(_) => eprintln!("[impromptu-ui] warning: skipping '{k}' in {label}: invalid UTF-8"),
            }
        }
    }
    out
}

fn load_cached_plugin_widgets_views(plugin_dir: &Path, plugin: &str) -> Vec<(String, String)> {
    const WIDGETS_SUBDIR: &[(&str, bool)] = &[("widgets", true)];
    static DISK_PLUGIN_WIDGETS: OnceLock<DiskPluginTreeCache> = OnceLock::new();
    let Some(tree) = load_cached_asset_tree_disk(&DISK_PLUGIN_WIDGETS, plugin_dir, WIDGETS_SUBDIR)
    else {
        return Vec::new();
    };
    collect_tree_widget_view_specs(&tree, plugin)
}

fn collect_embedded_widget_view_specs(pack: &EmbeddedPluginAssetPack) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = pack
        .assets
        .iter()
        .filter(|(rel, bytes)| {
            rel.strip_prefix("widgets/")
                .is_some_and(|r| !r.contains('/') && is_clean_segment(r) && r.ends_with(".view.json"))
                && bytes.len() <= crate::surface_verify::MAX_VIEW_SPEC_BYTES
        })
        .filter_map(|(rel, bytes)| {
            std::str::from_utf8(bytes).ok().map(|s| ((*rel).to_string(), s.to_string()))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.truncate(MAX_DISCOVERED_VIEW_FILES);
    out
}

fn extract_legacy_widget_meta(
    plugin: &str,
    widgets: Vec<impromptu_core::plugin::WidgetDecl>,
    widgets_granted: bool,
) -> (Vec<impromptu_core::plugin::WidgetDecl>, BTreeSet<String>) {
    if !widgets_granted || widgets.is_empty() {
        return (Vec::new(), BTreeSet::new());
    }
    let prefix = impromptu_services::blocks::plugin_block_prefix(plugin);
    let mut kinds = BTreeSet::new();
    let mut inline = Vec::new();
    for w in widgets {
        let rk = w.kind.trim();
        if !rk.is_empty() {
            let full = if rk.contains('.') {
                rk.to_string()
            } else {
                format!("{prefix}.{}", rk.to_ascii_lowercase())
            };
            kinds.insert(full);
        }
        if w.infer_mode() == impromptu_core::plugin::WidgetMode::Spec
            && w.entry.as_deref().is_none_or(|s| s.trim().is_empty())
            && w.spec.is_some()
        {
            inline.push(w);
        }
    }
    (inline, kinds)
}

fn empty_view_only_bundle(
    name: String,
    provenance: mvp_blocks::PluginProvenance,
    tree: Option<Arc<CachedPluginTree>>,
) -> MvpPluginBundle {
    let tree_sha16 = tree
        .as_deref()
        .map_or_else(|| mvp_blocks::manifest_sha16(&name), |t| t.tree_sha16.clone());
    MvpPluginBundle {
        name,
        tree_sha16,
        provenance,
        boot_url: None,
        entry_url: None,
        layout_url: None,
        style_urls: Vec::new(),
        style_bundle_url: None,
        omnibox: MvpPluginOmniboxManifest::default(),
        layouts: Vec::new(),
        pages: Vec::new(),
        blocks: Vec::new(),
        shortcuts: Vec::new(),
        tree,
        esm_pack: None,
    }
}

/// Loads stamp-cached direct `widgets/<slug>.view.json` files under `ui_dir` (ignoring `.trash/`,
/// `exports/`, subdirectories, dotfiles, symlinks, and files `> 32 KiB`).
pub(crate) fn load_cached_user_widget_view_specs(ui_dir: &Path) -> (String, Vec<(String, String)>) {
    let Some(tree) = load_cached_user_tree_disk(ui_dir) else {
        return (String::new(), Vec::new());
    };
    let out = collect_tree_widget_view_specs(&tree, "ui_dir");
    (tree.tree_sha16.clone(), out)
}

/// Discovers enabled, provenance-filtered plugin bundles plus prebuilt-view-only plugins (cached
/// by `read_cache`, manifest stamps, and `CachedPluginTree` — zero per-request directory walk).
pub(crate) fn discover_enabled_plugin_bundles_for_views(
    store: &impromptu_store::Store,
    store_path: &Path,
    read_cache: &crate::services::UiReadCache,
    cfg: &crate::ServerConfig,
    overlay: &UiAssetOverlay,
) -> Result<Vec<DiscoveredPluginViewsSource>, String> {
    let lookup = PluginAssetLookup {
        store,
        store_path,
        read_cache,
        cfg_path: cfg.config_path.as_deref(),
        plugin_roots: &cfg.plugin_roots,
        builtin_roots: &cfg.builtin_plugin_roots,
        embedded_packs: &cfg.embedded_plugin_assets,
        overlay,
    };
    let (bundles, _, _) = discover_mvp_plugin_bundles(&lookup)?;
    let reg = lookup.registry()?;
    let cfg_snap = mvp_blocks::ConfigPolicySnapshot::load(lookup.cfg_path)?;
    let verify_ctx = mvp_blocks::DiskVerifyContext {
        builtin_roots: lookup.builtin_roots,
        cfg_path: lookup.cfg_path,
        store_path: lookup.store_path,
        disabled: &reg.disabled,
        cfg_snap: &cfg_snap,
    };
    struct DiskViewMeta {
        dir: PathBuf,
        prov: mvp_blocks::PluginProvenance,
        inline: Vec<impromptu_core::plugin::WidgetDecl>,
        legacy_kinds: BTreeSet<String>,
        declared_views: Vec<ManifestUiViewDecl>,
    }
    let mut dirs_by_name: HashMap<String, DiskViewMeta> = HashMap::new();
    let mut overlay_rejected = BTreeSet::new();
    for rec in &reg.records {
        let name = rec.record.name.as_str();
        if !rec.record.enabled
            || rec.record.removed
            || reg.disabled.contains(name)
            || rec.record.path.is_empty()
            || dirs_by_name.contains_key(name)
            || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let has_emb = lookup.embedded_packs.iter().any(|p| p.plugin == name);
        let Some(pdir) = record_plugin_dir(&rec.record.path) else {
            continue;
        };
        let eff_dir = if overlay.root.is_some() {
            match overlay.overlay_plugin_dir_checked(name) {
                OverlayDir::Rejected => {
                    overlay_rejected.insert(name.to_string());
                    continue;
                }
                OverlayDir::Present(ov_dir) => ov_dir,
                OverlayDir::Absent => {
                    if mvp_blocks::should_isolate_embedded_from_disk(
                        true,
                        has_emb,
                        name,
                        Some(&pdir),
                        lookup.cfg_path,
                        lookup.store_path,
                        &cfg_snap,
                    ) {
                        continue;
                    }
                    pdir.clone()
                }
            }
        } else {
            pdir.clone()
        };
        if let Some(v) =
            mvp_blocks::verify_disk_plugin_dir(&pdir, name, &rec.record.source, has_emb, &verify_ctx)
        {
            let (inline, legacy_kinds) =
                extract_legacy_widget_meta(name, v.spec.widgets, v.provenance.widgets_granted);
            let declared_views = parse_manifest_ui_views(name, &v.raw_toml);
            dirs_by_name.insert(
                name.to_string(),
                DiskViewMeta { dir: eff_dir, prov: v.provenance, inline, legacy_kinds, declared_views },
            );
        }
    }
    let emb_declared_views = |pack: &EmbeddedPluginAssetPack| {
        mvp_blocks::embedded_pack_raw_toml(pack)
            .map(|raw| parse_manifest_ui_views(pack.plugin, raw))
            .unwrap_or_default()
    };
    let emb_widget_meta = |pack: &EmbeddedPluginAssetPack, granted: bool| {
        if !granted {
            return (Vec::new(), BTreeSet::new());
        }
        let widgets = mvp_blocks::embedded_pack_raw_toml(pack)
            .and_then(|raw| {
                impromptu_core::plugin::parse_plugin_manifest_str(
                    pack.plugin,
                    Path::new(""),
                    raw,
                    None,
                )
                .ok()
            })
            .map(|(s, _)| s.widgets)
            .unwrap_or_default();
        extract_legacy_widget_meta(pack.plugin, widgets, granted)
    };
    let mut seen = BTreeSet::new();
    let mut out: Vec<DiscoveredPluginViewsSource> = Vec::with_capacity(bundles.len());
    for bundle in bundles {
        seen.insert(bundle.name.clone());
        let allowed = bundle.is_first_party() || bundle.widgets_granted();
        let (extra_view_files, inline_spec_widgets, legacy_widget_kinds, declared_views) =
            if let Some(dm) = dirs_by_name.get(&bundle.name) {
                let files = if allowed {
                    load_cached_plugin_widgets_views(&dm.dir, &bundle.name)
                } else {
                    Vec::new()
                };
                let (inl, lk) = if bundle.widgets_granted() {
                    (dm.inline.clone(), dm.legacy_kinds.clone())
                } else {
                    (Vec::new(), BTreeSet::new())
                };
                let dv = if allowed { dm.declared_views.clone() } else { Vec::new() };
                (files, inl, lk, dv)
            } else if let Some(pack) = lookup.embedded_packs.iter().find(|p| p.plugin == bundle.name)
            {
                let files = if !allowed {
                    Vec::new()
                } else if let OverlayDir::Present(ov_dir) =
                    overlay.overlay_plugin_dir_checked(&bundle.name)
                {
                    load_cached_plugin_widgets_views(&ov_dir, &bundle.name)
                } else {
                    collect_embedded_widget_view_specs(pack)
                };
                let (inl, lk) = emb_widget_meta(pack, bundle.widgets_granted());
                let dv = if allowed { emb_declared_views(pack) } else { Vec::new() };
                (files, inl, lk, dv)
            } else {
                (Vec::new(), Vec::new(), BTreeSet::new(), Vec::new())
            };
        out.push(DiscoveredPluginViewsSource {
            bundle,
            extra_view_files,
            inline_spec_widgets,
            legacy_widget_kinds,
            declared_views,
        });
    }
    let tree_has_ui_views = |tree: Option<&CachedPluginTree>| {
        tree.is_some_and(|t| {
            t.keys.iter().any(|k| {
                k.strip_prefix("ui/views/")
                    .is_some_and(|r| !r.contains('/') && r.ends_with(".view.json"))
            })
        })
    };
    // Also surface enabled plugins that ship only `ui/views/*.view.json`, `widgets/*.view.json`,
    // or inline `mode = "spec"` `[[widgets]]` without a main-frame JS entry or `[[ui.pages]]`.
    for (name, dm) in dirs_by_name {
        if seen.contains(&name) || (!dm.prov.is_first_party() && !dm.prov.widgets_granted) {
            continue;
        }
        let tree = load_cached_plugin_tree_disk(&dm.dir);
        let extra_view_files = load_cached_plugin_widgets_views(&dm.dir, &name);
        if !tree_has_ui_views(tree.as_deref())
            && extra_view_files.is_empty()
            && dm.inline.is_empty()
            && dm.declared_views.is_empty()
        {
            continue;
        }
        seen.insert(name.clone());
        out.push(DiscoveredPluginViewsSource {
            bundle: empty_view_only_bundle(name, dm.prov, tree),
            extra_view_files,
            inline_spec_widgets: dm.inline,
            legacy_widget_kinds: dm.legacy_kinds,
            declared_views: dm.declared_views,
        });
    }
    for pack in lookup.embedded_packs {
        let name = pack.plugin;
        if seen.contains(name)
            || overlay_rejected.contains(name)
            || reg.disabled.contains(name)
            || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let fb_toml = fallback_manifest_for_embedded_pack(pack, &reg.records, &verify_ctx);
        let prov = mvp_blocks::derive_embedded_provenance(pack, fb_toml.as_deref(), &cfg_snap);
        if !prov.is_first_party() && !prov.widgets_granted {
            continue;
        }
        let (tree, extra_view_files) = match overlay.overlay_plugin_dir_checked(name) {
            OverlayDir::Rejected => continue,
            OverlayDir::Present(ov_dir) => (
                load_cached_plugin_tree_disk(&ov_dir),
                load_cached_plugin_widgets_views(&ov_dir, name),
            ),
            OverlayDir::Absent => (
                load_cached_plugin_tree_embedded(pack),
                collect_embedded_widget_view_specs(pack),
            ),
        };
        let (inline_spec_widgets, legacy_widget_kinds) = emb_widget_meta(pack, prov.widgets_granted);
        let declared_views = emb_declared_views(pack);
        if !tree_has_ui_views(tree.as_deref())
            && extra_view_files.is_empty()
            && inline_spec_widgets.is_empty()
            && declared_views.is_empty()
        {
            continue;
        }
        out.push(DiscoveredPluginViewsSource {
            bundle: empty_view_only_bundle(name.to_string(), prov, tree),
            extra_view_files,
            inline_spec_widgets,
            legacy_widget_kinds,
            declared_views,
        });
    }
    out.sort_by(|a, b| a.bundle.name.cmp(&b.bundle.name));
    Ok(out)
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

const PLUGIN_TREE_SUBDIRS: &[(&str, bool)] = &[("assets", false), ("ui", true)];
const USER_TREE_SUBDIRS: &[(&str, bool)] = &[("widgets", true), ("components", true)];

/// Computes the deterministic 16-hex SHA-256 content tree hash over all confined, servable files
/// under `<plugin_dir>/assets/`, enabling multi-file plugin bundles (`/plugin-assets/<plugin>/<sha16>/*`)
/// to resolve relative `./` ESM and CSS imports under a single immutable `<sha16>` prefix.
pub fn compute_plugin_assets_hash(plugin_dir: &Path) -> Option<String> {
    load_cached_plugin_tree_disk(plugin_dir).map(|tree| tree.tree_sha16.clone())
}

/// Computes the deterministic 16-hex SHA-256 content tree hash over all confined, servable files
/// under `<ui_dir>/{widgets,components}` for `/user-assets/<sha16>/<cap>/*` bundles.
pub fn compute_user_assets_hash(ui_dir: &Path) -> Option<String> {
    load_cached_user_tree_disk(ui_dir).map(|tree| tree.tree_sha16.clone())
}

/// Resolves a symlink-free, confined user widget asset under `<ui_dir>/{widgets,components}`
/// matching `requested_sha16`.
pub(crate) fn resolve_user_asset_cached(
    ui_dir: &Path,
    requested_sha16: &str,
    rel_segs: &[String],
) -> Option<CachedAsset> {
    let tree = load_cached_user_tree_disk(ui_dir)?;
    if tree.tree_sha16 != requested_sha16 {
        return None;
    }
    tree.get_asset(&rel_segs.join("/"))
}

/// Computes a fast non-symlink metadata fingerprint over `subdirs` of `plugin_dir` so repeated
/// immutable asset requests hit the pre-hashed/pre-gzipped cache without re-reading every file,
/// while any on-disk edit, rename, addition, deletion, or symlink swap invalidates immediately.
fn stat_asset_tree_fingerprint(
    plugin_dir: &Path,
    subdirs: &[(&str, bool)],
) -> Option<(String, bool)> {
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return None;
    }
    let mut entries_meta: BTreeMap<String, (u64, u128, u64)> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for &(subdir, prefix_with_subdir) in subdirs {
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
    let mut any_racy = false;
    for (rel, stamp) in &entries_meta {
        if is_racy_mtime(*stamp) {
            any_racy = true;
        }
        let (len, mtime_ns, ino) = *stamp;
        h.update(format!("{rel}\0{len}\0{mtime_ns}\0{ino}\n").as_bytes());
    }
    Some((hex::encode(h.finalize()), any_racy))
}

type DiskPluginTreeCache = Mutex<HashMap<PathBuf, (String, Arc<CachedPluginTree>)>>;
type EmbeddedPluginTreeCache = Mutex<HashMap<(usize, usize), Arc<CachedPluginTree>>>;

fn load_cached_plugin_tree_disk(plugin_dir: &Path) -> Option<Arc<CachedPluginTree>> {
    static DISK_PLUGINS: OnceLock<DiskPluginTreeCache> = OnceLock::new();
    load_cached_asset_tree_disk(&DISK_PLUGINS, plugin_dir, PLUGIN_TREE_SUBDIRS)
}

fn load_cached_user_tree_disk(ui_dir: &Path) -> Option<Arc<CachedPluginTree>> {
    static DISK_USER_ASSETS: OnceLock<DiskPluginTreeCache> = OnceLock::new();
    load_cached_asset_tree_disk(&DISK_USER_ASSETS, ui_dir, USER_TREE_SUBDIRS)
}

fn load_cached_asset_tree_disk(
    cache: &'static OnceLock<DiskPluginTreeCache>,
    plugin_dir: &Path,
    subdirs: &[(&str, bool)],
) -> Option<Arc<CachedPluginTree>> {
    let (fp, any_racy) = stat_asset_tree_fingerprint(plugin_dir, subdirs)?;
    let lock = cache.get_or_init(|| Mutex::new(HashMap::new()));
    if !any_racy {
        if let Ok(guard) = lock.lock() {
            if let Some((cached_fp, tree)) = guard.get(plugin_dir) {
                if *cached_fp == fp {
                    return Some(Arc::clone(tree));
                }
            }
        }
    }
    let built = Arc::new(build_asset_tree_disk(plugin_dir, subdirs)?);
    if !any_racy {
        if let Ok(mut guard) = lock.lock() {
            if guard.len() >= MAX_CACHED_PLUGIN_DIRS && !guard.contains_key(plugin_dir) {
                guard.clear();
            }
            guard.insert(plugin_dir.to_path_buf(), (fp, Arc::clone(&built)));
        }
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
fn build_asset_tree_disk(plugin_dir: &Path, subdirs: &[(&str, bool)]) -> Option<CachedPluginTree> {
    if !std::fs::symlink_metadata(plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return None;
    }
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for &(subdir, prefix_with_subdir) in subdirs {
        walk_plugin_subdir(
            plugin_dir,
            subdir,
            prefix_with_subdir,
            &mut raw_files,
            &mut total_bytes,
        )?;
    }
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
    let (style_bundle, style_bundle_map) = if !style_keys.is_empty()
        && !files.contains_key(PLUGIN_CSS_BUNDLE_REL)
        && style_keys.iter().all(|k| {
            files
                .get(*k)
                .is_some_and(|a| css_chunk_is_bundle_safe(&a.raw))
        }) {
        let mut combined = Vec::new();
        let mut sources = Vec::with_capacity(style_keys.len());
        let mut segments = Vec::new();
        let mut gen_line = 0usize;
        for k in &style_keys {
            if let Some(a) = files.get(*k) {
                let src_idx = sources.len();
                let rel = k.strip_prefix("ui/").unwrap_or(k);
                sources.push(format!("./{rel}"));
                append_minified_css_chunk(
                    &mut combined,
                    &a.raw,
                    src_idx,
                    &mut gen_line,
                    &mut segments,
                );
            }
        }
        let (css, map) = finalize_css_bundle("bundle.css", combined, &sources, &segments);
        (Some(css), Some(map))
    } else {
        (None, None)
    };
    let digest = hasher.finalize();
    Some(CachedPluginTree {
        tree_sha16: hex::encode(&digest[..8]),
        keys,
        files,
        style_bundle,
        style_bundle_map,
        module_imports,
        esm_pack: OnceLock::new(),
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

/// Resolves the enabled plugin index owning the active route's `[[ui.pages]]` page (matching an
/// explicit `?view=` primary page ID or alias ID first, otherwise `plugins.workbench.default_view`
/// when configured and active, otherwise the top-ranked enabled page by
/// `(default_priority, nav_order, page.id, plugin.name)`), returning `Some(idx)` strictly when the
/// resolved page belongs to a first-party (`ring1a` / `ring1b`) module plugin with an `entry_url`.
fn resolve_active_route_preload_plugin(
    enabled_plugins: &[MvpPluginBundle],
    requested_view: Option<&str>,
    configured_default_view: Option<&str>,
) -> Option<usize> {
    let find_by_view = |view_id: &str| -> Option<(usize, &crate::mvp_pages::MvpPluginPageDecl)> {
        if let Some(primary) = enabled_plugins.iter().enumerate().find_map(|(idx, b)| {
            b.pages
                .iter()
                .find(|p| p.id == view_id)
                .map(|p| (idx, p))
        }) {
            return Some(primary);
        }
        enabled_plugins.iter().enumerate().find_map(|(idx, b)| {
            b.pages
                .iter()
                .find(|p| p.aliases.iter().any(|a| a.id == view_id))
                .map(|p| (idx, p))
        })
    };

    let matched = requested_view
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .and_then(find_by_view)
        .or_else(|| {
            configured_default_view
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .and_then(find_by_view)
        })
        .or_else(|| {
            enabled_plugins
                .iter()
                .enumerate()
                .flat_map(|(idx, b)| b.pages.iter().map(move |p| (idx, b, p)))
                .min_by(|(_, ba, pa), (_, bb, pb)| {
                    let sec = |b: &MvpPluginBundle, p: &crate::mvp_pages::MvpPluginPageDecl| {
                        b.name == "workbench" && p.id != "settings"
                    };
                    (
                        sec(ba, pa),
                        pa.default_priority,
                        pa.nav_order,
                        pa.id.as_str(),
                        ba.name.as_str(),
                    )
                        .cmp(&(
                            sec(bb, pb),
                            pb.default_priority,
                            pb.nav_order,
                            pb.id.as_str(),
                            bb.name.as_str(),
                        ))
                })
                .map(|(idx, _, p)| (idx, p))
        })?;

    let (idx, page) = matched;
    let bundle = enabled_plugins.get(idx)?;
    (bundle.is_first_party()
        && page.mode == crate::mvp_pages::MvpPageMode::Module
        && bundle.entry_url.is_some())
    .then_some(idx)
}

/// Computes the deterministic breadth-first `<link rel="modulepreload">` closure across the MVP
/// shell critical path plus the requested route's active first-party `[[ui.pages]]` plugin.
/// Sibling plugins, disabled/omitted plugins, non-first-party Ring 2/3 plugins, frame pages, and
/// lazy dynamic `import()` chunks are excluded.
fn collect_mvp_modulepreloads_for_route(
    frontend_dir: Option<&Path>,
    manifest: &AssetManifest,
    ui_esm: Option<&CachedUiEsmPack>,
    shell_plugin: Option<&MvpPluginBundle>,
    enabled_plugins: &[MvpPluginBundle],
    requested_view: Option<&str>,
    configured_default_view: Option<&str>,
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

    let mut enqueue = |q: &mut VecDeque<ModNode>, mut node: ModNode| {
        if let ModNode::Ui(ref mut lp) = node {
            if LAZY_UI_JS.contains(&lp.as_str()) {
                return;
            }
            if let Some(mapped) = ui_esm.and_then(|p| p.module_map.get(lp.as_str())) {
                *lp = mapped.clone();
            }
            let exists = manifest.assets.contains_key(lp.as_str())
                || ui_esm.is_some_and(|p| p.chunks.contains_key(lp.as_str()));
            if !exists {
                return;
            }
        }
        if let ModNode::Plugin(idx, ref rel) = node {
            let Some(bundle) = enabled_plugins.get(idx) else {
                return;
            };
            let Some(tree) = bundle.tree.as_ref() else {
                return;
            };
            let exists = tree.files.contains_key(rel)
                || bundle
                    .esm_pack
                    .as_deref()
                    .is_some_and(|p| p.chunks.contains_key(rel));
            if !exists {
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

    let mut seeds: Vec<ModNode> = Vec::with_capacity(2);
    if let Some(sh) = shell_plugin.filter(|b| b.is_first_party()) {
        if let Some(&idx) = plugin_index.get(sh.name.as_str()) {
            if sh.boot_url.is_some() {
                seeds.push(ModNode::Plugin(idx, "ui/dist/boot.js".into()));
            }
        }
    } else {
        seeds.push(ModNode::Ui("ui/boot.js".into()));
    }
    let shell_name = shell_plugin
        .filter(|b| b.is_first_party())
        .map(|b| b.name.as_str());
    if let Some(active_idx) = resolve_active_route_preload_plugin(
        enabled_plugins,
        requested_view,
        configured_default_view,
    ) {
        let b = &enabled_plugins[active_idx];
        if b.is_first_party() && Some(b.name.as_str()) != shell_name && b.entry_url.is_some() {
            seeds.push(ModNode::Plugin(active_idx, "ui/dist/index.js".into()));
        }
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

    // Drain the shell entry's full static import closure (core, components-shell, theme chunks)
    // before enqueuing the active-route plugin entry so the active plugin cannot head-of-line
    // block shell-critical chunks on early connection slots.
    for seed in seeds {
        enqueue(&mut queue, seed);
        while let Some(node) = queue.pop_front() {
            match node {
                ModNode::Ui(lp) => {
                    let ui_specs = ui_esm
                        .and_then(|p| p.chunk_imports.get(&lp).cloned())
                        .unwrap_or_else(|| collect_ui_module_imports(frontend_dir, manifest, &lp));
                    for spec in ui_specs {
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
                    let bundle = &enabled_plugins[idx];
                    let specs = bundle
                        .esm_pack
                        .as_deref()
                        .and_then(|p| p.chunk_imports.get(&rel))
                        .or_else(|| bundle.tree.as_ref().and_then(|t| t.module_imports.get(&rel)))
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
    #[serde(default)]
    pages: Vec<serde_json::Value>,
    #[serde(default)]
    shortcuts: Option<serde_json::Value>,
    #[serde(default)]
    commands: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
struct TomlPluginMeta {
    #[cfg(test)]
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    layouts: Vec<TomlPluginLayout>,
    #[serde(default)]
    ui: TomlPluginUi,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ParsedMvpPluginTomlMeta {
    omnibox: MvpPluginOmniboxManifest,
    layouts: Vec<MvpPluginLayoutDecl>,
    pages: Vec<crate::mvp_pages::MvpPluginPageDecl>,
    shortcuts: Vec<crate::mvp_shortcuts::MvpPluginShortcutDecl>,
    command_doors: BTreeMap<String, crate::mvp_shortcuts::ShortcutDoor>,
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

fn build_omnibox_and_layouts(
    omnibox_raw: TomlPluginUiOmnibox,
    root_layouts: Vec<TomlPluginLayout>,
    ui_layouts: Vec<TomlPluginLayout>,
) -> (MvpPluginOmniboxManifest, Vec<MvpPluginLayoutDecl>) {
    let omnibox = MvpPluginOmniboxManifest {
        enabled: omnibox_raw.enabled,
        node_tags: clean_str_vec(omnibox_raw.node_tags),
        exclude_tags: clean_str_vec(omnibox_raw.exclude_tags),
        exclude_tag_prefixes: clean_str_vec(omnibox_raw.exclude_tag_prefixes),
    };
    let mut layouts = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for item in root_layouts.into_iter().chain(ui_layouts) {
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
    (omnibox, layouts)
}

#[cfg(test)]
fn parse_mvp_plugin_toml_meta_checked(
    plugin: &str,
    raw_toml: &str,
) -> Result<ParsedMvpPluginTomlMeta, String> {
    let parsed: TomlPluginMeta = impromptu_core::config::parse_toml_str(raw_toml)?;
    if let Some(ref declared) = clean_opt_str(parsed.name) {
        if declared != plugin {
            return Err(format!(
                "manifest name '{declared}' does not match expected plugin '{plugin}'"
            ));
        }
    }
    let (omnibox, layouts) =
        build_omnibox_and_layouts(parsed.ui.omnibox, parsed.layouts, parsed.ui.layouts);
    let pages = crate::mvp_pages::parse_plugin_pages_checked(plugin, parsed.ui.pages)?;
    let mut command_doors =
        crate::mvp_shortcuts::extract_ui_command_doors(parsed.ui.commands.as_ref());
    let shortcuts = match parsed.ui.shortcuts {
        None => Vec::new(),
        Some(serde_json::Value::Array(arr)) => {
            crate::mvp_shortcuts::parse_plugin_shortcuts_checked(plugin, arr, &command_doors)?
        }
        Some(_) => return Err("[[ui.shortcuts]] must be an array of tables".into()),
    };
    for sc in &shortcuts {
        if let Some(door) = sc.door {
            crate::mvp_shortcuts::record_strictest_door(&mut command_doors, &sc.command, door);
        }
    }
    Ok(ParsedMvpPluginTomlMeta {
        omnibox,
        layouts,
        pages,
        shortcuts,
        command_doors,
    })
}

fn parse_mvp_plugin_toml_meta_logged(
    plugin: &str,
    source: &str,
    raw_toml: &str,
) -> ParsedMvpPluginTomlMeta {
    let parsed: TomlPluginMeta = match impromptu_core::config::parse_toml_str(raw_toml) {
        Ok(p) => p,
        Err(err) => {
            eprintln!(
                "[impromptu-ui] warning: ignoring malformed [ui.omnibox]/[[ui.layouts]]/[[ui.pages]]/[[ui.shortcuts]] metadata in {source}: {err}"
            );
            return ParsedMvpPluginTomlMeta::default();
        }
    };
    let (omnibox, layouts) =
        build_omnibox_and_layouts(parsed.ui.omnibox, parsed.layouts, parsed.ui.layouts);
    let mut warnings = Vec::new();
    let pages =
        crate::mvp_pages::parse_plugin_pages_isolated(plugin, source, parsed.ui.pages, &mut warnings);
    let mut command_doors =
        crate::mvp_shortcuts::extract_ui_command_doors(parsed.ui.commands.as_ref());
    let shortcuts = crate::mvp_shortcuts::parse_plugin_shortcuts_isolated(
        plugin,
        source,
        parsed.ui.shortcuts,
        &command_doors,
        &mut warnings,
    );
    for sc in &shortcuts {
        if let Some(door) = sc.door {
            crate::mvp_shortcuts::record_strictest_door(&mut command_doors, &sc.command, door);
        }
    }
    for w in warnings {
        eprintln!("{w}");
    }
    ParsedMvpPluginTomlMeta {
        omnibox,
        layouts,
        pages,
        shortcuts,
        command_doors,
    }
}

fn bundle_from_resolved(
    name: &str,
    tree: Option<Arc<CachedPluginTree>>,
    fallback_raw_toml: Option<&str>,
    provenance: mvp_blocks::PluginProvenance,
    meta: mvp_blocks::MvpPluginManifestMeta,
) -> Option<MvpPluginBundle> {
    let first_party = provenance.is_first_party();
    let declarative_only =
        provenance.tainted || provenance.ring == impromptu_services::blocks::TrustRing::Ring3b;
    if first_party {
        let Some(tree) = tree else {
            if declarative_only || meta.shortcuts.is_empty() {
                return None;
            }
            return Some(MvpPluginBundle {
                name: name.to_string(),
                tree_sha16: mvp_blocks::manifest_sha16(fallback_raw_toml.unwrap_or(name)),
                provenance,
                boot_url: None,
                entry_url: None,
                layout_url: None,
                style_urls: Vec::new(),
                style_bundle_url: None,
                omnibox: meta.omnibox,
                layouts: meta.layouts,
                pages: Vec::new(),
                blocks: meta.blocks,
                shortcuts: meta.shortcuts,
                tree: None,
                esm_pack: None,
            });
        };
        let esm_pack = tree.first_party_esm_pack();
        let active_sha16 = esm_pack
            .as_deref()
            .map_or(tree.tree_sha16.as_str(), |p| p.packed_sha16.as_str())
            .to_string();
        let base = format!("/plugin-assets/{name}/{active_sha16}");
        let has = |k: &str| tree.keys.binary_search_by(|p| p.as_str().cmp(k)).is_ok();
        // Strictly publish v2 `ui/dist/{boot,index}.js` bundles, verified `ui/dist/<rel>.{js,mjs}`
        // frame pages, or explicit Stage-A `[[ui.blocks]]` for Ring 1 `first-party` plugins; never
        // expose legacy v1 `assets/dist/index.js` entrypoints.
        let boot_url = has("ui/dist/boot.js").then(|| format!("{base}/ui/dist/boot.js"));
        let entry_url = has("ui/dist/index.js").then(|| format!("{base}/ui/dist/index.js"));
        let mut bind_warnings = Vec::new();
        let mut pages = crate::mvp_pages::bind_pages_to_tree(
            name,
            &active_sha16,
            entry_url.is_some(),
            &tree.keys,
            meta.pages,
            &mut bind_warnings,
        );
        crate::mvp_pages::stamp_page_aux_provenance(&mut pages, &meta.blocks, true, false);
        verify_declarative_page_aux_specs(
            name,
            provenance,
            &tree,
            true,
            false,
            &mut pages,
            &mut bind_warnings,
        );
        let shortcuts = crate::mvp_shortcuts::filter_shortcuts_for_provenance(
            &crate::mvp_shortcuts::ShortcutProvenance {
                plugin: name,
                source: "plugin.toml",
                first_party: true,
                widgets_granted: provenance.widgets_granted,
                declarative_only,
                pages: &pages,
                blocks: &meta.blocks,
            },
            meta.shortcuts,
            &mut bind_warnings,
        );
        for w in bind_warnings {
            eprintln!("{w}");
        }
        let has_frame_pages = pages
            .iter()
            .any(|p| p.mode == crate::mvp_pages::MvpPageMode::Frame && p.frame_url.is_some());
        if boot_url.is_none()
            && entry_url.is_none()
            && !has_frame_pages
            && meta.blocks.is_empty()
            && shortcuts.is_empty()
        {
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
        return Some(MvpPluginBundle {
            name: name.to_string(),
            tree_sha16: active_sha16,
            provenance,
            boot_url,
            entry_url,
            layout_url,
            style_urls,
            style_bundle_url,
            omnibox: meta.omnibox,
            layouts: meta.layouts,
            pages,
            blocks: meta.blocks,
            shortcuts,
            tree: Some(tree),
            esm_pack,
        });
    }

    // Fail-closed G1 (`specs/blocks.md`, `OD-5(A)`): non-1P plugins (`ring2`, `ring3a`,
    // `ring3b`) NEVER receive `boot_url`, `entry_url`, `layout_url`, main-frame `style_urls` /
    // `style_bundle_url`, `layouts`, or `mode = "module"` pages (`ring3b` also strips `mode = "frame"`
    // pages), and are published strictly when effective `Capability::Widgets` is granted AND at
    // least one Stage-A `BlockKindDecl` or verified `mode = "frame"` page survives.
    if !provenance.allows_sandboxed_ui() {
        return None;
    }
    let mut page_warnings = Vec::new();
    let allowed_pages = crate::mvp_pages::filter_pages_for_provenance(
        name,
        "plugin.toml",
        meta.pages,
        false,
        provenance.widgets_granted,
        declarative_only,
        &mut page_warnings,
    );
    let mut pages = match (tree.as_deref(), allowed_pages.is_empty()) {
        (Some(t), false) => crate::mvp_pages::bind_pages_to_tree(
            name,
            &t.tree_sha16,
            false,
            &t.keys,
            allowed_pages,
            &mut page_warnings,
        ),
        _ => Vec::new(),
    };
    crate::mvp_pages::stamp_page_aux_provenance(&mut pages, &meta.blocks, false, declarative_only);
    // Verify declarative `aux_views[*].spec_ref` documents fail-closed on non-1P plugins (and
    // auto-mark tainted when a spec declares `tainted: true`, clamping its capabilities read-only).
    if let Some(t) = tree.as_deref() {
        verify_declarative_page_aux_specs(
            name,
            provenance,
            t,
            false,
            declarative_only,
            &mut pages,
            &mut page_warnings,
        );
    }
    let shortcuts = crate::mvp_shortcuts::filter_shortcuts_for_provenance(
        &crate::mvp_shortcuts::ShortcutProvenance {
            plugin: name,
            source: "plugin.toml",
            first_party: false,
            widgets_granted: provenance.widgets_granted,
            declarative_only,
            pages: &pages,
            blocks: &meta.blocks,
        },
        meta.shortcuts,
        &mut page_warnings,
    );
    for w in page_warnings {
        eprintln!("{w}");
    }
    let has_frame_pages = pages
        .iter()
        .any(|p| p.mode == crate::mvp_pages::MvpPageMode::Frame && p.frame_url.is_some());
    if meta.blocks.is_empty() && !has_frame_pages {
        return None;
    }
    let tree_sha16 = match tree.as_deref() {
        Some(t) => t.tree_sha16.clone(),
        None => mvp_blocks::manifest_sha16(fallback_raw_toml.unwrap_or(name)),
    };
    Some(MvpPluginBundle {
        name: name.to_string(),
        tree_sha16,
        provenance,
        boot_url: None,
        entry_url: None,
        layout_url: None,
        style_urls: Vec::new(),
        style_bundle_url: None,
        omnibox: meta.omnibox,
        layouts: Vec::new(),
        pages,
        blocks: meta.blocks,
        shortcuts,
        tree,
        esm_pack: None,
    })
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

/// Resolves an optional fallback `plugin.toml` for an embedded pack that omits `"plugin.toml"`
/// from its compiled asset slice (e.g. `speech2text`), checking verified `builtin_roots` records
/// first and then the in-process builtin registry.
fn fallback_manifest_for_embedded_pack(
    pack: &EmbeddedPluginAssetPack,
    records: &[impromptu_store::VersionedRow<impromptu_services::plugin_bridge::PluginRecord>],
    verify_ctx: &mvp_blocks::DiskVerifyContext<'_>,
) -> Option<String> {
    if mvp_blocks::embedded_pack_raw_toml(pack).is_some() {
        return None;
    }
    for rec in records {
        if rec.record.name != pack.plugin || !rec.record.enabled || rec.record.removed {
            continue;
        }
        let Some(dir) = record_plugin_dir(&rec.record.path) else {
            continue;
        };
        if mvp_blocks::classify_builtin_root_ring(&dir, verify_ctx.builtin_roots).is_none() {
            continue;
        }
        if let Some(verified) =
            mvp_blocks::verify_disk_plugin_dir(&dir, pack.plugin, &rec.record.source, true, verify_ctx)
        {
            return Some(verified.raw_toml);
        }
    }
    crate::plugins::builtin_manifest_toml(pack.plugin).map(str::to_string)
}

/// Collects provenance-filtered `[[ui.shortcuts]]` declarations and `[[ui.commands]]` door
/// metadata for all installed plugins (including currently disabled ones so `PATCH /api/settings`
/// can evaluate candidate enable/disable toggles without opening the Store).
pub(crate) fn collect_plugin_shortcut_catalog(
    cfg: &crate::ServerConfig,
    plugin_specs: &[impromptu_core::plugin::PluginSpec],
    effective_cfg_path: Option<&Path>,
) -> Vec<crate::mvp_shortcuts::DiscoveredPluginShortcuts> {
    let cfg_snap = match mvp_blocks::ConfigPolicySnapshot::load(effective_cfg_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!(
                "[impromptu-ui] warning: shortcut catalog policy snapshot failed closed: {}",
                impromptu_core::redact::redact_secrets(&err)
            );
            return Vec::new();
        }
    };
    let no_disabled = BTreeSet::new();
    let overlay = UiAssetOverlay::from_config(cfg);
    let verify_ctx = mvp_blocks::DiskVerifyContext {
        builtin_roots: &cfg.builtin_plugin_roots,
        cfg_path: effective_cfg_path,
        store_path: &cfg.store_path,
        disabled: &no_disabled,
        cfg_snap: &cfg_snap,
    };
    let resolve_meta = |name: &str, provenance, fallback| {
        if overlay.root.is_none() {
            return Some(fallback);
        }
        match overlay.overlay_plugin_dir_checked(name) {
            OverlayDir::Absent => Some(fallback),
            OverlayDir::Rejected => None,
            OverlayDir::Present(pdir) => mvp_blocks::resolve_overlay_manifest_meta(
                &pdir,
                name,
                provenance,
                &no_disabled,
                Some(fallback),
            ),
        }
    };
    let mut out: BTreeMap<String, crate::mvp_shortcuts::DiscoveredPluginShortcuts> =
        BTreeMap::new();
    for spec in plugin_specs {
        let name = spec.name.as_str();
        if !is_valid_plugin_ident(name) || spec.root_dir.as_os_str().is_empty() {
            continue;
        }
        let has_embedded = cfg
            .embedded_plugin_assets
            .iter()
            .any(|p| p.plugin == name);
        let in_builtin =
            mvp_blocks::classify_builtin_root_ring(&spec.root_dir, &cfg.builtin_plugin_roots)
                .is_some();
        let in_ext_root = !in_builtin
            && cfg
                .plugin_roots
                .iter()
                .any(|r| spec.root_dir == *r || spec.root_dir.starts_with(r));
        let source = if in_builtin {
            "builtin"
        } else if in_ext_root {
            "root"
        } else {
            "config"
        };
        let Some(verified) =
            mvp_blocks::verify_disk_plugin_dir(&spec.root_dir, name, source, has_embedded, &verify_ctx)
        else {
            continue;
        };
        let base_meta = mvp_blocks::cached_disk_manifest_meta(name, &spec.root_dir, &verified);
        let Some(meta) = resolve_meta(name, verified.provenance, base_meta) else {
            continue;
        };
        out.insert(
            name.to_string(),
            crate::mvp_shortcuts::DiscoveredPluginShortcuts {
                plugin: name.to_string(),
                first_party: verified.provenance.is_first_party(),
                page_ids: meta.pages.iter().map(|p| p.id.clone()).collect(),
                block_kinds: meta.blocks.iter().map(|b| b.kind.clone()).collect(),
                shortcuts: meta.shortcuts,
                command_doors: meta.command_doors,
            },
        );
    }
    for pack in &cfg.embedded_plugin_assets {
        let name = pack.plugin;
        if out.contains_key(name) || !is_valid_plugin_ident(name) {
            continue;
        }
        let fb_toml = if mvp_blocks::embedded_pack_raw_toml(pack).is_none() {
            crate::plugins::builtin_manifest_toml(name)
        } else {
            None
        };
        let provenance = mvp_blocks::derive_embedded_provenance(pack, fb_toml, &cfg_snap);
        let base_meta = mvp_blocks::cached_embedded_manifest_meta(pack, fb_toml, provenance);
        let Some(meta) = resolve_meta(name, provenance, base_meta) else {
            continue;
        };
        out.insert(
            name.to_string(),
            crate::mvp_shortcuts::DiscoveredPluginShortcuts {
                plugin: name.to_string(),
                first_party: provenance.is_first_party(),
                page_ids: meta.pages.iter().map(|p| p.id.clone()).collect(),
                block_kinds: meta.blocks.iter().map(|b| b.kind.clone()).collect(),
                shortcuts: meta.shortcuts,
                command_doors: meta.command_doors,
            },
        );
    }
    out.into_values().collect()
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
        store_path,
        cfg_path,
        builtin_roots,
        embedded_packs,
        overlay,
        ..
    } = *lookup;
    // Fail closed on malformed `config.toml` and include explicit `[plugins.<name>] enabled = false`
    // / `[[groups]]` disabled names even for embedded-only plugins (via `collect_disabled_names`).
    let reg = lookup.registry()?;
    let cfg_snap = mvp_blocks::ConfigPolicySnapshot::load(cfg_path)?;
    let records = &reg.records;
    let disabled = &reg.disabled;
    let verify_ctx = mvp_blocks::DiskVerifyContext {
        builtin_roots,
        cfg_path,
        store_path,
        disabled,
        cfg_snap: &cfg_snap,
    };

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
                    let verified_rec = records
                        .iter()
                        .filter(|r| r.record.name == name && r.record.enabled && !r.record.removed)
                        .filter_map(|r| {
                            let d = record_plugin_dir(&r.record.path)?;
                            mvp_blocks::verify_disk_plugin_dir(
                                &d,
                                name,
                                &r.record.source,
                                emb_pack.is_some(),
                                &verify_ctx,
                            )
                            .map(|v| (d, v))
                        })
                        .next();
                    // Derive provenance strictly from the underlying plugin (never promoting a
                    // non-1P plugin or a replaced/cmd-overridden builtin via `UiAssetOverlay`).
                    let use_disk_rec = match (&emb_pack, &verified_rec) {
                        (None, Some(_)) => true,
                        (Some(_), Some((_, v))) => !v.provenance.is_first_party(),
                        _ => false,
                    };
                    let (provenance, fallback_meta, fallback_raw) = if use_disk_rec {
                        let Some((ref d, ref v)) = verified_rec else {
                            continue;
                        };
                        (
                            v.provenance,
                            Some(mvp_blocks::cached_disk_manifest_meta(name, d, v)),
                            Some(v.raw_toml.clone()),
                        )
                    } else if let Some(pack) = emb_pack {
                        let fb_toml =
                            fallback_manifest_for_embedded_pack(pack, records, &verify_ctx);
                        let prov = mvp_blocks::derive_embedded_provenance(
                            pack,
                            fb_toml.as_deref(),
                            &cfg_snap,
                        );
                        let meta =
                            mvp_blocks::cached_embedded_manifest_meta(pack, fb_toml.as_deref(), prov);
                        let raw = mvp_blocks::embedded_pack_raw_toml(pack)
                            .map(str::to_string)
                            .or(fb_toml);
                        (prov, Some(meta), raw)
                    } else {
                        continue;
                    };
                    let Some(meta) = mvp_blocks::resolve_overlay_manifest_meta(
                        &pdir,
                        name,
                        provenance,
                        disabled,
                        fallback_meta,
                    ) else {
                        continue;
                    };
                    let tree = load_cached_plugin_tree_disk(&pdir);
                    if let Some(bundle) = bundle_from_resolved(
                        name,
                        tree,
                        fallback_raw.as_deref(),
                        provenance,
                        meta,
                    ) {
                        bundles.insert(name.to_string(), bundle);
                    }
                }
            }
        }
    }
    let mut disk_handled: BTreeSet<String> = BTreeSet::new();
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
        let Some(plugin_dir) = record_plugin_dir(&rec.record.path) else {
            continue;
        };
        // When `IMP_UI_ASSETS_ROOT` is configured and this plugin is absent from the overlay,
        // isolate un-replaced embedded plugins to their compiled-in pack instead of reading
        // un-staged or mid-sync `[plugins].paths` directories; non-embedded OOP plugins and
        // explicit Ring 3a/3b overrides still resolve from disk.
        if mvp_blocks::should_isolate_embedded_from_disk(
            overlay.root.is_some(),
            has_embedded_pack,
            name,
            Some(&plugin_dir),
            cfg_path,
            store_path,
            &cfg_snap,
        ) {
            continue;
        }
        let Some(verified) = mvp_blocks::verify_disk_plugin_dir(
            &plugin_dir,
            name,
            &rec.record.source,
            has_embedded_pack,
            &verify_ctx,
        ) else {
            continue;
        };
        let meta = mvp_blocks::cached_disk_manifest_meta(name, &plugin_dir, &verified);
        let tree = load_cached_plugin_tree_disk(&plugin_dir);
        // If a builtin record is manifest-only (no `ui/` tree on disk, e.g. embedded `speech2text`
        // with isolated builtin manifest), let the embedded pack loop supply the tree unless the
        // record downgraded the plugin off `first-party`.
        if tree.is_none() && has_embedded_pack && verified.provenance.is_first_party() {
            continue;
        }
        if !verified.provenance.is_first_party() {
            disk_handled.insert(name.to_string());
        }
        if let Some(bundle) = bundle_from_resolved(
            name,
            tree,
            Some(&verified.raw_toml),
            verified.provenance,
            meta,
        ) {
            bundles.insert(name.to_string(), bundle);
        }
    }
    for pack in embedded_packs {
        let name = pack.plugin;
        if bundles.contains_key(name)
            || overlay_handled.contains(name)
            || disk_handled.contains(name)
            || disabled.contains(name)
            || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let fb_toml = fallback_manifest_for_embedded_pack(pack, records, &verify_ctx);
        let provenance =
            mvp_blocks::derive_embedded_provenance(pack, fb_toml.as_deref(), &cfg_snap);
        let meta = mvp_blocks::cached_embedded_manifest_meta(pack, fb_toml.as_deref(), provenance);
        let tree = load_cached_plugin_tree_embedded(pack);
        let fallback_raw = mvp_blocks::embedded_pack_raw_toml(pack).or(fb_toml.as_deref());
        if let Some(bundle) = bundle_from_resolved(name, tree, fallback_raw, provenance, meta) {
            bundles.insert(name.to_string(), bundle);
        }
    }
    let mut out_bundles: Vec<MvpPluginBundle> = bundles.into_values().collect();
    mvp_blocks::deduplicate_bundle_block_kinds(&mut out_bundles);
    for warning in crate::mvp_pages::resolve_mvp_plugin_pages(&mut out_bundles) {
        eprintln!("{warning}");
    }
    for warning in crate::mvp_shortcuts::resolve_mvp_plugin_shortcuts(&mut out_bundles) {
        eprintln!("{warning}");
    }
    // Drop any block-only, frame-only, or shortcut-only bundle whose last surviving contribution
    // lost a cross-plugin collision so empty no-entryUrl shells are never advertised.
    out_bundles.retain(|b| {
        let has_frame_page = b
            .pages
            .iter()
            .any(|p| p.mode == crate::mvp_pages::MvpPageMode::Frame && p.frame_url.is_some());
        if b.is_first_party() {
            b.entry_url.is_some()
                || b.boot_url.is_some()
                || has_frame_page
                || !b.blocks.is_empty()
                || !b.shortcuts.is_empty()
        } else {
            b.provenance.allows_sandboxed_ui() && (!b.blocks.is_empty() || has_frame_page)
        }
    });
    let disabled_vec: Vec<String> = disabled.iter().cloned().collect();
    Ok((
        out_bundles,
        disabled_vec,
        reg.attachment_sources.clone(),
    ))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ImmutablePluginTreeKey {
    read_cache_id: usize,
    store_path: PathBuf,
    plugin: String,
    sha16: String,
}

struct ImmutablePluginTreeEntry {
    tree: Arc<CachedPluginTree>,
    provenance: mvp_blocks::PluginProvenance,
    mvp_epoch: u64,
    frontend_gen: u64,
    plugins_rev: u64,
    cfg_stamp: crate::services::ConfigFileStamp,
    overlay_root: Option<PathBuf>,
    overlay_canon_root: Option<PathBuf>,
    overlay_plugin_dir: OverlayDir,
    source_disk: Option<(PathBuf, String)>,
    manifest_stamps: Vec<(PathBuf, Option<FileMetaStamp>)>,
    embedded_sig: Option<(usize, usize)>,
}

fn immutable_plugin_tree_cache(
) -> &'static Mutex<HashMap<ImmutablePluginTreeKey, Arc<ImmutablePluginTreeEntry>>> {
    static CACHE: OnceLock<
        Mutex<HashMap<ImmutablePluginTreeKey, Arc<ImmutablePluginTreeEntry>>>,
    > = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_plugins_rev(rev_table: Option<&crate::rev_table::DomainRevTable>) -> u64 {
    rev_table.map_or(0, |t| t.core_rev(crate::rev_table::CoreDomain::Plugins))
}

fn collect_manifest_stamps(dirs: &[PathBuf]) -> Option<Vec<(PathBuf, Option<FileMetaStamp>)>> {
    let mut out = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let mp = dir.join("plugin.toml");
        let (st, racy) = non_symlink_stamp(&mp);
        if racy {
            return None;
        }
        out.push((mp, st));
    }
    Some(out)
}

fn resolve_plugin_asset_cached(
    lookup: &PluginAssetLookup<'_>,
    rev_table: Option<&crate::rev_table::DomainRevTable>,
    plugin: &str,
    requested_sha16: &str,
    rel_segs: &[String],
    for_frame: bool,
) -> Result<PluginAssetResolution, PluginAssetLookupError> {
    let PluginAssetLookup {
        store_path,
        read_cache,
        cfg_path,
        builtin_roots,
        embedded_packs,
        overlay,
        ..
    } = *lookup;
    let target_rel = rel_segs.join("/");
    let emb_pack = embedded_packs.iter().find(|pack| pack.plugin == plugin);
    let embedded_sig = emb_pack.map(|p| (p.assets.as_ptr() as usize, p.assets.len()));
    let pre_mvp_epoch = read_cache.mvp_plugins_epoch();
    let pre_frontend_gen = read_cache.current_frontend_gen();
    let pre_plugins_rev = read_plugins_rev(rev_table);
    let cfg_stamp = crate::services::config_content_stamp(cfg_path);
    let overlay_canon_root = overlay.canonical_root();
    let overlay_plugin_dir = if overlay_canon_root.is_some() {
        overlay.overlay_plugin_dir_checked(plugin)
    } else {
        OverlayDir::Absent
    };
    let cache_key = ImmutablePluginTreeKey {
        read_cache_id: std::ptr::from_ref(read_cache) as usize,
        store_path: store_path.to_path_buf(),
        plugin: plugin.to_string(),
        sha16: requested_sha16.to_string(),
    };
    let cache_lock = immutable_plugin_tree_cache();
    if let Some(entry) = cache_lock
        .lock()
        .ok()
        .and_then(|g| g.get(&cache_key).cloned())
    {
        let meta_fresh = entry.mvp_epoch == pre_mvp_epoch
            && entry.frontend_gen == pre_frontend_gen
            && entry.plugins_rev == pre_plugins_rev
            && entry.embedded_sig == embedded_sig
            && entry.overlay_root == overlay.root
            && entry.overlay_canon_root == overlay_canon_root
            && entry.overlay_plugin_dir == overlay_plugin_dir
            && entry.cfg_stamp == cfg_stamp
            && stamps_still_fresh(&entry.manifest_stamps);
        let disk_fresh = meta_fresh
            && match entry.source_disk.as_ref() {
                None => true,
                Some((pdir, expected_fp)) => {
                    stat_asset_tree_fingerprint(pdir, PLUGIN_TREE_SUBDIRS)
                        .is_some_and(|(fp, racy)| !racy && &fp == expected_fp)
                }
            };
        if disk_fresh
            && read_cache.mvp_plugins_epoch() == pre_mvp_epoch
            && read_plugins_rev(rev_table) == pre_plugins_rev
        {
            if entry
                .provenance
                .check_asset_access(rel_segs, for_frame)
                .is_ok()
            {
                if let Some(asset) = entry.tree.get_asset_for_sha(
                    requested_sha16,
                    &target_rel,
                    entry.provenance.is_first_party(),
                    for_frame,
                ) {
                    return Ok(PluginAssetResolution {
                        asset,
                        cache_hit: true,
                        store_dur: std::time::Duration::ZERO,
                    });
                }
            }
        } else if let Ok(mut guard) = cache_lock.lock() {
            if guard
                .get(&cache_key)
                .is_some_and(|cur| Arc::ptr_eq(cur, &entry))
            {
                guard.remove(&cache_key);
            }
        }
    }

    let t_store = std::time::Instant::now();
    let reg = lookup
        .registry()
        .map_err(|_| PluginAssetLookupError::NotFound)?;
    let store_dur = t_store.elapsed();
    let cfg_snap = mvp_blocks::ConfigPolicySnapshot::load(cfg_path)
        .map_err(|_| PluginAssetLookupError::NotFound)?;
    let records = &reg.records;
    let disabled = &reg.disabled;
    if disabled.contains(plugin)
        || records
            .iter()
            .any(|r| r.record.name == plugin && (!r.record.enabled || r.record.removed))
    {
        return Err(PluginAssetLookupError::NotFound);
    }
    let verify_ctx = mvp_blocks::DiskVerifyContext {
        builtin_roots,
        cfg_path,
        store_path,
        disabled,
        cfg_snap: &cfg_snap,
    };
    // Capture manifest stamps *before* verifying disk manifests or deriving embedded fallback
    // provenance so an atomic rename of an already-settled `plugin.toml` mid-lookup cannot pair
    // old provenance with the new stamp (and isolated embedded fallback manifests stay covered).
    let mut pre_manifest_dirs: Vec<PathBuf> = Vec::new();
    if let OverlayDir::Present(ref pdir) = overlay_plugin_dir {
        pre_manifest_dirs.push(pdir.clone());
    }
    for rec in records {
        if rec.record.name == plugin && rec.record.enabled && !rec.record.removed {
            if let Some(d) = record_plugin_dir(&rec.record.path) {
                if !pre_manifest_dirs.contains(&d) {
                    pre_manifest_dirs.push(d);
                }
            }
        }
    }
    let pre_manifest_stamps = collect_manifest_stamps(&pre_manifest_dirs);
    let remember = |tree: Arc<CachedPluginTree>,
                    provenance: mvp_blocks::PluginProvenance,
                    source_dir: Option<(&Path, Option<String>)>| {
        if read_cache.mvp_plugins_epoch() != pre_mvp_epoch
            || read_cache.current_frontend_gen() != pre_frontend_gen
            || read_plugins_rev(rev_table) != pre_plugins_rev
        {
            return;
        }
        let Some(ref manifest_stamps) = pre_manifest_stamps else {
            return;
        };
        if !stamps_still_fresh(manifest_stamps) {
            return;
        }
        let manifest_stamps = manifest_stamps.clone();
        let source_disk = match source_dir {
            None => None,
            Some((pdir, pre_fp)) => {
                let Some(pre_fp) = pre_fp else {
                    return;
                };
                let Some((fp, racy)) = stat_asset_tree_fingerprint(pdir, PLUGIN_TREE_SUBDIRS)
                else {
                    return;
                };
                if racy || fp != pre_fp {
                    return;
                }
                Some((pdir.to_path_buf(), fp))
            }
        };
        let entry = Arc::new(ImmutablePluginTreeEntry {
            tree,
            provenance,
            mvp_epoch: pre_mvp_epoch,
            frontend_gen: pre_frontend_gen,
            plugins_rev: pre_plugins_rev,
            cfg_stamp: cfg_stamp.clone(),
            overlay_root: overlay.root.clone(),
            overlay_canon_root: overlay_canon_root.clone(),
            overlay_plugin_dir: overlay_plugin_dir.clone(),
            source_disk,
            manifest_stamps,
            embedded_sig,
        });
        if let Ok(mut guard) = cache_lock.lock() {
            if guard.len() >= MAX_IMMUTABLE_PLUGIN_TREE_ENTRIES && !guard.contains_key(&cache_key) {
                guard.clear();
            }
            guard.insert(cache_key.clone(), entry);
        }
    };
    let has_embedded_pack = emb_pack.is_some();
    let is_known_enabled = has_embedded_pack
        || records
            .iter()
            .any(|r| r.record.name == plugin && r.record.enabled && !r.record.removed);
    if overlay.root.is_some() && is_known_enabled {
        match &overlay_plugin_dir {
            OverlayDir::Absent => {}
            OverlayDir::Rejected => return Err(PluginAssetLookupError::NotFound),
            OverlayDir::Present(pdir) => {
                let verified_rec = records
                    .iter()
                    .filter(|r| r.record.name == plugin && r.record.enabled && !r.record.removed)
                    .filter_map(|r| {
                        let d = record_plugin_dir(&r.record.path)?;
                        mvp_blocks::verify_disk_plugin_dir(
                            &d,
                            plugin,
                            &r.record.source,
                            has_embedded_pack,
                            &verify_ctx,
                        )
                    })
                    .next();
                let provenance = match (emb_pack, verified_rec) {
                    (None, Some(v)) => v.provenance,
                    (Some(_), Some(v)) if !v.provenance.is_first_party() => v.provenance,
                    (Some(pack), _) => {
                        let fb = fallback_manifest_for_embedded_pack(pack, records, &verify_ctx);
                        mvp_blocks::derive_embedded_provenance(pack, fb.as_deref(), &cfg_snap)
                    }
                    (None, None) => return Err(PluginAssetLookupError::NotFound),
                };
                if mvp_blocks::resolve_overlay_manifest_meta(
                    pdir,
                    plugin,
                    provenance,
                    disabled,
                    Some(mvp_blocks::MvpPluginManifestMeta::default()),
                )
                .is_none()
                {
                    return Err(PluginAssetLookupError::NotFound);
                }
                provenance
                    .check_asset_access(rel_segs, for_frame)
                    .map_err(PluginAssetLookupError::Forbidden)?;
                let pre_fp = stat_asset_tree_fingerprint(pdir, PLUGIN_TREE_SUBDIRS)
                    .and_then(|(fp, racy)| (!racy).then_some(fp));
                let tree = load_cached_plugin_tree_disk(pdir)
                    .ok_or(PluginAssetLookupError::NotFound)?;
                let is_1p = provenance.is_first_party();
                let asset = tree
                    .get_asset_for_sha(requested_sha16, &target_rel, is_1p, for_frame)
                    .ok_or(PluginAssetLookupError::NotFound)?;
                remember(tree, provenance, Some((pdir, pre_fp)));
                return Ok(PluginAssetResolution {
                    asset,
                    cache_hit: false,
                    store_dur,
                });
            }
        }
    }
    // Serve exclusively from Store-seeded, enabled, non-removed plugins whose live on-disk
    // `plugin.toml` is a regular non-symlink file that parses cleanly with `spec.name == plugin`,
    // is not disabled by config or Store, and passes `PluginProvenance::check_asset_access`
    // (requiring effective `Capability::Widgets` on all non-1P plugins and blocking executable /
    // frame assets on tainted `ring3b`).
    let mut denied_reason: Option<&'static str> = None;
    let mut non_1p_disk_shadow = false;
    let mut seen_dirs: Vec<PathBuf> = Vec::new();
    for rec in records {
        if rec.record.name != plugin
            || !rec.record.enabled
            || rec.record.removed
            || rec.record.path.is_empty()
        {
            continue;
        }
        let Some(plugin_dir) = record_plugin_dir(&rec.record.path) else {
            continue;
        };
        if seen_dirs.contains(&plugin_dir) {
            continue;
        }
        seen_dirs.push(plugin_dir.clone());
        if mvp_blocks::should_isolate_embedded_from_disk(
            overlay.root.is_some(),
            has_embedded_pack,
            plugin,
            Some(&plugin_dir),
            cfg_path,
            store_path,
            &cfg_snap,
        ) {
            continue;
        }
        let Some(verified) = mvp_blocks::verify_disk_plugin_dir(
            &plugin_dir,
            plugin,
            &rec.record.source,
            has_embedded_pack,
            &verify_ctx,
        ) else {
            continue;
        };
        if !verified.provenance.is_first_party() {
            non_1p_disk_shadow = true;
        }
        let pre_fp = stat_asset_tree_fingerprint(&plugin_dir, PLUGIN_TREE_SUBDIRS)
            .and_then(|(fp, racy)| (!racy).then_some(fp));
        if let Some(tree) = load_cached_plugin_tree_disk(&plugin_dir) {
            let is_1p = verified.provenance.is_first_party();
            if tree.matches_sha16(requested_sha16, is_1p) {
                if let Err(reason) = verified.provenance.check_asset_access(rel_segs, for_frame) {
                    denied_reason = Some(reason);
                    continue;
                }
                if let Some(asset) =
                    tree.get_asset_for_sha(requested_sha16, &target_rel, is_1p, for_frame)
                {
                    remember(tree, verified.provenance, Some((&plugin_dir, pre_fp)));
                    return Ok(PluginAssetResolution {
                        asset,
                        cache_hit: false,
                        store_dur,
                    });
                }
            }
        }
    }
    if !non_1p_disk_shadow {
        for pack in embedded_packs {
            if pack.plugin != plugin {
                continue;
            }
            let fb = fallback_manifest_for_embedded_pack(pack, records, &verify_ctx);
            let provenance =
                mvp_blocks::derive_embedded_provenance(pack, fb.as_deref(), &cfg_snap);
            if let Some(tree) = load_cached_plugin_tree_embedded(pack) {
                let is_1p = provenance.is_first_party();
                if tree.matches_sha16(requested_sha16, is_1p) {
                    provenance
                        .check_asset_access(rel_segs, for_frame)
                        .map_err(PluginAssetLookupError::Forbidden)?;
                    if let Some(asset) =
                        tree.get_asset_for_sha(requested_sha16, &target_rel, is_1p, for_frame)
                    {
                        remember(tree, provenance, None);
                        return Ok(PluginAssetResolution {
                            asset,
                            cache_hit: false,
                            store_dur,
                        });
                    }
                }
            }
        }
    }
    match denied_reason {
        Some(reason) => Err(PluginAssetLookupError::Forbidden(reason)),
        None => Err(PluginAssetLookupError::NotFound),
    }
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
pub(crate) fn parse_strict_prefixed_path(raw_path: &str, prefix: &str) -> Option<Vec<String>> {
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

fn verify_declarative_page_aux_specs(
    name: &str,
    provenance: mvp_blocks::PluginProvenance,
    tree: &CachedPluginTree,
    first_party: bool,
    declarative_only: bool,
    pages: &mut [crate::mvp_pages::MvpPluginPageDecl],
    warnings: &mut Vec<String>,
) {
    use impromptu_services::contracts::arch_pages::MvpPageAuxParadigm;
    for page in pages {
        let pid = page.id.clone();
        page.aux_views.retain_mut(|aux| {
            if aux.paradigm == MvpPageAuxParadigm::ImpModuleV1 {
                return first_party && !declarative_only && !aux.tainted;
            }
            let Some(sr) = aux.spec_ref.as_deref() else {
                return false;
            };
            let Some(key) =
                crate::mvp_pages::resolve_aux_spec_tree_key(sr, |k| tree.files.contains_key(k))
            else {
                return false;
            };
            let segs: Vec<String> = key.split('/').map(str::to_string).collect();
            if provenance.check_asset_access(&segs, false).is_err()
                || strict_asset_mime(key).is_none()
            {
                return false;
            }
            let Some(entry) = tree.files.get(key) else {
                return false;
            };
            let Ok(raw) = std::str::from_utf8(entry.raw.as_ref()) else {
                return false;
            };
            let mut warn = |reason: &str, aid: &str| {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{name}' [[ui.pages]] id '{pid}' aux_views '{aid}' ignored: {reason}"
                ));
            };
            match aux.paradigm {
                MvpPageAuxParadigm::ImpViewV1 => {
                    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(raw) else {
                        warn("invalid ViewSpec JSON", &aux.id);
                        return false;
                    };
                    let spec_tainted = declarative_only
                        || aux.tainted
                        || val.get("tainted").and_then(serde_json::Value::as_bool) == Some(true);
                    if spec_tainted {
                        crate::views_rpc::clamp_raw_view_spec_for_taint(&mut val);
                    }
                    let Ok(enc) = serde_json::to_string(&val) else {
                        return false;
                    };
                    match crate::surface_verify::verify_view_spec_json(&enc, spec_tainted) {
                        Ok(v) => {
                            if spec_tainted || v.tainted {
                                aux.tainted = true;
                                aux.capabilities
                                    .retain(|c| crate::mvp_pages::is_read_only_aux_capability(c, true));
                            }
                            true
                        }
                        Err(_) => {
                            warn("ViewSpec verification failed", &aux.id);
                            false
                        }
                    }
                }
                MvpPageAuxParadigm::ImpDocV1 => {
                    let Ok(mut doc) =
                        serde_json::from_str::<crate::view_compiler::UiDocument>(raw)
                    else {
                        warn("invalid UiDocument JSON", &aux.id);
                        return false;
                    };
                    let spec_tainted = declarative_only
                        || aux.tainted
                        || doc.capabilities.as_ref().and_then(|c| c.tainted) == Some(true);
                    if spec_tainted {
                        crate::views_rpc::clamp_doc_read_only(&mut doc);
                    }
                    if crate::view_compiler::validate_ui_document(
                        &doc,
                        crate::view_compiler::MountMode::Inline,
                    )
                    .is_err()
                    {
                        warn("UiDocument verification failed", &aux.id);
                        return false;
                    }
                    if spec_tainted {
                        aux.tainted = true;
                        aux.capabilities
                            .retain(|c| crate::mvp_pages::is_read_only_aux_capability(c, true));
                    }
                    true
                }
                MvpPageAuxParadigm::ImpModuleV1 => false,
            }
        });
    }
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
        let min_css = |bytes: &[u8]| -> String {
            let mut out = Vec::new();
            let mut gl = 0usize;
            let mut segs = Vec::new();
            append_minified_css_chunk(&mut out, bytes, 0, &mut gl, &mut segs);
            String::from_utf8(out).unwrap().trim().to_string()
        };
        let t_pos = all_css
            .find(&min_css(&theme_raw))
            .expect("theme in all.css");
        let b_pos = all_css
            .find(&min_css(&boot_raw))
            .expect("boot in all.css");
        let c_pos = all_css
            .find(&min_css(&btn_raw))
            .expect("button in all.css");
        assert!(t_pos < b_pos && b_pos < c_pos);
        assert!(all_asset
            .gzip
            .as_ref()
            .is_some_and(|gz| gz.len() * 3 < all_asset.raw.len()));
        assert_eq!(all_asset.source_map.as_deref(), Some("all.css.map"));

        let mvp_bundle = resolve_ui_asset_for_overlay(
            &UiAssetOverlay::default(),
            &m.asset_manifest_hash,
            UI_CSS_BUNDLE_LOGICAL,
            "text/css; charset=utf-8",
        )
        .expect("resolve ui/bundle.css")
        .expect("ui/bundle.css present");
        let mvp_css = std::str::from_utf8(&mvp_bundle.raw).expect("utf-8 css");
        assert_eq!(mvp_bundle.source_map.as_deref(), Some("bundle.css.map"));
        let extra_bundle = resolve_ui_asset_for_overlay(
            &UiAssetOverlay::default(),
            &m.asset_manifest_hash,
            UI_CSS_EXTRA_LOGICAL,
            "text/css; charset=utf-8",
        )
        .expect("resolve ui/components-extra.css")
        .expect("ui/components-extra.css present");
        let extra_css = std::str::from_utf8(&extra_bundle.raw).expect("utf-8 extra css");
        assert_eq!(
            extra_bundle.source_map.as_deref(),
            Some("components-extra.css.map")
        );
        let precache = collect_ui_precache_urls(m, true, None, &default_ssr, "");
        assert!(
            !precache.contains(&format!(
                "/assets/{}/ui/components/button.css",
                m.asset_manifest_hash
            )),
            "bundled button.css should not be duplicated in offline precache"
        );
        assert!(
            precache.contains(&format!(
                "/assets/{}/{UI_CSS_EXTRA_LOGICAL}",
                m.asset_manifest_hash
            )),
            "offline precache must retain ui/components-extra.css"
        );
        for extra_key in EXTRA_UI_CSS {
            let (_, raw) = resolve_ui_manifest_entry_bytes(None, m, extra_key)
                .unwrap()
                .unwrap();
            let snippet = min_css(&raw);
            assert!(all_css.contains(&snippet), "ui/all.css must include {extra_key}");
            assert!(
                extra_css.contains(&snippet),
                "ui/components-extra.css must include {extra_key}"
            );
            assert!(
                !mvp_css.contains(&snippet),
                "ui/bundle.css must defer {extra_key} to ui/components-extra.css"
            );
        }
        for lazy_css in LAZY_UI_CSS {
            let (_, raw) = resolve_ui_manifest_entry_bytes(None, m, lazy_css)
                .unwrap()
                .unwrap();
            let snippet = min_css(&raw);
            assert!(all_css.contains(&snippet), "ui/all.css must include {lazy_css}");
            assert!(
                !mvp_css.contains(&snippet),
                "ui/bundle.css must keep {lazy_css} strictly lazy"
            );
            assert!(
                !extra_css.contains(&snippet),
                "ui/components-extra.css must keep {lazy_css} strictly lazy"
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
            provenance: mvp_blocks::PluginProvenance::from_ring(
                impromptu_services::blocks::TrustRing::Ring1a,
                false,
            ),
            boot_url: None,
            entry_url: Some("/plugin-assets/sample/0123456789abcdef/ui/dist/index.js".to_string()),
            layout_url: None,
            style_urls: Vec::new(),
            style_bundle_url: None,
            omnibox: MvpPluginOmniboxManifest::default(),
            layouts: Vec::new(),
            pages: crate::mvp_pages::parse_plugin_pages_checked(
                "sample",
                vec![serde_json::json!({
                    "id": "sample",
                    "title": "Sample",
                    "description": "Sample page",
                    "icon": "code",
                    "aria_label": "Sample",
                    "widget": "sample.main",
                })],
            )
            .unwrap(),
            blocks: Vec::new(),
            shortcuts: Vec::new(),
            tree: Some(Arc::new(CachedPluginTree {
                tree_sha16: "0123456789abcdef".to_string(),
                keys: vec!["ui/dist/index.js".to_string()],
                files,
                style_bundle: None,
                style_bundle_map: None,
                module_imports,
                esm_pack: OnceLock::new(),
            })),
            esm_pack: None,
        };
        let preloads = collect_mvp_modulepreloads_for_route(
            None,
            m,
            None,
            None,
            &[sample_plugin],
            None,
            None,
        );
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
    fn bounded_content_gzip_cache_reuses_hash_evicts_lru_and_invalidates_on_change() {
        let mut cache = BoundedContentGzipCache::new(2, 64 * 1024);
        let body_a = "export const alpha = 'cached-gzip-payload';\n".repeat(48);
        let body_b = "export const beta = 'second-gzip-payload';\n".repeat(48);
        let body_c = "export const gamma = 'third-gzip-payload';\n".repeat(48);
        let hash_a: [u8; 32] = Sha256::digest(body_a.as_bytes()).into();
        let hash_b: [u8; 32] = Sha256::digest(body_b.as_bytes()).into();
        let hash_c: [u8; 32] = Sha256::digest(body_c.as_bytes()).into();

        assert!(cache.get(hash_a).is_none());
        let gz_a1 = gzip_bytes(body_a.as_bytes(), Compression::default()).expect("gzip a");
        cache.insert(hash_a, Some(gz_a1.clone()));
        let gz_a2 = cache.get(hash_a).flatten().expect("cached a");
        assert_eq!(gz_a1.as_ptr(), gz_a2.as_ptr(), "shared Bytes buffer on hit");
        assert_eq!(cache.hits, 1);

        let gz_b = gzip_bytes(body_b.as_bytes(), Compression::default()).expect("gzip b");
        cache.insert(hash_b, Some(gz_b));
        // Touch `a` so `b` is LRU and gets evicted when `c` arrives.
        assert!(cache.get(hash_a).is_some());
        let gz_c = gzip_bytes(body_c.as_bytes(), Compression::default()).expect("gzip c");
        cache.insert(hash_c, Some(gz_c.clone()));
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.get(hash_b).is_none(), "LRU entry b must evict");
        assert!(cache.get(hash_a).is_some(), "MRU entry a must remain");
        assert_eq!(cache.get(hash_c).flatten(), Some(gz_c));
        assert!(cache.total_bytes <= cache.max_bytes);

        // Process-wide content gzip cache reuses identical SHA-256 and rotates on edited bytes.
        let unique_v1 = format!("/* s3a-v1 */ {}", "const row = 1234567890;\n".repeat(64));
        let unique_v2 = format!("/* s3a-v2 */ {}", "const row = 9876543210;\n".repeat(64));
        let d1: [u8; 32] = Sha256::digest(unique_v1.as_bytes()).into();
        let d2: [u8; 32] = Sha256::digest(unique_v2.as_bytes()).into();
        let a1 = CachedAsset::from_vec_with_digest(
            d1,
            hex::encode(&d1[..8]),
            "text/javascript; charset=utf-8",
            unique_v1.clone().into_bytes(),
        );
        let hits_before = content_gzip_cache().lock().unwrap().hits;
        let a1_repeat = CachedAsset::from_vec_with_digest(
            d1,
            hex::encode(&d1[..8]),
            "text/javascript; charset=utf-8",
            unique_v1.clone().into_bytes(),
        );
        let hits_after = content_gzip_cache().lock().unwrap().hits;
        assert!(hits_after > hits_before, "expected content-hash gzip cache hit");
        assert_eq!(
            a1.gzip.as_ref().unwrap().as_ptr(),
            a1_repeat.gzip.as_ref().unwrap().as_ptr()
        );
        println!(
            "[s3a-gzip] hits_before={hits_before} hits_after={hits_after} raw_bytes={} gz_bytes={} shared_ptr=true",
            a1.raw.len(),
            a1.gzip.as_ref().unwrap().len(),
        );
        let a2 = CachedAsset::from_vec_with_digest(
            d2,
            hex::encode(&d2[..8]),
            "text/javascript; charset=utf-8",
            unique_v2.clone().into_bytes(),
        );
        assert_ne!(a1.etag_sha16, a2.etag_sha16);
        assert_ne!(a1.gzip, a2.gzip);
        let mut dec = flate2::read::GzDecoder::new(a2.gzip.as_ref().unwrap().as_ref());
        let mut roundtrip = String::new();
        dec.read_to_string(&mut roundtrip).unwrap();
        assert_eq!(roundtrip, unique_v2);
    }

    #[test]
    fn route_scoped_modulepreloads_isolate_active_page_alias_and_exclude_siblings_and_ring23() {
        let m = embedded_asset_manifest();
        let mk_plugin = |name: &str,
                         sha: &str,
                         prov: mvp_blocks::PluginProvenance,
                         has_boot: bool,
                         pages_json: Vec<serde_json::Value>|
         -> MvpPluginBundle {
            let mut files = HashMap::new();
            let mut imports = HashMap::new();
            if has_boot {
                files.insert(
                    "ui/dist/boot.js".to_string(),
                    CachedAsset::from_vec(
                        sha.into(),
                        "text/javascript; charset=utf-8",
                        b"import './index.js';\n".to_vec(),
                    ),
                );
                imports.insert("ui/dist/boot.js".to_string(), vec!["./index.js".to_string()]);
            }
            files.insert(
                "ui/dist/index.js".to_string(),
                CachedAsset::from_vec(
                    sha.into(),
                    "text/javascript; charset=utf-8",
                    b"import './helper.js';\nimport '@imp/components/canvas_annotator.js';\n"
                        .to_vec(),
                ),
            );
            files.insert(
                "ui/dist/helper.js".to_string(),
                CachedAsset::from_vec(
                    sha.into(),
                    "text/javascript; charset=utf-8",
                    b"export const ok = 1;\n".to_vec(),
                ),
            );
            imports.insert(
                "ui/dist/index.js".to_string(),
                vec![
                    "./helper.js".to_string(),
                    "@imp/components/canvas_annotator.js".to_string(),
                ],
            );
            let pages = crate::mvp_pages::parse_plugin_pages_checked(name, pages_json).unwrap();
            MvpPluginBundle {
                name: name.to_string(),
                tree_sha16: sha.to_string(),
                provenance: prov,
                boot_url: has_boot
                    .then(|| format!("/plugin-assets/{name}/{sha}/ui/dist/boot.js")),
                entry_url: prov
                    .is_first_party()
                    .then(|| format!("/plugin-assets/{name}/{sha}/ui/dist/index.js")),
                layout_url: None,
                style_urls: Vec::new(),
                style_bundle_url: None,
                omnibox: MvpPluginOmniboxManifest::default(),
                layouts: Vec::new(),
                pages,
                blocks: Vec::new(),
                shortcuts: Vec::new(),
                tree: Some(Arc::new(CachedPluginTree {
                    tree_sha16: sha.to_string(),
                    keys: files.keys().cloned().collect(),
                    files,
                    style_bundle: None,
                style_bundle_map: None,
                    module_imports: imports,
                    esm_pack: OnceLock::new(),
                })),
                esm_pack: None,
            }
        };

        let r1a = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring1a,
            false,
        );
        let r1b = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring1b,
            false,
        );
        let r2 = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring2,
            false,
        );
        let r3a = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring3a,
            false,
        );
        let wb = mk_plugin(
            "workbench",
            "1111111111111111",
            r1a,
            true,
            vec![
                serde_json::json!({
                    "id": "settings", "title": "Settings", "description": "Settings",
                    "icon": "settings", "aria_label": "Settings", "nav": "actions",
                    "default_priority": 1000, "widget": "workbench.settings",
                }),
                serde_json::json!({
                    "id": "drafts", "title": "Drafts", "description": "Drafts",
                    "icon": "edit", "aria_label": "Drafts", "nav": "primary",
                    "nav_order": 22, "default_priority": 999, "widget": "workbench.drafts",
                }),
            ],
        );
        let swarm = mk_plugin(
            "swarm",
            "2222222222222222",
            r1a,
            false,
            vec![serde_json::json!({
                "id": "chat", "title": "Chat", "description": "Chat",
                "icon": "message-circle", "aria_label": "Chat",
                "default_priority": 10, "widget": "swarm.feed",
            })],
        );
        let tasks = mk_plugin(
            "tasks",
            "3333333333333333",
            r1b,
            false,
            vec![serde_json::json!({
                "id": "tasks", "title": "Tasks", "description": "Tasks",
                "icon": "check-square", "aria_label": "Tasks",
                "default_priority": 20, "widget": "tasks.board",
            })],
        );
        let models = mk_plugin(
            "models",
            "4444444444444444",
            r1a,
            false,
            vec![serde_json::json!({
                "id": "quota", "title": "Quota", "description": "Quota",
                "icon": "gauge", "aria_label": "Quota",
                "default_priority": 50, "widget": "models.quota",
                "params": ["tab"],
                "aliases": [{ "id": "guardrails", "params": { "tab": "guardrails" } }],
            })],
        );
        let ring2 = mk_plugin(
            "ext_sandbox",
            "5555555555555555",
            r2,
            false,
            vec![serde_json::json!({
                "id": "sandbox", "title": "Sandbox", "description": "Sandbox",
                "icon": "box", "aria_label": "Sandbox", "mode": "frame",
                "frame_entry": "ui/dist/index.js", "default_priority": 60,
            })],
        );
        let ring3 = mk_plugin(
            "ext_ring3",
            "6666666666666666",
            r3a,
            false,
            vec![serde_json::json!({
                "id": "sandbox3", "title": "Sandbox3", "description": "Sandbox3",
                "icon": "box", "aria_label": "Sandbox3", "mode": "frame",
                "frame_entry": "ui/dist/index.js", "default_priority": 70,
            })],
        );
        let all = vec![wb, swarm, tasks, models, ring2, ring3];
        let sh = Some(&all[0]);

        // Default `GET /`: shell + top-ranked `swarm` (`default_priority = 10`) only.
        let p_default = collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, None, None);
        assert!(p_default.iter().any(|u| u.contains("/workbench/")));
        assert!(p_default.iter().any(|u| u.contains("/swarm/2222222222222222/ui/dist/helper.js")));
        assert!(!p_default.iter().any(|u| u.contains("/tasks/") || u.contains("/models/") || u.contains("/ext_sandbox/")));
        assert!(!p_default.iter().any(|u| u.contains("canvas_annotator.js")));

        // `GET /?view=tasks`: shell + `tasks` (ring1b) only.
        let p_tasks =
            collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, Some("tasks"), None);
        assert!(p_tasks.iter().any(|u| u.contains("/workbench/")));
        assert!(p_tasks.iter().any(|u| u.contains("/tasks/3333333333333333/ui/dist/index.js")));
        assert!(!p_tasks.iter().any(|u| u.contains("/swarm/") || u.contains("/models/") || u.contains("/ext_sandbox/")));

        // `GET /?view=settings`: shell only (0 sibling plugin preloads).
        let p_settings =
            collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, Some("settings"), None);
        assert!(p_settings.iter().all(|u| u.contains("/workbench/") || u.starts_with("/assets/")));

        // Primary `workbench.drafts` (priority 999, nav_order 22) stays ranked behind a peer at 999.
        let low_peer = mk_plugin(
            "notes",
            "7777777777777777",
            r1a,
            false,
            vec![serde_json::json!({
                "id": "notes", "title": "Notes", "description": "Notes",
                "icon": "file", "aria_label": "Notes", "nav": "none",
                "nav_order": 90, "default_priority": 999, "widget": "notes.main",
            })],
        );
        let wb_and_peer = vec![all[0].clone(), low_peer];
        assert_eq!(
            resolve_active_route_preload_plugin(&wb_and_peer, None, None),
            Some(1),
            "workbench.drafts must remain a shell-secondary fallback behind peer priority 999"
        );

        // Alias `GET /?view=guardrails`: shell + owning `models` plugin only.
        let p_alias = collect_mvp_modulepreloads_for_route(
            None,
            m,
            None,
            sh,
            &all,
            Some("guardrails"),
            None,
        );
        assert!(p_alias.iter().any(|u| u.contains("/models/4444444444444444/ui/dist/index.js")));
        assert!(!p_alias.iter().any(|u| u.contains("/swarm/") || u.contains("/tasks/")));

        // Configured default view when `?view=` is omitted.
        let p_cfg =
            collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, None, Some("tasks"));
        assert!(p_cfg.iter().any(|u| u.contains("/tasks/")));
        assert!(!p_cfg.iter().any(|u| u.contains("/swarm/")));

        // Ring 2/3 sandboxed pages emit 0 non-shell plugin preloads.
        let p_sandbox =
            collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, Some("sandbox"), None);
        assert!(!p_sandbox
            .iter()
            .any(|u| u.contains("/ext_sandbox/") || u.contains("/ext_ring3/") || u.contains("/swarm/")));
        let p_sandbox3 =
            collect_mvp_modulepreloads_for_route(None, m, None, sh, &all, Some("sandbox3"), None);
        assert!(!p_sandbox3
            .iter()
            .any(|u| u.contains("/ext_sandbox/") || u.contains("/ext_ring3/") || u.contains("/swarm/")));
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
        let parsed =
            parse_mvp_plugin_toml_meta_checked("unit_cache_test", VALID).expect("valid TOML");
        let (omni, layouts) = (parsed.omnibox, parsed.layouts);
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
        assert!(parsed.pages.is_empty());

        // Malformed TOML or wrong field type returns explicit error (never silent swallow).
        assert!(
            parse_mvp_plugin_toml_meta_checked("demo", "[ui.omnibox]\nenabled = \"yes\"\n")
                .is_err()
        );
        let fallback = parse_mvp_plugin_toml_meta_logged("demo", "test-bad", "not valid === toml");
        assert!(!fallback.omnibox.enabled);
        assert!(fallback.layouts.is_empty());
        assert!(fallback.pages.is_empty());

        // Cached embedded lookup reuses parsed metadata across repeated calls.
        static PACK_ASSETS: &[(&str, &[u8])] = &[("plugin.toml", VALID.as_bytes())];
        let pack = EmbeddedPluginAssetPack {
            plugin: "unit_cache_test",
            assets: PACK_ASSETS,
        };
        let prov = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring1a,
            false,
        );
        let first = mvp_blocks::cached_embedded_manifest_meta(&pack, None, prov);
        let second = mvp_blocks::cached_embedded_manifest_meta(&pack, None, prov);
        assert_eq!(first, second);
        assert!(first.omnibox.enabled);
    }

    #[test]
    fn mvp_pages_strict_validation_first_party_manifests_and_wire_schema() {
        use crate::mvp_pages::{is_valid_page_id, MvpPageLayout, MvpPageMode, MvpPageNav};

        // First-party manifests parse strictly with zero warnings and exact page ownership (`specs/workbench.md`).
        let first_party: &[(&str, &str, &[&str])] = &[
            ("swarm", include_str!("../../plugins/swarm/plugin.toml"), &["chat", "agents"]),
            ("tasks", include_str!("../../plugins/tasks/plugin.toml"), &["tasks"]),
            ("flywheel", include_str!("../../plugins/flywheel/plugin.toml"), &["flywheel"]),
            ("diff", include_str!("../../plugins/diff/plugin.toml"), &["diff"]),
            ("models", include_str!("../../plugins/models/plugin.toml"), &["quota"]),
            ("workbench", include_str!("../../plugins/workbench/plugin.toml"), &["settings", "drafts"]),
            ("speech2text", include_str!("../../plugins/speech2text/plugin.toml"), &[]),
        ];
        for &(plugin, raw, expected_ids) in first_party {
            let meta = parse_mvp_plugin_toml_meta_checked(plugin, raw)
                .unwrap_or_else(|e| panic!("{plugin}/plugin.toml failed strict [[ui.pages]]: {e}"));
            let ids: Vec<&str> = meta.pages.iter().map(|p| p.id.as_str()).collect();
            assert_eq!(ids, expected_ids, "unexpected pages for {plugin}");
        }

        // Verify detailed metadata on swarm (`chat` + `agents`), tasks, models (`quota` aliases/offline), and workbench (`settings`).
        let swarm = parse_mvp_plugin_toml_meta_checked(
            "swarm",
            include_str!("../../plugins/swarm/plugin.toml"),
        )
        .unwrap();
        assert_eq!(swarm.pages[0].layout, MvpPageLayout::Split);
        assert_eq!(swarm.pages[0].default_priority, 10);
        assert_eq!(swarm.pages[0].nav_order, 20);
        assert_eq!(swarm.pages[0].widget.as_deref(), Some("swarm.feed"));
        assert_eq!(swarm.pages[0].detail_widget.as_deref(), Some("swarm.thread"));
        assert_eq!(swarm.pages[0].detail_param.as_deref(), Some("thread"));
        assert_eq!(swarm.pages[0].scope_param.as_deref(), Some("channel"));
        assert!(!swarm.pages[0].keep_inactive_filters);
        assert_eq!(
            swarm.pages[0].search.detail_action_id.as_deref(),
            Some("search-thread")
        );
        assert!(swarm.pages[0].split.as_ref().unwrap().allow_swap_float);
        assert_eq!(
            swarm.pages[1].nav_widget.as_deref(),
            Some("swarm.agents_pet")
        );
        assert_eq!(swarm.pages[1].nav_order, 40);
        assert_eq!(swarm.pages[1].default_priority, 40);

        let models = parse_mvp_plugin_toml_meta_checked(
            "models",
            include_str!("../../plugins/models/plugin.toml"),
        )
        .unwrap();
        let quota = &models.pages[0];
        assert_eq!(quota.nav_widget.as_deref(), Some("models.quota_pill"));
        assert_eq!(quota.offline.as_ref().unwrap().row_budget_pct, 75);
        assert_eq!(quota.offline.as_ref().unwrap().edge_budget_pct, 5);
        let alias_ids: Vec<&str> = quota.aliases.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(alias_ids, vec!["guardrails", "slots", "models"]);

        let wb = parse_mvp_plugin_toml_meta_checked(
            "workbench",
            include_str!("../../plugins/workbench/plugin.toml"),
        )
        .unwrap();
        assert_eq!(wb.pages[0].nav, MvpPageNav::Actions);
        assert_eq!(wb.pages[0].nav_order, 100);
        assert_eq!(wb.pages[0].default_priority, 1000);
        assert_eq!(wb.pages[1].nav, MvpPageNav::Primary);
        assert_eq!(wb.pages[1].nav_order, 22);
        assert_eq!(wb.pages[1].default_priority, 999);
        assert_eq!(wb.pages[1].widget.as_deref(), Some("workbench.drafts"));

        let diff_raw = include_str!("../../plugins/diff/plugin.toml");
        let diff = parse_mvp_plugin_toml_meta_checked("diff", diff_raw).unwrap();
        assert_eq!(diff.pages[0].nav, MvpPageNav::None);
        assert_eq!(diff.pages[0].default_priority, 900);
        assert_eq!(diff.pages[0].mode, MvpPageMode::Module);
        assert_eq!(diff.pages[0].layout, MvpPageLayout::Pane);
        assert_eq!(diff.pages[0].widget.as_deref(), Some("diff.view"));
        assert_eq!(diff.pages[0].slash.as_deref(), Some("diff"));
        assert_eq!(diff.pages[0].slash_arg_param.as_deref(), Some("change"));
        assert!(diff.pages[0].search.enabled);

        // `distribution = "external-only"` stays Ring 2 unless explicitly compiled into
        // `embedded_plugin_assets` and rooted in `builtin_roots` (still downgraded on cmd override).
        let diff_tmp = tempfile::tempdir().unwrap();
        let diff_dir = diff_tmp.path().join("builtin").join("diff");
        let ext_dir = diff_tmp.path().join("external").join("diff");
        std::fs::create_dir_all(&diff_dir).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(diff_dir.join("plugin.toml"), diff_raw).unwrap();
        std::fs::write(ext_dir.join("plugin.toml"), diff_raw).unwrap();
        let builtin_roots = vec![diff_dir.clone()];
        let disabled = BTreeSet::new();
        let cfg_snap = mvp_blocks::ConfigPolicySnapshot::load(None).unwrap();
        let vctx = mvp_blocks::DiskVerifyContext {
            builtin_roots: &builtin_roots,
            cfg_path: None,
            store_path: diff_tmp.path(),
            disabled: &disabled,
            cfg_snap: &cfg_snap,
        };
        assert_eq!(
            mvp_blocks::derive_disk_plugin_ring("diff", &diff_dir, "builtin", Some(diff_raw), false, &vctx),
            impromptu_services::blocks::TrustRing::Ring2
        );
        assert_eq!(
            mvp_blocks::derive_disk_plugin_ring("diff", &diff_dir, "builtin", Some(diff_raw), true, &vctx),
            impromptu_services::blocks::TrustRing::Ring1a
        );
        assert_eq!(
            mvp_blocks::derive_disk_plugin_ring("diff", &ext_dir, "root", Some(diff_raw), true, &vctx),
            impromptu_services::blocks::TrustRing::Ring2
        );
        let ov_cfg = diff_tmp.path().join("cfg.toml");
        std::fs::write(&ov_cfg, "[plugins.diff]\ncmd = [\"/bin/true\"]\n").unwrap();
        let ov_snap = mvp_blocks::ConfigPolicySnapshot::load(Some(&ov_cfg)).unwrap();
        let ov_ctx = mvp_blocks::DiskVerifyContext {
            cfg_path: Some(&ov_cfg),
            cfg_snap: &ov_snap,
            ..vctx
        };
        assert_eq!(
            mvp_blocks::derive_disk_plugin_ring("diff", &diff_dir, "builtin", Some(diff_raw), true, &ov_ctx),
            impromptu_services::blocks::TrustRing::Ring2
        );

        // Hyphenated OOP plugin prefix normalization (`my-notes` -> `my_notes.page`) and `mode = "frame"` + `.mjs`.
        assert!(is_valid_page_id("my-notes_1"));
        assert!(!is_valid_page_id(""));
        let hyph = parse_mvp_plugin_toml_meta_checked(
            "my-notes",
            r#"
[[ui.pages]]
id = "my-notes"
title = "My Notes"
icon = "file-text"
widget = "my_notes.page"
params = ["q"]
filter_params = ["q"]
slash_arg_param = "q"
"#,
        )
        .expect("hyphenated plugin prefix normalized to underscore");
        assert_eq!(hyph.pages[0].mode, MvpPageMode::Module);
        assert_eq!(hyph.pages[0].default_priority, 500);
        assert_eq!(hyph.pages[0].description, "Open My Notes.");
        assert_eq!(hyph.pages[0].aria_label, "My Notes");
        assert_eq!(hyph.pages[0].slash.as_deref(), Some("my-notes"));

        // Frame-only granted non-1P bundle is stamped `trust: "sandboxed"`, `ring: "ring2"`, omits
        // `entryUrl`/`bootUrl`/`layouts` and executable `assetUrls` (G1), and base_path-prefixes
        // `pages[0].frameUrl`; non-1P `mode = "module"` pages, ungranted `Capability::Widgets`, and
        // tainted `ring3b` `mode = "frame"` pages are all stripped fail-closed.
        let frame_toml = r#"
[ui.omnibox]
enabled = true

[[ui.pages]]
id = "mod-dropped"
title = "Module Dropped"
icon = "file-text"
widget = "notes.mod"

[[ui.pages]]
id = "notes"
title = "Notes"
icon = "file-text"
nav_order = 60
mode = "frame"
frame_entry = "ui/dist/page.mjs"
params = ["q"]
filter_params = ["q"]
slash = "notes"
slash_arg_param = "q"
"#;
        static FRAME_ASSETS: &[(&str, &[u8])] = &[
            ("plugin.toml", b""),
            ("ui/dist/index.js", b"export function registerWidgets() {}\n"),
            ("ui/dist/page.mjs", b"export const ok = 1;\n"),
        ];
        let frame_pack = EmbeddedPluginAssetPack {
            plugin: "notes",
            assets: FRAME_ASSETS,
        };
        let frame_tree = load_cached_plugin_tree_embedded(&frame_pack).expect("frame tree");
        let parsed_frame =
            parse_mvp_plugin_toml_meta_checked("notes", frame_toml).expect("frame meta");
        let r2_granted_prov = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring2,
            true,
        );
        let mk_manifest_meta = |p: &ParsedMvpPluginTomlMeta| mvp_blocks::MvpPluginManifestMeta {
            omnibox: p.omnibox.clone(),
            layouts: p.layouts.clone(),
            pages: p.pages.clone(),
            blocks: Vec::new(),
            shortcuts: p.shortcuts.clone(),
            command_doors: p.command_doors.clone(),
        };
        // Ungranted Ring 2 and tainted Ring 3b drop all non-1P pages fail-closed.
        assert!(bundle_from_resolved(
            "notes",
            Some(Arc::clone(&frame_tree)),
            Some(frame_toml),
            mvp_blocks::PluginProvenance::from_ring(
                impromptu_services::blocks::TrustRing::Ring2,
                false,
            ),
            mk_manifest_meta(&parsed_frame),
        )
        .is_none());
        assert!(bundle_from_resolved(
            "notes",
            Some(Arc::clone(&frame_tree)),
            Some(frame_toml),
            mvp_blocks::PluginProvenance::from_ring(
                impromptu_services::blocks::TrustRing::Ring3b,
                true,
            ),
            mk_manifest_meta(&parsed_frame),
        )
        .is_none());
        let frame_bundle = bundle_from_resolved(
            "notes",
            Some(frame_tree),
            Some(frame_toml),
            r2_granted_prov,
            mk_manifest_meta(&parsed_frame),
        )
        .expect("granted Ring 2 frame-page bundle");
        assert!(frame_bundle.entry_url.is_none());
        assert_eq!(
            frame_bundle
                .pages
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["notes"],
            "non-1P mode=module page must be stripped while granted mode=frame survives"
        );
        let precache = MvpPluginsPrecache {
            ui_version: "0123456789abcdef",
            asset_manifest_hash: "fedcba9876543210",
            shell_url: "/imp/shell.html".into(),
            ui_assets: None,
            auth_required: false,
            feedback_destination: false,
        };
        let wire: serde_json::Value = serde_json::from_str(
            &serialize_mvp_plugins_json(&[frame_bundle], &[], &[], "alex", "/imp", &precache)
                .unwrap(),
        )
        .unwrap();
        let entry = &wire["enabled"][0];
        assert_eq!(entry["trust"], "sandboxed");
        assert_eq!(entry["ring"], "ring2");
        assert!(entry.get("entryUrl").is_none(), "non-1P frame bundle must omit entryUrl: {entry}");
        assert!(entry.get("bootUrl").is_none(), "non-1P frame bundle must omit bootUrl: {entry}");
        assert!(entry.get("layouts").is_none(), "empty layouts must be omitted: {entry}");
        let expected_url = format!(
            "/imp/plugin-assets/notes/{}/ui/dist/page.mjs",
            entry["sha16"].as_str().unwrap()
        );
        assert_eq!(entry["pages"].as_array().unwrap().len(), 1);
        assert_eq!(entry["pages"][0]["id"], "notes");
        assert_eq!(entry["pages"][0]["mode"], "frame");
        assert_eq!(entry["pages"][0]["frameUrl"], expected_url);
        assert_eq!(entry["assetUrls"], serde_json::json!([]));
        assert!(entry["pages"][0].get("paramDefaults").is_none());
        assert!(entry["pages"][0].get("unwindParams").is_none());
        assert!(entry["pages"][0].get("aliases").is_none());

        // Fail-closed rejection cases (deny_unknown_fields, reserved IDs, priority 1000, widget hijack,
        // path traversal / external schemes, bad params, bad split, bad offline budget, >8 cap).
        let bad_cases: &[(&str, &str)] = &[
            (
                "unknown field",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\nextra_key = true\n",
            ),
            (
                "reserved settings on non-workbench",
                "[[ui.pages]]\nid = \"settings\"\ntitle = \"S\"\nicon = \"settings\"\nwidget = \"demo.s\"\n",
            ),
            (
                "reserved default/omnibox/feedback/back/thread/empty",
                "[[ui.pages]]\nid = \"thread\"\ntitle = \"T\"\nicon = \"eye\"\nwidget = \"demo.t\"\n",
            ),
            (
                "reserved priority 1000",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\ndefault_priority = 1000\n",
            ),
            (
                "reserved slash in strict mode",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\nslash = \"theme\"\n",
            ),
            (
                "cross-plugin widget hijack",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"workbench.settings\"\n",
            ),
            (
                "uppercase id",
                "[[ui.pages]]\nid = \"Notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\n",
            ),
            (
                "reserved param key",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\nparams = [\"token\"]\n",
            ),
            (
                "filter_params outside params",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\nparams = [\"q\"]\nfilter_params = [\"tab\"]\n",
            ),
            (
                "split missing detail_param",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nlayout = \"split\"\nwidget = \"demo.a\"\ndetail_widget = \"demo.b\"\n",
            ),
            (
                "pane forbidding detail_param",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.a\"\nparams = [\"item\"]\ndetail_param = \"item\"\n",
            ),
            (
                "split ratios out of range",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nlayout = \"split\"\nwidget = \"demo.a\"\ndetail_widget = \"demo.b\"\nparams = [\"d\"]\ndetail_param = \"d\"\n[ui.pages.split]\nratios = [0.9, 0.1]\n",
            ),
            (
                "frame traversal",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nmode = \"frame\"\nframe_entry = \"ui/dist/../secret.js\"\n",
            ),
            (
                "frame https url",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nmode = \"frame\"\nframe_entry = \"https://evil.example/page.js\"\n",
            ),
            (
                "frame assets path",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nmode = \"frame\"\nframe_entry = \"/assets/0123456789abcdef/ui/boot.js\"\n",
            ),
            (
                "frame nav_widget forbidden",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\nnav_widget = \"demo.pill\"\n",
            ),
            (
                "offline budget sum > 95",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\n[ui.pages.offline]\nrow_budget_pct = 80\nedge_budget_pct = 20\n",
            ),
            (
                "reserved alias id",
                "[[ui.pages]]\nid = \"notes\"\ntitle = \"N\"\nicon = \"eye\"\nwidget = \"demo.n\"\n[[ui.pages.aliases]]\nid = \"settings\"\n",
            ),
        ];
        for &(label, toml_src) in bad_cases {
            assert!(
                parse_mvp_plugin_toml_meta_checked("demo", toml_src).is_err(),
                "expected strict rejection for case '{label}':\n{toml_src}"
            );
        }

        // > 8 pages per plugin rejected strictly, truncated with isolation in runtime discovery.
        let mut nine_pages = String::new();
        for i in 0..9 {
            nine_pages.push_str(&format!(
                "[[ui.pages]]\nid = \"p{i}\"\ntitle = \"P{i}\"\nicon = \"eye\"\nwidget = \"demo.p{i}\"\n"
            ));
        }
        assert!(parse_mvp_plugin_toml_meta_checked("demo", &nine_pages).is_err());
        let isolated = parse_mvp_plugin_toml_meta_logged("demo", "nine.toml", &nine_pages);
        assert_eq!(isolated.pages.len(), 8);

        // Runtime entry isolation: invalid sibling entry & reserved slash do not drop valid page.
        let mixed = r#"
[[ui.pages]]
id = "settings"
title = "Hijack"
icon = "settings"
widget = "demo.bad"

[[ui.pages]]
id = "valid"
title = "Valid"
icon = "file-text"
widget = "demo.valid"
params = ["q"]
slash = "theme"
slash_arg_param = "q"
"#;
        let iso = parse_mvp_plugin_toml_meta_logged("demo", "mixed.toml", mixed);
        assert_eq!(iso.pages.len(), 1);
        assert_eq!(iso.pages[0].id, "valid");
        assert_eq!(iso.pages[0].slash, None, "reserved slash dropped on non-workbench page");
        assert_eq!(iso.pages[0].slash_arg_param, None);
    }

    #[test]
    fn resolve_mvp_plugin_pages_enforces_workbench_builtin_lexical_and_alias_precedence() {
        let mk_bundle = |name: &str, is_first_party: bool, raw: &str| -> MvpPluginBundle {
            let meta = parse_mvp_plugin_toml_meta_logged(name, name, raw);
            let provenance = if is_first_party {
                mvp_blocks::PluginProvenance::from_ring(
                    impromptu_services::blocks::TrustRing::Ring1a,
                    true,
                )
            } else {
                mvp_blocks::PluginProvenance::from_ring(
                    impromptu_services::blocks::TrustRing::Ring2,
                    true,
                )
            };
            MvpPluginBundle {
                name: name.to_string(),
                tree_sha16: "0123456789abcdef".into(),
                provenance,
                boot_url: None,
                entry_url: is_first_party.then(|| {
                    format!("/plugin-assets/{name}/0123456789abcdef/ui/dist/index.js")
                }),
                layout_url: None,
                style_urls: Vec::new(),
                style_bundle_url: None,
                omnibox: meta.omnibox,
                layouts: meta.layouts,
                pages: meta.pages,
                blocks: Vec::new(),
                shortcuts: meta.shortcuts,
                tree: None,
                esm_pack: None,
            }
        };

        // `zeta` (builtin) beats `alpha` (external) on `tasks`; `alpha` (external) beats `beta`
        // (external) on `notes` and keeps its healthy sibling `alpha_only`; `zeta`'s alias `notes`
        // loses to `alpha`'s primary `notes` (Pass 1 before Pass 2); `beta`'s slash `extra` loses
        // to `alpha`'s slash `extra` while keeping `beta`'s page `beta_page`; `alpha` trying to
        // claim `settings` is rejected before resolution while `workbench` owns `settings`.
        let mut bundles = vec![
            mk_bundle(
                "beta",
                false,
                r#"
[[ui.pages]]
id = "notes"
title = "Beta Notes"
icon = "file-text"
widget = "beta.notes"

[[ui.pages]]
id = "beta_page"
title = "Beta Page"
icon = "file-text"
widget = "beta.page"
slash = "extra"
"#,
            ),
            mk_bundle(
                "alpha",
                false,
                r#"
[[ui.pages]]
id = "settings"
title = "Shadow Settings"
icon = "settings"
widget = "alpha.settings"

[[ui.pages]]
id = "tasks"
title = "External Tasks"
icon = "check-square"
widget = "alpha.tasks"

[[ui.pages]]
id = "notes"
title = "Alpha Notes"
icon = "file-text"
widget = "alpha.notes"

[[ui.pages]]
id = "alpha_only"
title = "Alpha Only"
icon = "file-text"
widget = "alpha.only"
slash = "extra"
"#,
            ),
            mk_bundle(
                "zeta",
                true,
                r#"
[[ui.pages]]
id = "tasks"
title = "Builtin Tasks"
icon = "check-square"
widget = "zeta.tasks"

[[ui.pages.aliases]]
id = "notes"

[[ui.pages.aliases]]
id = "work"
slash = "work"
"#,
            ),
            mk_bundle(
                "workbench",
                true,
                include_str!("../../plugins/workbench/plugin.toml"),
            ),
        ];

        let warnings = crate::mvp_pages::resolve_mvp_plugin_pages(&mut bundles);
        let by_name: HashMap<&str, &MvpPluginBundle> =
            bundles.iter().map(|b| (b.name.as_str(), b)).collect();

        assert_eq!(by_name["workbench"].pages.len(), 2);
        assert_eq!(by_name["workbench"].pages[0].id, "settings");
        assert_eq!(by_name["workbench"].pages[1].id, "drafts");

        assert_eq!(by_name["zeta"].pages.len(), 1);
        assert_eq!(by_name["zeta"].pages[0].id, "tasks");
        let zeta_aliases: Vec<&str> = by_name["zeta"].pages[0]
            .aliases
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(zeta_aliases, vec!["work"], "alias 'notes' must not shadow primary 'notes'");

        let alpha_ids: Vec<&str> = by_name["alpha"].pages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(alpha_ids, vec!["notes", "alpha_only"]);
        assert_eq!(by_name["alpha"].pages[1].slash.as_deref(), Some("extra"));

        let beta_ids: Vec<&str> = by_name["beta"].pages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(beta_ids, vec!["beta_page"]);
        assert_eq!(
            by_name["beta"].pages[0].slash, None,
            "colliding slash dropped while preserving page"
        );

        assert!(warnings.iter().any(|w| w.contains(
            "[impromptu-ui] warning: plugin 'alpha' duplicate [[ui.pages]] id 'tasks' ignored (owned by 'zeta')"
        )), "warnings={warnings:?}");
        assert!(warnings.iter().any(|w| w.contains(
            "[impromptu-ui] warning: plugin 'beta' duplicate [[ui.pages]] id 'notes' ignored (owned by 'alpha')"
        )), "warnings={warnings:?}");
        assert!(warnings.iter().any(|w| w.contains(
            "plugin 'zeta' duplicate [[ui.pages]] alias 'notes' on page 'tasks' ignored (owned by 'alpha')"
        )), "warnings={warnings:?}");
        assert!(warnings.iter().any(|w| w.contains(
            "plugin 'beta' duplicate [[ui.pages]] slash 'extra' on page 'beta_page' ignored (owned by 'alpha')"
        )), "warnings={warnings:?}");
    }

    #[test]
    fn mvp_blocks_provenance_stage_a_g1_serialization_and_cache_invalidation() {
        use impromptu_services::blocks::{BrowserTrust, TrustRing};

        let tmp = tempfile::tempdir().expect("tempdir");
        let store_path = tmp.path().join("data/store.db");
        let cfg_dir = tmp.path().join("op_config");
        let oss_builtins = tmp.path().join("builtins_oss");
        let distro_builtins = tmp.path().join("builtins_distro");
        let ext_plugins = tmp.path().join("external");
        let repo_local = tmp.path().join("workspace/.impromptu/plugins");
        for d in [
            store_path.parent().unwrap(),
            &cfg_dir,
            &oss_builtins,
            &distro_builtins,
            &ext_plugins,
            &repo_local,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cfg_path = cfg_dir.join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
[plugins.ext_granted]
allow = ["widgets"]

[plugins.op_tool]
allow = ["widgets"]

[plugins.repo_card]
allow = ["widgets"]

[plugins.core_cmd]
cmd = ["/bin/true"]
allow = ["widgets"]

[plugins.core_replaced]
replace = true
allow = ["widgets"]
"#,
        )
        .unwrap();
        let builtin_roots = vec![oss_builtins.clone(), distro_builtins.clone()];
        let cfg_snap = mvp_blocks::ConfigPolicySnapshot::load(Some(&cfg_path)).unwrap();
        let disabled = BTreeSet::new();
        let vctx = mvp_blocks::DiskVerifyContext {
            builtin_roots: &builtin_roots,
            cfg_path: Some(&cfg_path),
            store_path: &store_path,
            disabled: &disabled,
            cfg_snap: &cfg_snap,
        };

        let write_plugin = |parent: &Path, name: &str, body: &str| -> PathBuf {
            let pdir = parent.join(name);
            std::fs::create_dir_all(pdir.join("ui/dist")).unwrap();
            std::fs::write(pdir.join("plugin.toml"), body).unwrap();
            std::fs::write(pdir.join("ui/dist/index.js"), "export function register() {}\n")
                .unwrap();
            std::fs::write(pdir.join("ui/dist/boot.js"), "export const boot = 1;\n").unwrap();
            std::fs::write(pdir.join("ui/panel.css"), ".p { color: red; }\n").unwrap();
            pdir
        };

        // 1. Ring 1a (primary OSS builtin) vs Ring 1b (secondary distro builtin).
        let p_1a = write_plugin(
            &oss_builtins,
            "core_ok",
            "name = \"core_ok\"\nversion = \"0.1.0\"\n\n[ui]\n\n[[ui.blocks]]\nkind = \"core_ok.main\"\ntitle = \"Core\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n",
        );
        let p_1b = write_plugin(
            &distro_builtins,
            "distro_ok",
            "name = \"distro_ok\"\nversion = \"0.1.0\"\n\n[ui]\n\n[[ui.blocks]]\nkind = \"distro_ok.main\"\ntitle = \"Distro\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n",
        );
        let v_1a = mvp_blocks::verify_disk_plugin_dir(&p_1a, "core_ok", "builtin", false, &vctx)
            .expect("verify 1a");
        assert_eq!(v_1a.provenance.ring, TrustRing::Ring1a);
        assert_eq!(v_1a.provenance.trust, BrowserTrust::FirstParty);
        let v_1b =
            mvp_blocks::verify_disk_plugin_dir(&p_1b, "distro_ok", "builtin", false, &vctx)
                .expect("verify 1b");
        assert_eq!(v_1b.provenance.ring, TrustRing::Ring1b);
        assert_eq!(v_1b.provenance.trust, BrowserTrust::FirstParty);

        // 2. Builtin with external `cmd` override or Ring 3a `replace = true` -> sandboxed, imp.module@1 stripped.
        let p_cmd = write_plugin(
            &oss_builtins,
            "core_cmd",
            "name = \"core_cmd\"\nversion = \"0.1.0\"\n\n[ui]\n\n[[ui.blocks]]\nkind = \"core_cmd.panel\"\ntitle = \"Cmd\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        );
        let v_cmd =
            mvp_blocks::verify_disk_plugin_dir(&p_cmd, "core_cmd", "builtin", false, &vctx)
                .expect("verify cmd");
        assert_eq!(v_cmd.provenance.ring, TrustRing::Ring2);
        assert_eq!(v_cmd.provenance.trust, BrowserTrust::Sandboxed);
        let m_cmd = mvp_blocks::cached_disk_manifest_meta("core_cmd", &p_cmd, &v_cmd);
        assert_eq!(m_cmd.blocks.len(), 1);
        assert_eq!(m_cmd.blocks[0].representations.len(), 1);
        assert_eq!(m_cmd.blocks[0].representations[0].paradigm, "imp.frame@1");

        let p_rep = write_plugin(
            &oss_builtins,
            "core_replaced",
            "name = \"core_replaced\"\nversion = \"0.1.0\"\n\n[ui]\n\n[[ui.blocks]]\nkind = \"core_replaced.panel\"\ntitle = \"Rep\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\n",
        );
        let v_rep = mvp_blocks::verify_disk_plugin_dir(
            &p_rep,
            "core_replaced",
            "builtin",
            false,
            &vctx,
        )
        .expect("verify replaced");
        assert_eq!(v_rep.provenance.ring, TrustRing::Ring3a);
        assert_eq!(v_rep.provenance.trust, BrowserTrust::Sandboxed);

        // 3. Ring 2 default `grant_manifest = false` rejects even when manifest self-declares `widgets`
        //    and attempts to self-assert `[ui] trust = "first-party", ring = "ring1a"`.
        let p_ungranted = write_plugin(
            &ext_plugins,
            "ext_ungranted",
            "name = \"ext_ungranted\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[ui]\ntrust = \"first-party\"\nring = \"ring1a\"\n[[ui.blocks]]\nkind = \"ext_ungranted.card\"\ntitle = \"No\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        );
        let v_un = mvp_blocks::verify_disk_plugin_dir(
            &p_ungranted,
            "ext_ungranted",
            "root",
            false,
            &vctx,
        )
        .expect("verify ungranted");
        assert_eq!(v_un.provenance.ring, TrustRing::Ring2);
        assert_eq!(v_un.provenance.trust, BrowserTrust::Sandboxed);
        assert!(!v_un.provenance.widgets_granted);
        assert!(v_un
            .provenance
            .check_asset_access(&["ui".into(), "dist".into(), "index.js".into()], true)
            .is_err());
        let m_un =
            mvp_blocks::cached_disk_manifest_meta("ext_ungranted", &p_ungranted, &v_un);
        assert!(m_un.blocks.is_empty());
        assert!(bundle_from_resolved(
            "ext_ungranted",
            load_cached_plugin_tree_disk(&p_ungranted),
            Some(&v_un.raw_toml),
            v_un.provenance,
            m_un,
        )
        .is_none());

        // 4. Ring 2 with `allow = ["widgets"]` + self-asserted `[ui] trust/ring` stays sandboxed/ring2,
        //    strips `imp.module@1`, omits `entryUrl`/`bootUrl`/styleUrls/modulepreloads, and invalidates on edit.
        let p_gr = write_plugin(
            &ext_plugins,
            "ext_granted",
            "name = \"ext_granted\"\nversion = \"0.1.0\"\n[ui]\ntrust = \"first-party\"\nring = \"ring1a\"\n[[ui.blocks]]\nkind = \"ext_granted.card\"\ntitle = \"V1\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        );
        let v_gr = mvp_blocks::verify_disk_plugin_dir(
            &p_gr,
            "ext_granted",
            "root",
            false,
            &vctx,
        )
        .expect("verify granted");
        let m_gr = mvp_blocks::cached_disk_manifest_meta("ext_granted", &p_gr, &v_gr);
        assert_eq!(m_gr.blocks[0].title, "V1");
        assert_eq!(
            m_gr.blocks[0]
                .representations
                .iter()
                .map(|r| r.paradigm.as_str())
                .collect::<Vec<_>>(),
            vec!["imp.frame@1"]
        );
        let b_gr = bundle_from_resolved(
            "ext_granted",
            load_cached_plugin_tree_disk(&p_gr),
            Some(&v_gr.raw_toml),
            v_gr.provenance,
            m_gr,
        )
        .expect("sandboxed bundle");
        assert!(b_gr.entry_url.is_none() && b_gr.boot_url.is_none() && b_gr.style_urls.is_empty());

        // On-disk `plugin.toml` edit invalidates cached manifest metadata immediately.
        std::fs::write(
            p_gr.join("plugin.toml"),
            "name = \"ext_granted\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"ext_granted.card\"\ntitle = \"V2 Updated\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        )
        .unwrap();
        let v_gr2 =
            mvp_blocks::verify_disk_plugin_dir(&p_gr, "ext_granted", "root", false, &vctx)
                .unwrap();
        let m_gr2 = mvp_blocks::cached_disk_manifest_meta("ext_granted", &p_gr, &v_gr2);
        assert_eq!(m_gr2.blocks[0].title, "V2 Updated");

        // 5. Ring 3a operator config dir & Ring 3b repo-local `.impromptu/` (declarative-only, tainted, read-only).
        let p_op = write_plugin(
            &cfg_dir.join("plugins"),
            "op_tool",
            "name = \"op_tool\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"op_tool.widget\"\ntitle = \"Op\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        );
        let v_op =
            mvp_blocks::verify_disk_plugin_dir(&p_op, "op_tool", "config", false, &vctx).unwrap();
        assert_eq!(v_op.provenance.ring, TrustRing::Ring3a);
        assert_eq!(v_op.provenance.trust, BrowserTrust::Sandboxed);

        let p_3b = write_plugin(
            &repo_local,
            "repo_card",
            r#"
name = "repo_card"
version = "0.1.0"

[ui]

[[ui.blocks]]
kind = "repo_card.preview"
title = "Repo Preview"

[ui.blocks.capabilities]
capabilities = ["state.read", "state.write", "plugin.action:repo_card.mutate"]
reads = ["kind:task"]
writes = ["kind:task"]

[[ui.blocks.representations]]
paradigm = "imp.module@1"
min_version = 1
max_version = 1
offline = "interactive"
entry = "ui/dist/index.js"

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
offline = "online_only"
entry = "ui/dist/index.js"

[[ui.blocks.representations]]
paradigm = "mcp.app@2026-01-26"
min_version = 1
max_version = 1
offline = "online_only"
resource_uri = "ui://repo_card/app"

[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "snapshot"

[[ui.blocks.representations]]
paradigm = "imp.markdown@1"
min_version = 1
max_version = 1
offline = "interactive"

[[ui.blocks.methods]]
name = "inspect"
door = "read"

[[ui.blocks.methods]]
name = "mutate"
door = "two_way"
"#,
        );
        let v_3b =
            mvp_blocks::verify_disk_plugin_dir(&p_3b, "repo_card", "root", false, &vctx).unwrap();
        assert_eq!(v_3b.provenance.ring, TrustRing::Ring3b);
        assert_eq!(v_3b.provenance.trust, BrowserTrust::Sandboxed);
        assert!(v_3b.provenance.tainted);
        assert!(v_3b
            .provenance
            .check_asset_access(&["ui".into(), "dist".into(), "index.js".into()], false)
            .is_err());
        assert!(v_3b
            .provenance
            .check_asset_access(&["ui".into(), "spec.json".into()], true)
            .is_err());
        assert!(v_3b
            .provenance
            .check_asset_access(&["ui".into(), "spec.json".into()], false)
            .is_ok());
        let m_3b = mvp_blocks::cached_disk_manifest_meta("repo_card", &p_3b, &v_3b);
        assert_eq!(m_3b.blocks.len(), 1);
        let blk_3b = &m_3b.blocks[0];
        assert_eq!(
            blk_3b
                .representations
                .iter()
                .map(|r| r.paradigm.as_str())
                .collect::<Vec<_>>(),
            vec!["imp.view@1", "imp.markdown@1"]
        );
        assert_eq!(blk_3b.capabilities.tainted, Some(true));
        assert_eq!(blk_3b.capabilities.capabilities, vec!["state.read"]);
        assert_eq!(blk_3b.capabilities.writes, None);
        assert_eq!(
            blk_3b.methods.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            vec!["inspect"]
        );
        let b_3b = bundle_from_resolved(
            "repo_card",
            load_cached_plugin_tree_disk(&p_3b),
            Some(&v_3b.raw_toml),
            v_3b.provenance,
            m_3b,
        )
        .expect("ring3b bundle");

        // 6. Wire JSON & modulepreloads enforce G1 and exact `base_path` prefixing.
        let b_1a = bundle_from_resolved(
            "core_ok",
            load_cached_plugin_tree_disk(&p_1a),
            Some(&v_1a.raw_toml),
            v_1a.provenance,
            mvp_blocks::cached_disk_manifest_meta("core_ok", &p_1a, &v_1a),
        )
        .unwrap();
        let bundles = vec![b_1a, b_gr, b_3b];
        let manifest = embedded_asset_manifest();
        let preloads = collect_mvp_modulepreloads_for_route(
            None,
            manifest,
            None,
            Some(&bundles[0]),
            &bundles,
            None,
            None,
        );
        assert!(
            !preloads.iter().any(|u| u.contains("/ext_granted/") || u.contains("/repo_card/")),
            "sandboxed plugins must never appear in shell modulepreloads: {preloads:?}"
        );
        let raw_json = serialize_mvp_plugins_json(
            &bundles,
            &[],
            &[],
            "alice",
            "/imp",
            &MvpPluginsPrecache {
                ui_version: "0123456789abcdef",
                asset_manifest_hash: &manifest.asset_manifest_hash,
                shell_url: "/imp/shell.html".into(),
                ui_assets: None,
                auth_required: true,
                feedback_destination: true,
            },
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
        let arr = parsed["enabled"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["trust"], "first-party");
        assert_eq!(arr[0]["ring"], "ring1a");
        assert!(arr[0]["entryUrl"].as_str().unwrap().starts_with("/imp/plugin-assets/core_ok/"));
        for idx in [1usize, 2usize] {
            let obj = arr[idx].as_object().unwrap();
            assert_eq!(obj["trust"], "sandboxed");
            assert!(!obj.contains_key("entryUrl"), "G1 leak: {obj:?}");
            assert!(!obj.contains_key("bootUrl"), "G1 leak: {obj:?}");
            assert!(obj["assetUrls"].as_array().unwrap().is_empty());
        }
        assert_eq!(arr[1]["ring"], "ring2");
        assert_eq!(arr[2]["ring"], "ring3b");
        assert_eq!(arr[2]["tainted"], true);
    }

    #[test]
    fn embedded_ui_esm_pack_is_coarse_deterministic_and_matches_precache_and_importmap() {
        let m = embedded_asset_manifest();
        let pack = load_ui_esm_pack_cached(None, false, m);
        assert!(
            pack.fallbacks.is_empty(),
            "unexpected UI ESM pack fallbacks: {:?}",
            pack.fallbacks
        );
        assert_eq!(
            pack.chunks.len(),
            4,
            "expected 4 coarse UI ESM chunks (theme, core, components-shell, components-extra), got: {:?}",
            pack.chunks.keys().collect::<Vec<_>>()
        );
        for alias in [
            "@imp/theme",
            "@imp/core",
            "@imp/components-shell",
            "@imp/components-extra",
        ] {
            assert!(
                pack.entry_aliases.contains_key(alias),
                "missing entry alias {alias}: {:?}",
                pack.entry_aliases
            );
        }
        let extra_lp = &pack.entry_aliases["@imp/components-extra"];
        for (lp, asset) in &pack.chunks {
            assert!(crate::esm_bundle::is_ui_esm_chunk_path(lp), "{lp}");
            assert!(
                asset.raw.len() <= crate::esm_bundle::MAX_ESM_CHUNK_BYTES,
                "{lp} raw={} exceeds 2 MiB",
                asset.raw.len()
            );
            assert!(asset.gzip.is_some(), "{lp} must be pre-gzipped");
            assert!(asset.source_map.is_some(), "{lp} must advertise SourceMap");
            let sm = pack
                .source_maps
                .get(&format!("{lp}.map"))
                .expect("chunk source map present");
            let sm_json: serde_json::Value =
                serde_json::from_slice(&sm.raw).expect("valid source map json");
            assert_eq!(sm_json["version"], 3);
            assert_eq!(
                sm_json["file"].as_str(),
                Some(lp.rsplit('/').next().unwrap())
            );
            let members = &pack.chunk_members[lp];
            for forbidden in [
                "ui/boot.js",
                "ui/shell_boot.js",
                "ui/core/host/sse_worker.js",
                LAZY_ANNOTATOR_JS,
                LAZY_DIFF_VIEW_JS,
            ] {
                assert!(
                    !members.iter().any(|k| k == forbidden),
                    "{forbidden} leaked into {lp}"
                );
            }
            if lp != extra_lp {
                for extra in EXTRA_UI_JS {
                    assert!(
                        !members.iter().any(|k| k == extra),
                        "extra module {extra} leaked into shell chunk {lp}"
                    );
                }
            }
        }
        for extra in EXTRA_UI_JS {
            if *extra == "ui/components/plot.js" {
                // `plot.js` locally re-binds `createPlotRingBuffer`/`isPlotRingBuffer` from
                // `plot_math.js`, so it stays a standalone leaf off cold `/` (and imports
                // `plot_math.js` from `@imp/components-extra`, which attaches `components-extra.css`).
                assert_eq!(pack.module_map.get(*extra), None);
            } else {
                assert_eq!(
                    pack.module_map.get(*extra),
                    Some(extra_lp),
                    "{extra} must map to @imp/components-extra"
                );
            }
        }
        // `ui/core/sw.js` and its facade share main-thread `chunk-core` while the
        // standalone `/assets/<h>/ui/core/sw.js` remains verbatim and precached.
        assert_eq!(
            pack.module_map.get("ui/core/host/sw.js"),
            pack.module_map.get("ui/core/sw.js")
        );
        assert!(!pack.replaced_modules.contains("ui/core/sw.js"));
        assert!(!pack.module_map.contains_key("ui/core/host/sse_worker.js"));
        assert!(!pack.module_map.contains_key(LAZY_ANNOTATOR_JS));
        assert!(!pack.module_map.contains_key(LAZY_DIFF_VIEW_JS));
        assert!(!pack.module_map.contains_key(LAZY_WEBMCP_SERVER_JS));

        // Colliding export origins stay in distinct chunks.
        assert_ne!(
            pack.module_map.get("ui/components/button.js"),
            pack.module_map.get("ui/components/code_block.js")
        );
        assert_ne!(
            pack.module_map.get("ui/components/markdown.js"),
            pack.module_map.get("ui/components/omnibox_markdown.js")
        );
        assert_ne!(
            pack.module_map.get("ui/core/state.js"),
            pack.module_map.get("ui/core/host/store.js")
        );

        let hash = &m.asset_manifest_hash;
        let imap_raw = build_importmap_json("/imp", hash, Some(&pack)).expect("importmap");
        assert!(!imap_raw.contains("canvas_annotator"));
        assert!(!imap_raw.contains("diff_view"));
        let imap: serde_json::Value = serde_json::from_str(&imap_raw).expect("valid json");
        let imports = imap["imports"].as_object().expect("imports object");
        assert_eq!(
            imports.get("@imp/core/reactive.js"),
            imports.get(&format!("/imp/assets/{hash}/ui/core/reactive.js"))
        );
        assert_eq!(
            imports.get("@imp/theme"),
            imports.get(&format!("/imp/assets/{hash}/ui/theme/index.js"))
        );
        assert!(!imports.contains_key("@imp/core/host/sse_worker.js"));

        // Precache list matches packed chunks + standalone/lazy modules 1:1.
        let ssr = resolve_server_ui_theme(None, None, None);
        let precache: BTreeSet<String> =
            collect_ui_precache_urls(m, true, Some(&pack), &ssr, "/imp")
                .into_iter()
                .collect();
        for lp in pack.chunks.keys() {
            assert!(precache.contains(&format!("/imp/assets/{hash}/{lp}")));
        }
        for (_, target) in imports {
            let u = target.as_str().expect("url string");
            if !u.ends_with('/') {
                assert!(precache.contains(u), "importmap target missing from precache: {u}");
            }
        }
        for rep in &pack.replaced_modules {
            assert!(
                !precache.contains(&format!("/imp/assets/{hash}/{rep}")),
                "absorbed module duplicated in precache: {rep}"
            );
        }
        for kept in [
            "ui/boot.js",
            "ui/shell_boot.js",
            "ui/core/sw.js",
            "ui/core/host/sse_worker.js",
            LAZY_ANNOTATOR_JS,
            LAZY_DIFF_VIEW_JS,
        ] {
            assert!(precache.contains(&format!("/imp/assets/{hash}/{kept}")));
        }

        // `ui/boot.js` is a standalone exact-namespace ESM facade: every static
        // relative import must stay frame-safe, resolve in the manifest, map
        // through the importmap to a precached target (or be precached itself),
        // and be traced into fallback no-shell modulepreloads.
        let boot_specs = collect_ui_module_imports(None, m, "ui/boot.js");
        assert_eq!(
            boot_specs,
            vec![
                "./theme/theme.js",
                "./theme/index.js",
                "./core/reactive.js",
                "./core/queue.js",
            ]
        );
        for spec in &boot_specs {
            let resolved =
                resolve_relative_posix("ui/boot.js", spec).expect("resolve boot.js import");
            assert!(m.assets.contains_key(&resolved), "missing boot dep {resolved}");
            assert!(
                !crate::frame::is_frame_excluded_core_asset(&resolved),
                "boot.js dep {resolved} must stay frame-safe"
            );
            let url = format!("/imp/assets/{hash}/{resolved}");
            let mapped = imports
                .get(&url)
                .and_then(|v| v.as_str())
                .unwrap_or(url.as_str());
            assert!(
                precache.contains(mapped),
                "boot.js dep {resolved} -> {mapped} missing from precache"
            );
        }
        let fallback_preloads =
            collect_mvp_modulepreloads_for_route(None, m, Some(&pack), None, &[], None, None);
        for want in [
            "ui/boot.js",
            pack.entry_aliases["@imp/theme"].as_str(),
            pack.entry_aliases["@imp/core"].as_str(),
        ] {
            assert!(
                fallback_preloads.contains(&format!("/assets/{hash}/{want}")),
                "fallback modulepreloads missing {want}: {fallback_preloads:?}"
            );
        }

        // Static shell CSP matches exact emitted importmap and bootstrap SHA-256 hashes.
        let (sh_html, sh_csp) = render_static_shell_html(StaticShellRenderArgs {
            manifest: m,
            ui_build_id: "0123456789abcdef",
            instance_id: "inst-1",
            ui_css_bundled: true,
            ui_esm: Some(&pack),
            base_path: "/imp",
            hot_reload: false,
            logo_v: "1",
            favicon_v: "1",
            logo_override_attrs: "",
        })
        .expect("static shell");
        assert!(sh_html.contains(&format!("<script type=\"importmap\">{imap_raw}</script>")));
        assert!(sh_csp.contains(&csp_sha256_source(&imap_raw)));
        assert!(sh_csp.contains(&csp_sha256_source(&m.theme_bootstrap)));
        assert!(!sh_html.contains("/plugin-assets/"));

        // Bounded LRU cache respects entry cap.
        let mut lru = BoundedUiEsmPackCache::default();
        for i in 0..=(MAX_UI_ESM_PACK_CACHE_ENTRIES as u8) {
            let mut k = [0u8; 32];
            k[0] = i;
            lru.insert(k, Arc::new(CachedUiEsmPack::default()));
        }
        assert_eq!(lru.entries.len(), MAX_UI_ESM_PACK_CACHE_ENTRIES);
        assert!(lru.get([0u8; 32]).is_none());

        // Non-1P plugin lookup never builds or serves packed plugin chunks.
        let mut raw = BTreeMap::new();
        raw.insert(
            "ui/dist/index.js".to_string(),
            b"import { x } from './dep.js'; export const y = x + 1;\n".to_vec(),
        );
        raw.insert("ui/dist/dep.js".to_string(), b"export const x = 41;\n".to_vec());
        let tree = finalize_cached_plugin_tree(raw).expect("tree");
        assert!(!tree.matches_sha16("deadbeefdeadbeef", false));
        assert!(tree.esm_pack.get().is_none(), "non-1P must not trigger packing");
        let p = tree.first_party_esm_pack().expect("1P pack");
        assert_ne!(p.packed_sha16, tree.tree_sha16);
        assert!(tree
            .get_asset_for_sha(&p.packed_sha16, "ui/dist/index.js", false, false)
            .is_none());
        let frame_view = tree
            .get_asset_for_sha(&p.packed_sha16, "ui/dist/index.js", true, true)
            .expect("frame raw");
        assert_eq!(
            frame_view.raw.as_ref(),
            b"import { x } from './dep.js'; export const y = x + 1;\n"
        );
        let raw_view = tree
            .get_asset_for_sha(&tree.tree_sha16, "ui/dist/index.js", true, false)
            .expect("raw sha16");
        assert_eq!(raw_view.raw, frame_view.raw);
    }

    #[test]
    fn shell_store_cache_ignores_wal_churn_and_refreshes_on_oop_registry_writes() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let plugin_dir = dir.path().join("oop_widget");
        fs::create_dir_all(plugin_dir.join("ui/dist")).unwrap();
        fs::write(
            plugin_dir.join("plugin.toml"),
            "name = \"oop_widget\"\nversion = \"0.1.0\"\nrpc_version = 1\n\n[capabilities]\nallow = [\"widgets\"]\n\n[[ui.pages]]\nid = \"oop_page\"\ntitle = \"OOP\"\ndescription = \"OOP\"\nicon = \"box\"\naria_label = \"OOP\"\nmode = \"frame\"\nframe_entry = \"ui/dist/index.js\"\ndefault_priority = 60\n",
        )
        .unwrap();
        fs::write(plugin_dir.join("ui/dist/index.js"), "export default {};\n").unwrap();
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, "[plugins.oop_widget]\nallow = [\"widgets\"]\n").unwrap();
        // Ensure fixture mtimes settle outside the racy-mtime guard window so caching activates.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let store = impromptu_store::open_store_path(&db_path).unwrap();
        let worker = impromptu_store::human_caller();
        let spec = impromptu_core::plugin::validate_and_load_plugin_path(
            plugin_dir.to_str().unwrap(),
            Some(cfg_path.as_path()),
        )
        .unwrap();
        impromptu_services::plugin_bridge::ensure_plugin_tables(
            &store,
            std::slice::from_ref(&spec),
            true,
        )
        .unwrap();
        impromptu_services::plugin_bridge::upsert_plugin_spec(&store, &worker, &spec, "cli")
            .unwrap();

        let fe = dir.path().join("fe");
        fs::create_dir_all(&fe).unwrap();
        fs::write(fe.join("shell.html"), "<!doctype html><title>t</title>").unwrap();
        // Settle past `is_racy_mtime` (50 ms) so `shell_assets.cacheable` + `SHELL_STORE_CACHE` activate.
        std::thread::sleep(std::time::Duration::from_millis(65));
        let mut scfg = crate::ServerConfig::new(&db_path);
        scfg.frontend_dir = Some(fe);
        scfg.config_path = Some(cfg_path.clone());
        let overlay = scfg.ui_asset_overlay();
        let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&scfg);
        let cfg_stamp = crate::services::config_content_stamp(Some(cfg_path.as_path()));
        let shell_assets = load_shell_assets_cached(&overlay, &fp_scope, &cfg_stamp).unwrap();
        assert!(shell_assets.cacheable, "shell_assets must be cacheable after racy window");
        let read_cache = crate::services::UiReadCache::new();
        let lookup = PluginAssetLookup {
            store: &store,
            store_path: &db_path,
            read_cache: &read_cache,
            cfg_path: Some(cfg_path.as_path()),
            plugin_roots: std::slice::from_ref(&plugin_dir),
            builtin_roots: &[],
            embedded_packs: &[],
            overlay: &overlay,
        };

        let s0 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(s0.bundles.iter().any(|b| b.name == "oop_widget"));

        // Unrelated out-of-process WAL writes (heartbeats, traces, messages) advance
        // head_seq + db_file_stamp without touching plugin or channel registries.
        let ext = impromptu_store::open_store_path(&db_path).unwrap();
        for i in 0..10 {
            ext.commit_as(
                &worker,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(format!("hb-{i}")),
                    tags: vec!["agent_heartbeat".into(), "trace".into()],
                    owner: worker.principal.clone(),
                    body: serde_json::json!({ "seq": i }),
                }],
            )
            .unwrap();
        }
        // Within the 2 s probe window: exact same Arc, zero rebuild.
        let s1 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(Arc::ptr_eq(&s0, &s1), "unrelated WAL writes must not bust SHELL_STORE_CACHE");

        // Backdate probe timestamp past SHELL_REGISTRY_PROBE_INTERVAL: probe runs because
        // cur_db != checked_db_stamp, observes identical shell_registry_rev, and STILL
        // keeps the exact same Arc without rebuilding bundles.
        s0.probe.lock().unwrap().last_probed_at =
            std::time::Instant::now() - SHELL_REGISTRY_PROBE_INTERVAL - std::time::Duration::from_millis(50);
        let s2 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(
            Arc::ptr_eq(&s0, &s2),
            "unchanged shell_registry_rev probe must preserve cached shell state"
        );

        // Out-of-process CLI disables the plugin in SQLite (no mvp_epoch bump).
        impromptu_services::plugin_bridge::set_plugin_enabled(
            &ext,
            &worker,
            "oop_widget",
            Some(false),
        )
        .unwrap();
        s0.probe.lock().unwrap().last_probed_at =
            std::time::Instant::now() - SHELL_REGISTRY_PROBE_INTERVAL - std::time::Duration::from_millis(50);
        let s3 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(!Arc::ptr_eq(&s0, &s3), "OOP plugin registry write must refresh SHELL_STORE_CACHE");
        assert!(!s3.bundles.iter().any(|b| b.name == "oop_widget"));
        assert!(s3.disabled.iter().any(|d| d == "oop_widget"));

        // Out-of-process CLI creates a user_channel row in SQLite (no mvp_epoch bump).
        ext.commit_as(
            &worker,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("channel:cli-ops".into()),
                tags: vec![impromptu_swarm::TAG_USER_CHANNEL.into()],
                owner: worker.principal.clone(),
                body: serde_json::json!({ "name": "cli-ops", "description": "from cli" }),
            }],
        )
        .unwrap();
        s3.probe.lock().unwrap().last_probed_at =
            std::time::Instant::now() - SHELL_REGISTRY_PROBE_INTERVAL - std::time::Duration::from_millis(50);
        let s4 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(
            !Arc::ptr_eq(&s3, &s4),
            "OOP channel registry write must refresh SHELL_STORE_CACHE"
        );

        // In-process mvp_epoch bump invalidates immediately (0 ms, no 2 s wait).
        read_cache.invalidate_mvp_plugins();
        let s5 = load_shell_store_state_cached(&lookup, "default", &shell_assets, 0);
        assert!(!Arc::ptr_eq(&s4, &s5), "in-process mvp_epoch bump must invalidate immediately");
    }

    #[test]
    fn css_minifier_preserves_spec_sensitive_whitespace_and_emits_sourcemap() {
        let input = concat!(
            "\u{feff}/* header */\n",
            ":root { --on: ; --pad: calc(100% - 2px); --fb: var(--x, ); }\n",
            "div :hover, a:not(.b) .c > span ~ em { content: \"a /* b */  c\"; background: url(data:image/svg+xml,a b); }\n",
            "@media (min-width: 600px) and (max-width: 900px) { .x { width: 10px/*sep*/20px; } }\n",
        );
        let mut out = Vec::new();
        let mut gen_line = 0usize;
        let mut segs = Vec::new();
        append_minified_css_chunk(&mut out, input.as_bytes(), 0, &mut gen_line, &mut segs);
        let got = std::str::from_utf8(&out).unwrap().trim_end_matches('\n');
        assert_eq!(
            got,
            concat!(
                ":root{--on: ;--pad:calc(100% - 2px);--fb:var(--x, )}",
                "div :hover,a:not(.b) .c>span~em{content:\"a /* b */  c\";background:url(data:image/svg+xml,a b)}",
                "@media (min-width:600px) and (max-width:900px){.x{width:10px 20px}}",
            )
        );
        assert_eq!(segs.len(), 3, "one segment per non-empty source line: {segs:?}");
        assert_eq!(segs[0].src_line, 1);
        assert_eq!(segs[1].src_line, 2);
        assert_eq!(segs[2].src_line, 3);
        assert!(segs[0].gen_col < segs[1].gen_col && segs[1].gen_col < segs[2].gen_col);

        // Trailing `--on: ;}` keeps its single-space custom-property value after popping `;`.
        let mut out2 = Vec::new();
        let mut gl2 = 0usize;
        let mut segs2 = Vec::new();
        append_minified_css_chunk(&mut out2, b":root { --on: ; }", 0, &mut gl2, &mut segs2);
        assert_eq!(std::str::from_utf8(&out2).unwrap().trim_end_matches('\n'), ":root{--on: }");
    }

    #[test]
    fn plugin_uses_extra_ui_walks_only_eager_entry_closure() {
        let sha = "abcdef0123456789";
        let r1a = mvp_blocks::PluginProvenance::from_ring(
            impromptu_services::blocks::TrustRing::Ring1a,
            false,
        );
        let mk = |mods: &[(&str, &str)], has_entry: bool, packed: bool| -> MvpPluginBundle {
            let mut files = HashMap::new();
            let mut module_imports = HashMap::new();
            for &(rel, src) in mods {
                files.insert(
                    rel.to_string(),
                    CachedAsset::from_vec(
                        sha.into(),
                        "text/javascript; charset=utf-8",
                        src.as_bytes().to_vec(),
                    ),
                );
                module_imports.insert(rel.to_string(), extract_static_esm_specifiers(src));
            }
            let tree = Arc::new(CachedPluginTree {
                tree_sha16: sha.to_string(),
                keys: files.keys().cloned().collect(),
                files,
                style_bundle: None,
                style_bundle_map: None,
                module_imports,
                esm_pack: OnceLock::new(),
            });
            let esm_pack = if packed {
                tree.first_party_esm_pack()
            } else {
                None
            };
            MvpPluginBundle {
                name: "sample".to_string(),
                tree_sha16: sha.to_string(),
                provenance: r1a,
                boot_url: None,
                entry_url: has_entry
                    .then(|| format!("/plugin-assets/sample/{sha}/ui/dist/index.js")),
                layout_url: None,
                style_urls: Vec::new(),
                style_bundle_url: None,
                omnibox: MvpPluginOmniboxManifest::default(),
                layouts: Vec::new(),
                pages: Vec::new(),
                blocks: Vec::new(),
                shortcuts: Vec::new(),
                tree: Some(tree),
                esm_pack,
            }
        };

        // Lazy-only extra import (plus cycle and plugin-local lookalike path) stays false.
        let lazy_mods = [
            (
                "ui/dist/index.js",
                "import { a } from './a.js';\nimport './ui/components/switch.js';\nexport const load = () => import('./lazy.js');\nexport const v = a;\n",
            ),
            (
                "ui/dist/a.js",
                "import './index.js';\nimport '@imp/components/button.js';\nexport const a = 1;\n",
            ),
            ("ui/dist/ui/components/switch.js", "export const local = 1;\n"),
            (
                "ui/dist/lazy.js",
                "import '@imp/components/switch.js';\nimport { a } from './a.js';\nexport const b = a + 1;\n",
            ),
        ];
        assert!(!plugin_uses_extra_ui(&mk(&lazy_mods, true, false)));
        let packed_lazy = mk(&lazy_mods, true, true);
        assert!(packed_lazy.esm_pack.is_some(), "expected packed plugin plan");
        assert!(!plugin_uses_extra_ui(&packed_lazy));

        // Direct, transitive (extensionless), and bare `@imp/components-extra` eager imports match.
        let eager_direct = [("ui/dist/index.js", "import '@imp/components/tabs.js';\n")];
        assert!(plugin_uses_extra_ui(&mk(&eager_direct, true, false)));
        assert!(!plugin_uses_extra_ui(&mk(&eager_direct, false, false)));

        let eager_trans = [
            ("ui/dist/index.js", "import { x } from './a.js';\nexport { x };\n"),
            ("ui/dist/a.js", "import { y } from './b';\nexport const x = y;\n"),
            ("ui/dist/b.js", "import '@imp/components/plot.js';\nexport const y = 2;\n"),
        ];
        assert!(plugin_uses_extra_ui(&mk(&eager_trans, true, false)));

        let eager_packed = [
            ("ui/dist/index.js", "import { x } from './a.js';\nexport { x };\n"),
            ("ui/dist/a.js", "import '@imp/components/sheet.js';\nexport const x = 3;\n"),
        ];
        let packed_eager = mk(&eager_packed, true, true);
        assert!(packed_eager.esm_pack.is_some(), "expected packed plugin plan");
        assert!(plugin_uses_extra_ui(&packed_eager));

        let eager_alias = [("ui/dist/index.js", "import '@imp/components-extra';\n")];
        assert!(plugin_uses_extra_ui(&mk(&eager_alias, true, false)));
    }

    #[test]
    fn epoch_mtime_is_not_racy_while_recent_and_missing_stay_racy() {
        use std::fs;
        let now_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Explicit UNIX_EPOCH (virtual/synthetic filesystems) must cache cleanly.
        assert!(!is_racy_mtime((0, 0, 42)));
        assert!(!is_racy_mtime((128, 0, 0)));
        // Missing modified() sentinel, future mtime, and < 50 ms non-zero mtimes stay racy.
        assert!(is_racy_mtime((10, u128::MAX, 42)));
        assert!(is_racy_mtime((10, now_ns, 42)));
        assert!(is_racy_mtime((10, now_ns.saturating_sub(10_000_000), 42)));
        assert!(is_racy_mtime((10, now_ns.saturating_add(1_000_000_000), 42)));
        // Settled non-zero mtime is not racy.
        assert!(!is_racy_mtime((10, now_ns.saturating_sub(200_000_000), 42)));

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, "").unwrap();
        let plugin_dir = dir.path().join("epoch_plugin");
        let ui_dist = plugin_dir.join("ui/dist");
        fs::create_dir_all(&ui_dist).unwrap();
        let manifest_p = plugin_dir.join("plugin.toml");
        let js_p = ui_dist.join("index.js");
        fs::write(&manifest_p, "name = \"epoch_plugin\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(&js_p, "export const v = 1;\n").unwrap();
        for p in [&js_p, &manifest_p, &ui_dist, &plugin_dir.join("ui"), &plugin_dir] {
            fs::File::open(p)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        assert_eq!(file_meta_stamp(&fs::symlink_metadata(&plugin_dir).unwrap()).1, 0);

        let mut scfg = crate::ServerConfig::new(&db_path).with_ui_assets_root(None);
        scfg.config_path = Some(cfg_path.clone());
        scfg.plugin_roots = vec![plugin_dir];
        let overlay = scfg.ui_asset_overlay();
        let fp_scope = crate::hot_reload::UiWatchScope::from_server_config(&scfg);
        let cfg_stamp = crate::services::config_content_stamp(Some(&cfg_path));
        let (a0, hit0) = load_shell_assets_cached_with_hit(&overlay, &fp_scope, &cfg_stamp).unwrap();
        assert!(!hit0);
        assert!(a0.cacheable, "epoch-mtime plugin dir must remain cacheable");
        let (a1, hit1) = load_shell_assets_cached_with_hit(&overlay, &fp_scope, &cfg_stamp).unwrap();
        assert!(hit1 && Arc::ptr_eq(&a0, &a1), "second load must hit SHELL_FP_CACHE");

        // Local edit immediately invalidates and rotates ui_build_id.
        fs::write(&js_p, "export const v = 22;\n").unwrap();
        let (a2, hit2) = load_shell_assets_cached_with_hit(&overlay, &fp_scope, &cfg_stamp).unwrap();
        assert!(!hit2);
        assert_ne!(a0.fp.ui_build_id, a2.fp.ui_build_id);
    }

    #[test]
    fn static_shell_skeleton_csp_pins_exact_style_sha256() {
        let manifest = embedded_asset_manifest();
        let (html, csp) = render_static_shell_html(StaticShellRenderArgs {
            manifest,
            ui_build_id: "0123456789abcdef",
            instance_id: "inst-1",
            ui_css_bundled: true,
            ui_esm: None,
            base_path: "",
            hot_reload: false,
            logo_v: "v1",
            favicon_v: "f1",
            logo_override_attrs: "",
        })
        .unwrap();
        assert!(html.contains(&format!("<style>{SHELL_SKELETON_CSS}</style>")));
        assert!(html.contains(&format!(
            "<div id=\"imp-root\" data-imp-shell=\"mvp\">{SHELL_SKELETON_HTML}</div>"
        )));
        assert!(!SHELL_SKELETON_HTML.contains("style="));
        assert!(!SHELL_SKELETON_CSS.contains("@layer"));
        let expected_hash = csp_sha256_source(SHELL_SKELETON_CSS);
        assert!(
            csp.contains(&format!("style-src 'self' {expected_hash};")),
            "unexpected static shell CSP: {csp}"
        );
    }

    #[test]
    fn immutable_plugin_asset_fast_path_skips_store_and_invalidates_on_hash_overlay_and_rev() {
        use std::fs;
        static EMB_ASSETS: &[(&str, &[u8])] = &[
            ("ui/dist/index.js", b"export const src = 'embedded-v1';\n"),
            ("ui/panel.css", b".demo { color: inherit; }\n"),
        ];
        let packs = [EmbeddedPluginAssetPack {
            plugin: "demo_emb",
            assets: EMB_ASSETS,
        }];
        let emb_tree = load_cached_plugin_tree_embedded(&packs[0]).unwrap();
        let emb_sha = emb_tree.tree_sha16.clone();

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, "").unwrap();
        let overlay_link = dir.path().join("ui-assets");
        let store = impromptu_store::open_store_path(&db_path).unwrap();
        let rev_hub = crate::rev_table::DomainRevHub::new();
        let rev_tbl = rev_hub.get_or_register("default", &db_path);
        let read_cache = crate::services::UiReadCache::new();
        let overlay = UiAssetOverlay {
            root: Some(overlay_link.clone()),
            plugin_subdirs: vec![PathBuf::from("plugins")],
            frontend_dir: None,
        };
        let lookup = PluginAssetLookup {
            store: &store,
            store_path: &db_path,
            read_cache: &read_cache,
            cfg_path: Some(&cfg_path),
            plugin_roots: &[],
            builtin_roots: &[],
            embedded_packs: &packs,
            overlay: &overlay,
        };
        let js_segs = vec!["ui".into(), "dist".into(), "index.js".into()];
        let css_segs = vec!["ui".into(), "panel.css".into()];

        // First lookup populates the in-memory tree cache.
        let r0 = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &emb_sha, &js_segs, false).unwrap();
        assert!(!r0.cache_hit);
        assert_eq!(r0.asset.raw.as_ref(), b"export const src = 'embedded-v1';\n");

        // Unrelated out-of-process WAL churn must NOT bust the fast path or call Store.
        let ext = impromptu_store::open_store_path(&db_path).unwrap();
        let caller = impromptu_store::Caller::new("agent:worker");
        for i in 0..5 {
            ext.node_put(
                &caller,
                impromptu_store::NodePutReq {
                    id: Some(format!("hb_{i}")),
                    tags: vec!["heartbeat".into()],
                    body: serde_json::json!({ "i": i }),
                    expected_version: None,
                },
            )
            .unwrap();
        }
        let r1 = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &emb_sha, &js_segs, false).unwrap();
        assert!(r1.cache_hit && r1.store_dur.is_zero());
        let r_css = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &emb_sha, &css_segs, false).unwrap();
        assert!(r_css.cache_hit && r_css.store_dur.is_zero());
        assert_eq!(r_css.asset.raw.as_ref(), b".demo { color: inherit; }\n");

        // Different content hash never returns stale bytes.
        assert!(matches!(
            resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", "0000000000000000", &js_segs, false),
            Err(PluginAssetLookupError::NotFound)
        ));

        // Bumping CoreDomain::Plugins forces a fresh Store re-check.
        rev_tbl.bump_core_domains(&[crate::rev_table::CoreDomain::Plugins]);
        let r_rev = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &emb_sha, &js_segs, false).unwrap();
        assert!(!r_rev.cache_hit);

        // Promoting a ui-assets overlay (rel_a -> rel_b) invalidates prior hashes immediately.
        #[cfg(unix)]
        {
            let mk_rel = |name: &str, body: &[u8]| -> (PathBuf, String) {
                let rel = dir.path().join(name);
                let pdir = rel.join("plugins/demo_emb");
                fs::create_dir_all(pdir.join("ui/dist")).unwrap();
                fs::write(pdir.join("ui/dist/index.js"), body).unwrap();
                let sha = compute_plugin_assets_hash(&pdir).unwrap();
                (rel, sha)
            };
            let (rel_a, sha_a) = mk_rel("rel_a", b"export const src = 'overlay-a';\n");
            let (rel_b, sha_b) = mk_rel("rel_b", b"export const src = 'overlay-b';\n");
            std::thread::sleep(std::time::Duration::from_millis(65));
            std::os::unix::fs::symlink(&rel_a, &overlay_link).unwrap();
            assert!(resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &emb_sha, &js_segs, false).is_err());
            let ra0 = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &sha_a, &js_segs, false).unwrap();
            assert!(!ra0.cache_hit && ra0.asset.raw.as_ref() == b"export const src = 'overlay-a';\n");
            let ra1 = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &sha_a, &js_segs, false).unwrap();
            assert!(ra1.cache_hit && ra1.store_dur.is_zero());

            let next_link = dir.path().join("ui-assets.next");
            std::os::unix::fs::symlink(&rel_b, &next_link).unwrap();
            fs::rename(&next_link, &overlay_link).unwrap();
            assert!(resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &sha_a, &js_segs, false).is_err());
            let rb0 = resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &sha_b, &js_segs, false).unwrap();
            assert!(!rb0.cache_hit && rb0.asset.raw.as_ref() == b"export const src = 'overlay-b';\n");

            // Disabling via config.toml invalidates the cached overlay entry immediately.
            fs::write(&cfg_path, "[plugins.demo_emb]\nenabled = false\n").unwrap();
            assert!(matches!(
                resolve_plugin_asset_cached(&lookup, Some(&rev_tbl), "demo_emb", &sha_b, &js_segs, false),
                Err(PluginAssetLookupError::NotFound)
            ));
        }
    }
}
