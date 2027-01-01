//! Content-hashed embedded UI asset registry, manifest validation, confined file I/O,
//! strict static-shell CSP helpers, weak ETag matching, and plugin asset pack descriptors.

use axum::body::Bytes;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use base64::Engine as _;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu_core::lock_or_recover;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// Minimum client Store schema version compatible with this server (`GET /api/version`).
pub const MIN_CLIENT_SCHEMA_VERSION: u64 = 1;

/// Opt-in environment variable pointing at an Impromptu static-asset overlay root
/// (`<root>/clients/web/**` and `<root>/<plugin_subdir>/<plugin>/{ui,assets}/**`).
/// When unset (or before the directory is created), compiled-in embedded assets remain active.
pub const UI_ASSETS_ROOT_ENV: &str = "IMP_UI_ASSETS_ROOT";


pub(crate) const MAX_UI_ASSET_BYTES: u64 = 4 * 1024 * 1024;

/// Strictly on-demand UI component assets (never pre-bundled or modulepreloaded on MVP shell).
const LAZY_ANNOTATOR_CSS: &str = "ui/components/canvas_annotator.css";
const LAZY_ANNOTATOR_JS: &str = "ui/components/canvas_annotator.js";
const LAZY_DIFF_VIEW_CSS: &str = "ui/components/diff_view.css";
const LAZY_DIFF_VIEW_JS: &str = "ui/components/diff_view.js";
const LAZY_NATIVE_INTAKE_JS: &str = "ui/components/native_intake.js";
const LAZY_SHARE_INTAKE_JS: &str = "ui/components/share_intake.js";
const LAZY_VOICE_RECORDER_JS: &str = "ui/components/voice_recorder.js";
const LAZY_WEBMCP_SERVER_JS: &str = "ui/shell/webmcp_server.js";
const LAZY_SW_JS: &str = "ui/core/sw.js";
const LAZY_COMMANDS_JS: &str = "ui/core/commands.js";
const LAZY_HOST_STORE_JS: &str = "ui/core/host/store.js";
pub const LAZY_UI_CSS: &[&str] = &[LAZY_ANNOTATOR_CSS, LAZY_DIFF_VIEW_CSS];
pub const LAZY_UI_JS: &[&str] = &[
    LAZY_ANNOTATOR_JS,
    LAZY_DIFF_VIEW_JS,
    LAZY_NATIVE_INTAKE_JS,
    LAZY_SHARE_INTAKE_JS,
    LAZY_VOICE_RECORDER_JS,
    LAZY_WEBMCP_SERVER_JS,
    LAZY_SW_JS,
    LAZY_COMMANDS_JS,
    LAZY_HOST_STORE_JS,
];
/// Secondary UI components and core helpers kept off the cold `/` shell path and packed into
/// `@imp/components-extra` + `ui/components-extra.css` (`skeleton` stays in shell so slow-feed
/// loading placeholders never pull the extra bundle).
pub const EXTRA_UI_CSS: &[&str] = &[
    "ui/components/callout.css",
    "ui/components/checkbox.css",
    "ui/components/composer.css",
    "ui/components/confirm_gate.css",
    "ui/components/decision_card.css",
    "ui/components/error_boundary.css",
    "ui/components/field.css",
    "ui/components/form.css",
    "ui/components/frame.css",
    "ui/components/grid.css",
    "ui/components/kpi.css",
    "ui/components/menu.css",
    "ui/components/meter.css",
    "ui/components/plot.css",
    "ui/components/progress.css",
    "ui/components/section.css",
    "ui/components/select.css",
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
pub const EXTRA_UI_JS: &[&str] = &[
    "ui/components/callout.js",
    "ui/components/checkbox.js",
    "ui/components/composer.js",
    "ui/components/confirm_gate.js",
    "ui/components/decision_card.js",
    "ui/components/decision_commit.js",
    "ui/components/error_boundary.js",
    "ui/components/field.js",
    "ui/components/form.js",
    "ui/components/frame.js",
    "ui/components/frame_commit.js",
    "ui/components/frame_helpers.js",
    "ui/components/grid.js",
    "ui/components/kpi.js",
    "ui/components/listening_pill.js",
    "ui/components/menu.js",
    "ui/components/meter.js",
    "ui/components/plot.js",
    "ui/components/progress.js",
    "ui/components/row_helpers.js",
    "ui/components/section.js",
    "ui/components/select.js",
    "ui/components/sheet.js",
    "ui/components/sparkline.js",
    "ui/components/spinner.js",
    "ui/components/statusbar.js",
    "ui/components/swipe_helpers.js",
    "ui/components/switch.js",
    "ui/components/table.js",
    "ui/components/tabs.js",
    "ui/components/textarea.js",
    "ui/components/toolbar.js",
    "ui/core/plot_math.js",
    "ui/core/transports/frame.js",
    "ui/core/transports/memory.js",
    "ui/core/webmcp/browser.js",
];

/// Logical path of the synthesized eager shell UI stylesheet bundle under `/assets/<hash>/`.
pub const UI_CSS_BUNDLE_LOGICAL: &str = "ui/bundle.css";

const SW_VERSION_PLACEHOLDER: &str = "__IMP_UI_VERSION__";
const SW_MANIFEST_PLACEHOLDER: &str = "__IMP_ASSET_MANIFEST_HASH__";
const SW_INSTANCE_ID_PLACEHOLDER: &str = "__IMP_INSTANCE_ID__";
const SW_BASE_PATH_PLACEHOLDER: &str = "__IMP_BASE_PATH__";
const SW_HOT_RELOAD_PLACEHOLDER: &str = "__IMP_HOT_RELOAD__";

/// Partition selector for domain-free UI stylesheet bundling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCssBundleKind {
    /// Core theme + boot + eager shell component stylesheets (`ui/bundle.css`).
    Shell,
    /// Secondary component stylesheets deferred off the cold shell (`ui/components-extra.css`).
    Extra,
    /// All non-lazy UI stylesheets (`theme` + `boot` + non-lazy components) for unbundled fallback.
    NonLazy,
}

impl UiCssBundleKind {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Shell | Self::NonLazy => "bundle.css",
            Self::Extra => "components-extra.css",
        }
    }
}

/// Computes a CSP v3 `'sha256-<base64>'` source expression over exact inline script/style bytes.
pub fn csp_sha256_source(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// Builds the canonical `@imp/*` ES module importmap JSON (with `<` escaped as `\u003c`).
pub fn build_importmap_json(base_path: &str, hash: &str) -> Result<String, String> {
    build_importmap_json_with_esm(base_path, hash, None)
}

/// Builds the canonical `@imp/*` ES module importmap JSON, optionally overlaying packed UI ESM
/// chunk aliases and module redirects (both bare `@imp/*` and root-relative URLs so relative
/// imports from standalone/lazy modules share the single chunk instance).
pub(crate) fn build_importmap_json_with_esm(
    base_path: &str,
    hash: &str,
    ui_esm: Option<&crate::esm_bundle::PackedUiPlan>,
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
    if let Some(plan) = ui_esm {
        for (alias, target) in &plan.entry_aliases {
            imports.insert(
                alias.clone(),
                format!("{base_path}/assets/{hash}/{target}"),
            );
        }
        for (orig, target) in &plan.module_map {
            let target_url = format!("{base_path}/assets/{hash}/{target}");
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

pub(crate) const GZIP_MIN_BYTES: usize = 512;
const MAX_GZIP_ASSET_CACHE_ENTRIES: usize = 512;
const MAX_GZIP_ASSET_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Parses RFC 9110 `Accept-Encoding` headers for `gzip` / `x-gzip` (honoring `q=0` and `*`).
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut explicit_gzip: Option<bool> = None;
    let mut wildcard: Option<bool> = None;
    for val in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = val.to_str() else { continue };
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
                        allowed = matches!(
                            v.trim().parse::<f32>(),
                            Ok(q) if q.is_finite() && q > 0.0 && q <= 1.0
                        );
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

/// Returns `true` for textual/JSON/SVG/XML media types eligible for gzip (never SSE or binaries).
pub(crate) fn is_compressible_content_type(ct: &str) -> bool {
    let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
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

/// Appends `Accept-Encoding` to `Vary` unless already listed (or `Vary: *`).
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

fn gzip_bytes(raw: &[u8], level: Compression) -> Option<Bytes> {
    if raw.len() < GZIP_MIN_BYTES {
        return None;
    }
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 3), level);
    enc.write_all(raw).ok()?;
    let gz = enc.finish().ok()?;
    (gz.len() < raw.len()).then(|| Bytes::from(gz))
}

struct BoundedContentGzipCache {
    entries: HashMap<[u8; 32], Option<Bytes>>,
    order: VecDeque<[u8; 32]>,
    total_bytes: usize,
}

impl BoundedContentGzipCache {
    fn get(&mut self, key: [u8; 32]) -> Option<Option<Bytes>> {
        let val = self.entries.get(&key)?.clone();
        if self.order.back().copied() != Some(key) {
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
        }
        Some(val)
    }

    fn insert(&mut self, key: [u8; 32], value: Option<Bytes>) {
        let entry_bytes = value.as_ref().map_or(0, Bytes::len);
        if entry_bytes > MAX_GZIP_ASSET_CACHE_BYTES {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.as_ref().map_or(0, Bytes::len));
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_GZIP_ASSET_CACHE_ENTRIES
                || self.total_bytes.saturating_add(entry_bytes) > MAX_GZIP_ASSET_CACHE_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else { break };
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
        Mutex::new(BoundedContentGzipCache {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        })
    })
}

/// Returns uncached gzip bytes for `raw` (for unbounded query-parameterized responses that must
/// not churn the global gzip LRU cache).
pub(crate) fn gzip_bytes_uncached(raw: &[u8]) -> Option<Bytes> {
    gzip_bytes(raw, Compression::fast())
}

/// Returns gzip-9 bytes for `raw` cached in a bounded LRU keyed by its full SHA-256 digest.
pub(crate) fn cached_gzip_for_digest(content_sha256: [u8; 32], raw: &[u8]) -> Option<Bytes> {
    if raw.len() < GZIP_MIN_BYTES {
        return None;
    }
    if let Some(hit) = lock_or_recover(content_gzip_cache()).get(content_sha256) {
        return hit;
    }
    let compressed = gzip_bytes(raw, Compression::best());
    lock_or_recover(content_gzip_cache()).insert(content_sha256, compressed.clone());
    compressed
}

/// Returns `true` when `bytes` is UTF-8 CSS free of `@import`, `@namespace`, and relative `url(...)`
/// references (only `data:` and `#fragment` URLs are allowed) so bundling under `ui/bundle.css`
/// preserves asset URL resolution and cascade semantics.
pub fn css_chunk_is_bundle_safe(bytes: &[u8]) -> bool {
    let Ok(txt) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = txt.to_ascii_lowercase();
    if lower.contains("@import") || lower.contains("@namespace") {
        return false;
    }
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

/// Returns cascade-ordered logical `ui/*.css` keys for the given [`UiCssBundleKind`].
pub fn ordered_ui_css_keys(manifest: &AssetManifest, kind: UiCssBundleKind) -> Vec<&str> {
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
            UiCssBundleKind::NonLazy => !LAZY_UI_CSS.contains(&k),
        };
        if include {
            keys.push(k);
        }
    }
    keys
}

/// Escapes `s` for safe embedding inside a single-quoted JavaScript string literal.
fn escape_js_single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Substitutes `__IMP_*__` placeholders in `/sw.js` bytes; returns `None` when no placeholders exist
/// (or when input is not UTF-8) so placeholder-free custom `sw.js` files remain byte-for-byte untouched.
pub fn substitute_sw_placeholders(
    bytes: &[u8],
    ui_version: &str,
    asset_manifest_hash: &str,
    instance_id: &str,
    base_path: &str,
    hot_reload: bool,
) -> Option<Vec<u8>> {
    let txt = std::str::from_utf8(bytes).ok()?;
    if !(txt.contains(SW_MANIFEST_PLACEHOLDER)
        || txt.contains(SW_VERSION_PLACEHOLDER)
        || txt.contains(SW_INSTANCE_ID_PLACEHOLDER)
        || txt.contains(SW_BASE_PATH_PLACEHOLDER)
        || txt.contains(SW_HOT_RELOAD_PLACEHOLDER))
    {
        return None;
    }
    let ver = if ui_version.is_empty() {
        asset_manifest_hash
    } else {
        ui_version
    };
    let replaced = txt
        .replace(
            SW_MANIFEST_PLACEHOLDER,
            &escape_js_single_quoted(asset_manifest_hash),
        )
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
        );
    Some(replaced.into_bytes())
}

pub(crate) const SANDBOX_ASSET_CSP: &str = "default-src 'none'; sandbox";

/// A single `(relative_path, bytes)` entry in an [`EmbeddedUiAssetBundle`].
pub type EmbeddedUiAssetEntry = (&'static str, &'static [u8]);

/// Compiled `clients/web/dist/**` asset bundle injected from the zero-dep leaf crate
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

/// Static `(relative_path, bytes)` slice for an embedded plugin UI fallback pack.
pub type EmbeddedPluginAssetSlice = &'static [EmbeddedUiAssetEntry];

/// Lookup callback injected from `impromptu_ui_assets` for centralized plugin UI fallback packs.
pub type EmbeddedPluginPackLookup = fn(&str) -> Option<EmbeddedPluginAssetSlice>;

static REGISTERED_UI_ASSETS: OnceLock<EmbeddedUiAssetBundle> = OnceLock::new();
static REGISTERED_PLUGIN_PACK_LOOKUP: OnceLock<EmbeddedPluginPackLookup> = OnceLock::new();

/// Registers the compiled `clients/web/dist/**` asset bundle (idempotent; first registration wins).
pub fn register_embedded_ui_assets(bundle: EmbeddedUiAssetBundle) {
    let _ = REGISTERED_UI_ASSETS.set(bundle);
}

/// Registers a zero-dep `impromptu_ui_assets` leaf crate with `impromptu_ui`.
#[macro_export]
macro_rules! register_ui_assets {
    ($assets_crate:ident) => {{
        $crate::register_embedded_ui_assets($crate::EmbeddedUiAssetBundle {
            manifest_json: $assets_crate::MANIFEST_JSON,
            sw_js: $assets_crate::SW_JS,
            theme_css: $assets_crate::THEME_CSS,
            llms_txt: $assets_crate::LLMS_TXT,
            custom_elements_json: $assets_crate::CUSTOM_ELEMENTS_JSON,
            asset_count: $assets_crate::asset_count(),
            asset_at: $assets_crate::asset_at,
            lookup_asset: $assets_crate::lookup_asset,
        });
        $crate::EmbeddedPluginAssetPack::register_lookup($assets_crate::lookup_plugin_pack);
    }};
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

pub(crate) fn try_embedded_ui_assets_bundle() -> Option<&'static EmbeddedUiAssetBundle> {
    #[cfg(test)]
    {
        Some(embedded_ui_assets_bundle())
    }
    #[cfg(not(test))]
    {
        REGISTERED_UI_ASSETS.get()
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
    /// (`clients/web/SPEC.md` §1.2), keeping relative `./` ESM/CSS imports, prefix importmaps, and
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
            .unwrap_or_else(|e| panic!("embedded clients/web/dist/asset_manifest.json is invalid: {e}"));
        verify_embedded_assets_parity(&m)
            .unwrap_or_else(|e| panic!("embedded UI asset pack drifted from manifest: {e}"));
        m
    })
}

/// Computes the canonical 16-hex SHA-256 `asset_manifest_hash` over sorted `assets` entries
/// (identical to `tools/verify/_js_minify.py::compute_asset_manifest_hash`).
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
}

impl fmt::Display for CspNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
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
pub const SHELL_SKELETON_CSS: &str = "\
.imp-boot-skel{--_is:var(--imp-inset-left,0px);--_s1:var(--imp-surface-1,light-dark(#f4f5f7,#282c34));--_s2:var(--imp-surface-2,light-dark(#fefefe,#2c313c));--_bd:var(--imp-border-subtle,transparent);--_bw:var(--imp-border-width,1px);position:relative;display:grid;grid-template-rows:auto minmax(0,1fr) auto;grid-template-columns:auto minmax(0,1fr);inline-size:100%;block-size:100vh;block-size:100dvh;box-sizing:border-box;overflow:clip;contain:strict;background:var(--_s1)}\
.imp-boot-skel:dir(rtl){--_is:var(--imp-inset-right,0px)}\
.imp-boot-skel>[data-part=\"rail\"]{grid-row:1/4;grid-column:1;box-sizing:border-box;inline-size:calc(12rem + var(--_is));background:var(--_s1);border-inline-end:var(--_bw) solid var(--_bd);padding-block:var(--imp-inset-top,0px) var(--imp-inset-bottom,0px)}\
.imp-boot-skel>[data-part=\"topbar\"]{grid-row:1;grid-column:2;display:flex;align-items:center;box-sizing:border-box;min-inline-size:0;min-block-size:calc(var(--imp-control-md,2rem) + var(--imp-space-1,0.25rem) + var(--_bw) + var(--imp-inset-top,0px));padding-block-start:var(--imp-inset-top,0px);padding-inline:var(--imp-space-4,1rem);background:var(--_s1);border-block-end:var(--_bw) solid var(--_bd)}\
.imp-boot-skel>[data-part=\"main\"]{grid-row:2;grid-column:2;min-inline-size:0;min-block-size:0;background:var(--_s2)}\
.imp-boot-skel>[data-part=\"bottombar\"]{display:none}\
.imp-boot-skel svg{display:block;fill:var(--_bd);opacity:.55}\
@media (any-pointer:coarse),(width <= 768px){.imp-boot-skel>[data-part=\"topbar\"]{min-block-size:calc(max(var(--imp-control-md,2rem),var(--imp-touch-min,2.75rem)) + var(--_bw) + var(--imp-inset-top,0px))}}\
@media (width < 1024px){.imp-boot-skel>[data-part=\"rail\"]{inline-size:calc(var(--imp-touch-min,2.75rem) + 2 * var(--imp-space-1,0.25rem) + var(--_bw) + var(--_is))}}\
@media (width <= 768px){.imp-boot-skel>[data-part=\"rail\"]{display:none}.imp-boot-skel>[data-part=\"topbar\"],.imp-boot-skel>[data-part=\"main\"]{grid-column:1/-1}.imp-boot-skel>[data-part=\"bottombar\"]{display:block;grid-row:3;grid-column:1/-1;box-sizing:border-box;min-block-size:calc(var(--imp-control-md,2rem) + var(--imp-space-2,0.5rem) + var(--imp-inset-bottom,0px));background:var(--_s1);border-block-start:var(--_bw) solid var(--_bd)}}";

/// Zero-CLS static chrome skeleton rendered inside `#imp-root` and replaced atomically via
/// `root.replaceChildren(...)` on shell hydration. Includes a single sized placeholder `<svg>` so
/// the first visible UI element registers at FP/FCP before `boot.js` runs without adding text.
pub const SHELL_SKELETON_HTML: &str = "<div class=\"imp-boot-skel\" data-imp-boot-skeleton=\"1\" aria-hidden=\"true\"><div data-part=\"rail\"></div><div data-part=\"topbar\"><svg width=\"96\" height=\"12\" viewBox=\"0 0 96 12\" aria-hidden=\"true\"><rect width=\"96\" height=\"12\" rx=\"4\"/></svg></div><div data-part=\"main\"></div><div data-part=\"bottombar\"></div></div>";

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

/// Stats `canon_base/<segments...>` without following symlinks at any segment.
/// Returns `Ok(None)` when absent, `Err(_)` on symlinks, non-regular leaves, or oversized files.
pub(crate) fn stat_confined_file(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedPluginAssetPack {
    pub plugin: &'static str,
    pub assets: EmbeddedPluginAssetSlice,
}

impl EmbeddedPluginAssetPack {
    /// Registers the centralized `impromptu_ui_assets::lookup_plugin_pack` fallback table
    /// (idempotent; first registration wins). Never auto-enables any pack on its own.
    pub fn register_lookup(lookup: EmbeddedPluginPackLookup) {
        let _ = REGISTERED_PLUGIN_PACK_LOOKUP.set(lookup);
    }

    /// Looks up the centralized fallback asset slice for `plugin_name`, if registered.
    pub fn lookup_registered_assets(plugin_name: &str) -> Option<EmbeddedPluginAssetSlice> {
        #[cfg(test)]
        {
            let lookup = REGISTERED_PLUGIN_PACK_LOOKUP
                .get_or_init(|| impromptu_ui_assets::lookup_plugin_pack);
            lookup(plugin_name)
        }
        #[cfg(not(test))]
        {
            REGISTERED_PLUGIN_PACK_LOOKUP
                .get()
                .and_then(|lookup| lookup(plugin_name))
        }
    }

    /// Resolves an [`EmbeddedPluginAssetPack`] for `plugin` from the registered fallback table.
    pub fn lookup_registered(plugin: &'static str) -> Option<Self> {
        Self::lookup_registered_assets(plugin).map(|assets| Self { plugin, assets })
    }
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

pub(crate) fn map_logical_ui_path_to_disk(logical_path: &str) -> Vec<Vec<String>> {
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
            ) =>
        {
            vec![vec!["dist".into(), packed.clone()]]
        }
        [pkg, tail @ ..]
            if !tail.is_empty()
                && matches!(pkg.as_str(), "theme" | "core" | "components" | "sdk" | "shell") =>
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

fn is_css_ident_like(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%') || b >= 0x80
}

fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
}

fn css_drop_space(prev: u8, next: u8) -> bool {
    if prev == b':' && matches!(next, b';' | b'}' | b')') {
        return false;
    }
    if prev == b',' && next == b')' {
        return false;
    }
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

/// Minifies and concatenates ordered `(source_name, css_bytes)` sheets into one bundle and a
/// deterministic Source Map v3 JSON document.
pub fn minify_css_bundle(file_name: &str, sheets: &[(&str, &[u8])]) -> (Vec<u8>, Vec<u8>) {
    let mut out = Vec::new();
    let mut gen_line = 0usize;
    let mut segments = Vec::new();
    let mut sources = Vec::with_capacity(sheets.len());
    for (idx, (name, bytes)) in sheets.iter().enumerate() {
        sources.push((*name).to_string());
        append_minified_css_chunk(&mut out, bytes, idx, &mut gen_line, &mut segments);
    }
    let mappings = crate::esm_bundle::encode_sourcemap_mappings(&segments);
    let map = crate::esm_bundle::render_sourcemap_v3(file_name, &sources, &mappings);
    (out, map)
}

/// Packs domain-free `ui/` ES modules using the canonical [`LAZY_UI_JS`] and [`EXTRA_UI_JS`]
/// partitions.
pub fn pack_default_ui_esm_chunks(
    sources: &BTreeMap<String, String>,
    has_extra_css: bool,
    existing_keys: &BTreeSet<String>,
) -> crate::esm_bundle::PackedUiPlan {
    crate::esm_bundle::pack_ui_chunks(
        sources,
        &crate::esm_bundle::UiPackOptions {
            lazy_js: LAZY_UI_JS,
            extra_js: EXTRA_UI_JS,
            has_extra_css,
        },
        existing_keys,
    )
}

/// Packs a single first-party plugin's eager `ui/dist/` ESM closure.
pub fn pack_plugin_esm_chunks(
    raw_tree_sha16: &str,
    dist_js: &BTreeMap<String, &str>,
) -> Result<Option<crate::esm_bundle::PackedPluginPlan>, crate::esm_bundle::BundleError> {
    crate::esm_bundle::pack_plugin_chunks(raw_tree_sha16, dist_js)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_manifest_and_skeleton_invariants() {
        let m = embedded_asset_manifest();
        assert!(is_sha16(&m.asset_manifest_hash));
        assert_eq!(compute_asset_manifest_hash(&m.assets), m.asset_manifest_hash);
        assert!(!SHELL_SKELETON_HTML.contains("style="));
        assert!(!SHELL_SKELETON_CSS.contains("@layer"));
        for k in EXTRA_UI_CSS.iter().chain(EXTRA_UI_JS.iter()) {
            assert!(m.assets.contains_key(*k), "missing extra asset {k}");
        }
        for k in LAZY_UI_CSS.iter().chain(LAZY_UI_JS.iter()) {
            assert!(m.assets.contains_key(*k), "missing lazy asset {k}");
        }
        // Verify embedded `SW_JS` substitutes every `__IMP_*__` placeholder cleanly and embedded CSS is bundle-safe.
        let sw = substitute_sw_placeholders(
            embedded_ui_assets_bundle().sw_js,
            &m.ui_version,
            &m.asset_manifest_hash,
            "",
            "/sub",
            false,
        )
        .expect("embedded SW_JS must carry placeholders");
        let sw_txt = std::str::from_utf8(&sw).expect("utf8 sw.js");
        for ph in [
            SW_VERSION_PLACEHOLDER,
            SW_MANIFEST_PLACEHOLDER,
            SW_INSTANCE_ID_PLACEHOLDER,
            SW_BASE_PATH_PLACEHOLDER,
            SW_HOT_RELOAD_PLACEHOLDER,
        ] {
            assert!(!sw_txt.contains(ph), "unsubstituted {ph} in embedded sw.js");
        }
        assert!(
            !sw_txt.contains("'__IMP_"),
            "unexpected remaining '__IMP_*__' placeholder in embedded sw.js"
        );
        let shell_keys = ordered_ui_css_keys(m, UiCssBundleKind::Shell);
        let extra_keys = ordered_ui_css_keys(m, UiCssBundleKind::Extra);
        assert!(!shell_keys.is_empty() && extra_keys.len() == EXTRA_UI_CSS.len());
        for key in shell_keys.iter().chain(extra_keys.iter()) {
            let bytes = (embedded_ui_assets_bundle().lookup_asset)(key).expect("lookup css");
            assert!(css_chunk_is_bundle_safe(bytes), "{key} must be bundle-safe");
        }
    }

    #[test]
    fn confined_path_and_file_reject_traversal_and_symlinks() {
        assert!(parse_strict_prefixed_path("/assets/a/b.js", "/assets/").is_some());
        assert!(parse_strict_prefixed_path("/assets/../b.js", "/assets/").is_none());
        assert!(parse_strict_prefixed_path("/assets/%2e%2e/b.js", "/assets/").is_none());
        assert!(parse_strict_prefixed_path("/assets/a%2fb.js", "/assets/").is_none());
        assert!(parse_strict_prefixed_path("/assets/.hidden", "/assets/").is_none());
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("ok.js");
        std::fs::write(&ok, b"export const x = 1;").unwrap();
        let canon = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(
            read_confined_file_checked(&canon, &["ok.js"], 1024).unwrap().as_deref(),
            Some(&b"export const x = 1;"[..])
        );
        assert!(read_confined_file_checked(&canon, &["ok.js"], 4).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&ok, dir.path().join("link.js")).unwrap();
            assert!(stat_confined_file(&canon, &["link.js"], 1024).is_err());
            assert!(read_confined_file_checked(&canon, &["link.js"], 1024).is_err());
        }
    }

    #[test]
    fn gzip_bytes_uncached_does_not_populate_global_lru() {
        let payload = format!("<svg>{}</svg>", "uncached-favicon-probe-".repeat(40));
        let digest: [u8; 32] = Sha256::digest(payload.as_bytes()).into();
        let gz = gzip_bytes_uncached(payload.as_bytes()).expect("compressed svg");
        assert!(gz.len() < payload.len());
        assert!(!lock_or_recover(content_gzip_cache()).entries.contains_key(&digest));
    }
}
