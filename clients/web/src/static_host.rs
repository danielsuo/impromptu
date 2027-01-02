//! Stateless, zero-authority static PWA host for `imp ui` (`specs/service-topology.md` §1.3, §3).
//! Serves embedded or directory-backed assets with weak SHA-256 `ETag` / pre-body `304`, strict-CSP
//! nonced `<imp-frame>` sandbox documents, declarative discovery, and an optional (off-by-default)
//! allowlisted `/stores/{store_id}/*` HTTP/SSE pass-through proxy.

use crate::asset_pack::{
    accepts_gzip, append_vary_accept_encoding, build_importmap_json, build_importmap_json_with_esm,
    build_v2_static_shell_csp, cached_gzip_for_digest, csp_sha256_source,
    css_chunk_is_bundle_safe, gzip_bytes_uncached, is_compressible_content_type, is_racy_mtime,
    is_sha16,
    map_logical_ui_path_to_disk, minify_css_bundle, ordered_ui_css_keys,
    pack_default_ui_esm_chunks, parse_strict_prefixed_path, read_confined_file_checked,
    stamp_public_cors_headers, stat_confined_file, strict_asset_mime, substitute_sw_placeholders,
    try_embedded_ui_assets_bundle, AssetManifest, CspNonce, EmbeddedPluginAssetPack,
    FileMetaStamp, UiCssBundleKind, EXTRA_UI_JS, GZIP_MIN_BYTES, MAX_UI_ASSET_BYTES,
    MIN_CLIENT_SCHEMA_VERSION, SANDBOX_ASSET_CSP, SHELL_SKELETON_CSS, SHELL_SKELETON_HTML,
    UI_ASSETS_ROOT_ENV, UI_CSS_BUNDLE_LOGICAL,
};
use crate::auth::TrustedProxy;
use crate::esm_bundle::{is_ui_esm_chunk_path, EXTRA_CSS_PREAMBLE};
use crate::frame::{
    build_static_asset_manifest, cap_asset_options_response, escape_html,
    finalize_static_frame_scoped_src_url, frame_err, is_cap_scoped_asset_path,
    is_frame_excluded_ui_asset, is_static_frame_core_asset_path, parse_frame_src_url,
    register_static_frame, render_static_frame_template, serve_static_frame_cap,
    stamp_cap_asset_headers, validate_static_frame_mint, verify_static_cap_asset,
    FrameMintRequest, FrameRegistry, ParsedFrameSrcUrl, MAX_FRAME_MINT_BODY_BYTES,
};
use crate::logo::{render_logo_asset, render_logo_svg, LogoAsset, LogoColors};
use crate::settings::{
    normalize_base_path, prefix_base_path, strip_base_path, validate_cors_origin,
    validate_feedback_github_repo, FeedbackDestination, IpCidr, DEFAULT_FEEDBACK_GITHUB_REPO,
};
use crate::tailscale::has_forbidden_pair_query_param;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, OriginalUri, Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use impromptu_core::lock_or_recover;
use reqwest::{redirect::Policy, Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, Mutex}};

mod plugin_assets;
mod proxy;
pub mod rate_limit;
pub use plugin_assets::UI_CAPABILITY_MICROPHONE;
pub use rate_limit::FrameRateLimitConfig;

/// Discovery protocol major version advertised by `GET /api/hello`.
pub const STATIC_UI_PROTOCOL_VERSION: u32 = 2;
/// Minimum compatible discovery protocol major version advertised by `GET /api/hello`.
pub const STATIC_UI_MIN_PROTOCOL_VERSION: u32 = 1;
/// Default maximum buffered request body size for the optional pass-through proxy (16 MiB).
pub const DEFAULT_MAX_PROXY_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum `<imp-frame>` HTML document size (256 KiB, `specs/service-topology.md` §3.3).
pub const MAX_FRAME_HTML_BYTES: u64 = 256 * 1024;
/// Placeholder replaced with a fresh per-request 128-bit nonce in `<imp-frame>` HTML templates.
pub const FRAME_NONCE_PLACEHOLDER: &str = "__IMP_CSP_NONCE__";

const MAX_DISK_ETAG_CACHE: usize = 4096;
const MAX_DOC_BYTES: u64 = 4 * 1024 * 1024;
const IMMUTABLE_CC: &str = "public, max-age=31536000, immutable";
const HTML_MIME: &str = "text/html; charset=utf-8";
const JSON_MIME: &str = "application/json; charset=utf-8";
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";
const PERMISSIONS_POLICY_MIC_SELF: &str = "camera=(), microphone=(self), geolocation=(), payment=(), usb=()";
const PERM_HDR: HeaderName = HeaderName::from_static("permissions-policy");
const CORP_HDR: HeaderName = HeaderName::from_static("cross-origin-resource-policy");
const UI_BUILD_ID_HDR: HeaderName = HeaderName::from_static("x-imp-ui-build-id");
const DEFAULT_MANIFEST_BYTES: &[u8] = include_bytes!("../static/manifest.webmanifest");
/// Exact legacy 96-byte iconless manifest stub previously embedded by host wrappers; upgraded to
/// [`DEFAULT_MANIFEST_BYTES`] while preserving any other custom manifest verbatim.
const LEGACY_ICONLESS_MANIFEST_STUB: &[u8] =
    br#"{"name":"Impromptu","short_name":"Impromptu","start_url":"/","display":"standalone","scope":"/"}"#;

fn render_canonical_static_shell(
    base_path: &str,
    hash: &str,
    ui_version: &str,
    has_shell_boot: bool,
    importmap_json: &str,
    css_links: &str,
) -> String {
    let boot_js = if has_shell_boot { "ui/shell_boot.js" } else { "ui/boot.js" };
    let esc_base = escape_html(base_path);
    let esc_hash = escape_html(hash);
    let esc_ver = escape_html(ui_version);
    let logo_v = LogoColors::default().cache_key();
    let manifest_href = prefix_base_path(base_path, "/manifest.webmanifest");
    format!(
        "<!doctype html>\n\
<html lang=\"en\" dir=\"ltr\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
  <meta name=\"color-scheme\" content=\"dark\">\n\
  <meta name=\"theme-color\" content=\"#282c34\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{esc_hash}\">\n\
  <meta name=\"imp-ui-build-id\" content=\"{esc_ver}\">\n\
  <meta name=\"imp-base-path\" content=\"{esc_base}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <script type=\"importmap\">{importmap_json}</script>\n\
  <style>{SHELL_SKELETON_CSS}</style>\n\
{css_links}\
  <link rel=\"manifest\" href=\"{manifest_href}\" crossorigin=\"use-credentials\">\n\
  <link rel=\"icon\" href=\"{esc_base}/icon-192.png?v={logo_v}\" type=\"image/png\" sizes=\"192x192\">\n\
  <link rel=\"icon\" href=\"{esc_base}/icon-512.png?v={logo_v}\" type=\"image/png\" sizes=\"512x512\">\n\
  <link rel=\"icon\" href=\"{esc_base}/favicon.svg?v={logo_v}\" type=\"image/svg+xml\" sizes=\"any\">\n\
  <link rel=\"apple-touch-icon\" href=\"{esc_base}/apple-touch-icon.png?v={logo_v}\" sizes=\"180x180\">\n\
  <meta name=\"mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-capable\" content=\"yes\">\n\
  <meta name=\"apple-mobile-web-app-status-bar-style\" content=\"default\">\n\
  <meta name=\"apple-mobile-web-app-title\" content=\"Impromptu\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\">{SHELL_SKELETON_HTML}</div>\n\
  <script type=\"module\" src=\"{esc_base}/assets/{esc_hash}/{boot_js}\"></script>\n\
</body>\n\
</html>\n"
    )
}

/// Renders the canonical static PWA shell HTML for [`StaticUiHost`] frontends and mobile runtimes.
pub fn build_static_shell_html(
    hash: &str,
    ui_version: &str,
    has_shell_boot: bool,
    base_path: &str,
) -> String {
    let importmap_json = build_importmap_json(base_path, hash).unwrap_or_else(|_| {
        format!(
            "{{\"imports\":{{\"@imp/theme\":\"{base_path}/assets/{hash}/ui/theme/index.js\",\"@imp/core/\":\"{base_path}/assets/{hash}/ui/core/\",\"@imp/components/\":\"{base_path}/assets/{hash}/ui/components/\"}}}}"
        )
    });
    let esc_base = escape_html(base_path);
    let esc_hash = escape_html(hash);
    let css_links = format!(
        "  <link rel=\"stylesheet\" href=\"{esc_base}/assets/{esc_hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
    );
    render_canonical_static_shell(
        base_path,
        hash,
        ui_version,
        has_shell_boot,
        &importmap_json,
        &css_links,
    )
}
const DEFAULT_FRAME_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Impromptu Frame\
</title></head><body><div id=\"imp-frame-root\" data-imp-frame=\"1\"></div>\
<script nonce=\"__IMP_CSP_NONCE__\">/* imp-frame sandbox host */</script></body></html>\n";
const STATIC_PAIR_HTML: &str = r##"<!doctype html><html lang="en" data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><meta name="theme-color" content="#282c34"><meta name="referrer" content="no-referrer"><title>Pair Device — Impromptu</title><link rel="manifest" href="__BASE__/manifest.webmanifest"><link rel="icon" href="__BASE__/favicon.svg" type="image/svg+xml" sizes="any"><style nonce="__NONCE__">:root{color-scheme:light dark;--bg:#21252b;--card:#282c34;--in:#21252b;--bd:#424854;--fg:#f1f3f8;--muted:#abb2bf;--ok:#98c379;--err:#ef5350;--btn:#1e62d0;--btn-fg:#fff}html[data-scheme="light"]{--bg:#e9ecf1;--card:#f3f4f6;--in:#ffffff;--bd:#6b7280;--fg:#111827;--muted:#4b5563;--ok:#166534;--err:#b91c1c;--btn:#1d4ed8;--btn-fg:#fff}body{margin:0;min-block-size:100dvh;display:grid;place-items:center;font:14px/1.45 ui-monospace,monospace;background:var(--bg);color:var(--fg);padding:max(16px,env(safe-area-inset-top,0px)) max(16px,env(safe-area-inset-right,0px)) max(16px,env(safe-area-inset-bottom,0px)) max(16px,env(safe-area-inset-left,0px));box-sizing:border-box}.card{inline-size:min(400px,100%);padding:20px;border-radius:6px;background:var(--card);border:1px solid var(--bd);box-sizing:border-box}h1{margin:0 0 8px;font-size:17px}label{display:block;margin:8px 0 4px;font-size:12px}.opt{color:var(--muted);font-weight:400}input,select,textarea,button,.btn{inline-size:100%;box-sizing:border-box;min-block-size:44px;padding:8px 10px;border-radius:6px;font:inherit;margin-block-end:10px}input,select,textarea{border:1px solid var(--bd);background:var(--in);color:var(--fg);font-size:16px}textarea{min-block-size:68px;resize:vertical}.prof-more{margin:0 0 10px}.prof-more>summary{list-style:none;display:flex;align-items:center;gap:6px;min-block-size:44px;font-size:12px;color:var(--muted);cursor:pointer;border-radius:6px;user-select:none}.prof-more>summary::-webkit-details-marker{display:none}.prof-more>summary::before{content:"\25B8";font-size:11px}.prof-more[open]>summary::before{content:"\25BE"}.prof-more>summary:focus-visible,input:focus-visible,select:focus-visible,textarea:focus-visible,button:focus-visible,.btn:focus-visible{outline:2px solid var(--btn);outline-offset:2px}button[type=submit]{border:0;background:var(--btn);color:var(--btn-fg);font-weight:600;cursor:pointer}.btn{display:inline-flex;align-items:center;justify-content:center;border:1px solid var(--bd);color:var(--fg);text-decoration:none}[hidden]{display:none}#code-ready{margin:0 0 10px;font-size:12px;color:var(--ok)}#pwa-hint{margin:0 0 10px;font-size:12px;color:var(--muted)}#err{color:var(--err);font-size:12px;min-block-size:16px;overflow-wrap:anywhere}</style></head><body data-base-path="__BASE__" data-default-store="__DEFSTORE__" data-stores="__STORES__" data-query-rejected="__QREJ__"><form class="card" id="pair-form" novalidate><h1>Connect to Impromptu</h1><p id="code-ready" role="status" hidden>Pairing code loaded from link. Tap Connect This Browser, or Open in Impromptu (iOS) on iPhone or iPad.</p><select id="store-sel" aria-label="Store"></select><div id="code-wrap"><label for="pair-code">Pairing code</label><input id="pair-code" type="text" placeholder="K7M4-P9Q2" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" maxlength="64"></div><label for="display-name">Display name <span class="opt">(optional)</span></label><input id="display-name" type="text" placeholder="e.g. Alex Rivera" autocomplete="name" maxlength="128"><details class="prof-more" id="profile-details"><summary>More profile details (optional)</summary><label for="profile-handle">Username</label><input id="profile-handle" type="text" placeholder="e.g. alex.r" autocomplete="username" autocapitalize="none" spellcheck="false" maxlength="33"><label for="profile-title">Role or title</label><input id="profile-title" type="text" placeholder="e.g. Engineer" autocomplete="organization-title" maxlength="128"><label for="profile-bio">Bio</label><textarea id="profile-bio" rows="2" placeholder="A short note about you" maxlength="500"></textarea></details><label for="device-label">Device label</label><input id="device-label" type="text" maxlength="128" value="Web Browser"><button type="submit" id="connect-btn">Connect This Browser</button><a class="btn" id="open-app" rel="noreferrer" hidden>Open in Impromptu (iOS)</a><p id="pwa-hint">On Android or desktop, connect this browser and install the PWA from your browser menu.</p><div id="err" role="alert" aria-live="polite">__ERR__</div></form><script nonce="__NONCE__">(function(){var b=document.body,base=b.getAttribute('data-base-path')||'',defStore=b.getAttribute('data-default-store')||'',stores=[],rawHash=location.hash||'';try{stores=JSON.parse(b.getAttribute('data-stores')||'[]');}catch(e){}try{history.replaceState(null,'',base+'/pair');}catch(e){}try{if(window.matchMedia&&window.matchMedia('(prefers-color-scheme: light)').matches){document.documentElement.setAttribute('data-scheme','light');}}catch(e){}var sel=document.getElementById('store-sel'),ce=document.getElementById('pair-code'),cr=document.getElementById('code-ready'),err=document.getElementById('err'),al=document.getElementById('open-app'),ph=document.getElementById('pwa-hint'),pd=document.getElementById('profile-details'),ua=navigator.userAgent||'',isIos=/iP(?:hone|ad|od)/i.test(ua)||(/Macintosh/i.test(ua)&&(navigator.maxTouchPoints||0)>1);if(ph)ph.hidden=isIos;if(!stores.length){sel.hidden=true;}else{stores.forEach(function(s,i){var o=document.createElement('option');o.value=String(i);o.textContent=(s.label||s.id)+' ('+s.url+')';sel.appendChild(o);if(defStore&&s.id===defStore){sel.value=String(i);}});}var pc='';if(b.getAttribute('data-query-rejected')==='1'){err.textContent='Pairing codes in the URL query string are rejected. Run imp pair for a fresh code.';}else if(rawHash.length>1){var hp=new URLSearchParams(rawHash.slice(1));pc=(hp.get('code')||'').trim();var hs=(hp.get('store')||'').replace(/\/+$/,'');if(hs){for(var i=0;i<stores.length;i++){if(String(stores[i].url||'').replace(/\/+$/,'')===hs){sel.value=String(i);break;}}}}rawHash='';function target(){var s=stores[Number(sel.value)||0];if(!s)return{webUrl:base+'/api/auth/pair/web',originUrl:location.origin+base,sameOrigin:true};var u=String(s.url||'').replace(/\/+$/,''),same=!!s.proxied||u.indexOf('/')===0||u===location.origin||u.indexOf(location.origin+'/')===0,useRoot=!!s.proxied&&(stores.length===1||(!!defStore&&s.id===defStore));return{webUrl:u+'/api/auth/pair/web',originUrl:useRoot?(location.origin+base):(u.indexOf('/')===0?(location.origin+u):u),sameOrigin:same};}function sync(){var c=pc||ce.value.trim(),t=target();cr.hidden=!pc;ce.placeholder=pc?'Loaded from link (optional override)':'K7M4-P9Q2';if(c&&isIos){al.href='impromptu://pair#code='+encodeURIComponent(c)+'&store='+encodeURIComponent(t.originUrl);al.hidden=false;}else{al.removeAttribute('href');al.hidden=true;}}ce.addEventListener('input',function(){pc='';sync();});sel.addEventListener('change',sync);sync();document.getElementById('pair-form').addEventListener('submit',async function(e){e.preventDefault();err.textContent='';var c=pc||ce.value.trim(),t=target();if(!c){err.textContent='Enter the pairing code.';return;}if(!t.sameOrigin){err.textContent='Cross-origin direct store pairing in browser is unsupported; use Open in Impromptu (iOS) or a proxied store.';return;}var dn=document.getElementById('display-name').value.trim(),hd=document.getElementById('profile-handle').value.trim().replace(/^@/,''),ti=document.getElementById('profile-title').value.trim(),bi=document.getElementById('profile-bio').value.replace(/\r\n?/g,'\n').trim(),prof={},hasProf=false;if(dn){prof.display_name=dn;hasProf=true;}if(hd){prof.handle=hd;hasProf=true;}if(ti){prof.title=ti;hasProf=true;}if(bi){prof.bio=bi;hasProf=true;}var payload={code:c,device_label:document.getElementById('device-label').value.trim()||'Web Browser',platform:'web'};if(hasProf){payload.profile=prof;}try{var r=await fetch(t.webUrl,{method:'POST',credentials:'same-origin',cache:'no-store',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)});if(r.ok){location.replace(base+'/');return;}var msg='';if(r.status===400||r.status===403){try{var d=await r.json();if(d&&typeof d.error==='string'&&d.error.trim()){msg=d.error.trim();}}catch(_e){}if(pd&&/'(handle|title|bio)'/.test(msg)){pd.open=true;}}err.textContent=msg||(r.status===401?'Pairing code is invalid, expired, or already used. Run imp pair for a fresh code.':(r.status===429?'Too many attempts. Wait a moment and try again.':'Pairing failed.'));}catch(ex){err.textContent='Network error during pairing.';}});})();</script></body></html>"##;

/// Non-secret declarative store endpoint descriptor exposed in `GET /api/hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreEndpoint { pub id: String, pub url: String, #[serde(skip_serializing_if = "Option::is_none")] pub label: Option<String>, pub proxied: bool }
impl StoreEndpoint {
    /// Creates a direct (non-proxied) store endpoint descriptor.
    pub fn direct(id: impl Into<String>, url: impl Into<String>) -> Self { Self { id: id.into(), url: url.into(), label: None, proxied: false } }
}

/// Resolves `IMP_UI_ASSETS_ROOT` from the process environment when non-empty.
pub fn ui_assets_root_from_env() -> Option<PathBuf> {
    let raw = std::env::var(UI_ASSETS_ROOT_ENV).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() { return None; }
    Some(impromptu_core::config::resolve_path(trimmed).unwrap_or_else(|| PathBuf::from(trimmed)))
}

/// Configuration for [`StaticUiHost`].
#[derive(Debug, Clone)]
pub struct StaticUiConfig {
    pub base_path: String, pub ui_dir: Option<PathBuf>,
    /// Optional live `IMP_UI_ASSETS_ROOT` overlay (may be absent at boot and swapped atomically).
    pub ui_assets_root: Option<PathBuf>,
    /// Relative plugin container subdirs searched under `ui_assets_root` (default `["packages"]`).
    pub ui_assets_plugin_subdirs: Vec<PathBuf>,
    pub default_stores: Vec<StoreEndpoint>,
    pub default_store: Option<String>, pub proxy_stores: BTreeMap<String, Url>, pub allowed_store_origins: Vec<String>,
    pub allow_any_https_store: bool, pub shell_script_hashes: Vec<String>,
    pub ui_version: String, pub asset_manifest_hash: String,
    pub max_proxy_body_bytes: usize, pub proxy_connect_timeout: Duration,
    pub trusted_proxies: Vec<IpCidr>, pub frame_rate_limit: FrameRateLimitConfig,
    /// Optional validated non-secret chat channel for in-app UI feedback (`[ui.feedback].channel`).
    pub feedback_channel: Option<String>,
    /// Default destination selected in the Feedback modal (`[ui.feedback].default_destination`).
    pub feedback_default_destination: FeedbackDestination,
    /// Optional validated GitHub `owner/repo` slug for Feedback issues (`[ui.feedback].github_repo`;
    /// defaults to [`DEFAULT_FEEDBACK_GITHUB_REPO`]).
    pub feedback_github_repo: Option<String>,
    /// Optional sanitized solo-owner display name exposed on `/api/mvp/plugins` (`None` on shared rosters).
    pub user_name: Option<String>,
    /// Streams `frontend_reload` on `GET /api/ui/events` so open pages follow `ui_assets_root`
    /// rebuilds. Development only: ignored without an overlay root.
    pub live_reload: bool,
}
impl Default for StaticUiConfig {
    fn default() -> Self {
        Self {
            base_path: String::new(), ui_dir: None,
            ui_assets_root: None, ui_assets_plugin_subdirs: vec![PathBuf::from("packages")],
            default_stores: Vec::new(), default_store: None, proxy_stores: BTreeMap::new(),
            allowed_store_origins: Vec::new(), allow_any_https_store: false, shell_script_hashes: Vec::new(),
            ui_version: env!("CARGO_PKG_VERSION").into(), asset_manifest_hash: "none".into(),
            max_proxy_body_bytes: DEFAULT_MAX_PROXY_BODY_BYTES, proxy_connect_timeout: Duration::from_secs(10),
            trusted_proxies: Vec::new(), frame_rate_limit: FrameRateLimitConfig::default(),
            feedback_channel: None,
            feedback_default_destination: FeedbackDestination::Github,
            feedback_github_repo: None,
            user_name: None,
            live_reload: false,
        }
    }
}

/// Overlay poll interval per `GET /api/ui/events` subscriber (longer than the overlay cache TTL).
const UI_EVENTS_POLL: Duration = Duration::from_millis(250);
/// Shell marker that tells Workbench to subscribe to `GET /api/ui/events`.
const LIVE_RELOAD_META: &str = "<meta name=\"imp-live-reload\" content=\"1\">";

/// Validated non-secret feedback routing metadata surfaced on `/config.json` and `/api/mvp/plugins`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StaticFeedbackMeta {
    pub(super) channel: Option<String>,
    pub(super) default_destination: FeedbackDestination,
    pub(super) github_repo: String,
}

impl StaticFeedbackMeta {
    pub(super) fn insert_into(&self, obj: &mut serde_json::Map<String, serde_json::Value>) {
        if let Some(ref ch) = self.channel {
            obj.insert("feedback_channel".into(), serde_json::json!(ch));
        }
        obj.insert(
            "feedback_default_destination".into(),
            serde_json::json!(self.default_destination.as_str()),
        );
        obj.insert("feedback_github_repo".into(), serde_json::json!(self.github_repo));
    }
}

/// Validates and trims an optional non-secret feedback channel name (`[a-z0-9][a-z0-9_-]*` with at
/// most one `::` separator, `1..=64` bytes; e.g. `main`, `imp::flywheel`, `ops::feedback`).
pub fn validate_static_feedback_channel(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("feedback_channel must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("feedback_channel must not be empty".into());
    }
    if trimmed.len() > 64 {
        return Err("feedback_channel must be at most 64 bytes".into());
    }
    let is_seg = |s: &str| {
        let mut bs = s.bytes();
        bs.next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && bs.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    };
    let valid = match trimmed.split_once("::") {
        Some((lhs, rhs)) => is_seg(lhs) && is_seg(rhs),
        None => is_seg(trimmed),
    };
    if !valid {
        return Err(format!(
            "feedback_channel '{trimmed}' must match [a-z0-9][a-z0-9_-]*(::[a-z0-9][a-z0-9_-]*)?"
        ));
    }
    Ok(trimmed.to_string())
}

/// Sanitizes an optional human display name for `StaticUiHost` `/api/mvp/plugins`.
/// Strips `human:` prefixes and `@domain` suffixes, rejects non-human principal prefixes and
/// generic placeholders (`human`, `owner`, `local`, `user`, `you`), and restricts characters to
/// `[A-Za-z0-9._-]` (lowercased, `<= 64` bytes) so filesystem paths or secrets are never surfaced.
pub fn sanitize_static_user_name(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["agent:", "role:", "system:", "store:", "node:"] {
        if lower.starts_with(forbidden) {
            return None;
        }
    }
    let without_prefix =
        lower.strip_prefix("human:").unwrap_or(&lower).trim().trim_start_matches('@');
    let local_part = without_prefix.split('@').next().unwrap_or("");
    let clean: String = local_part
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    if clean.is_empty() || matches!(clean.as_str(), "human" | "owner" | "local" | "user" | "you") {
        return None;
    }
    Some(clean)
}

/// Validation or construction error returned by [`StaticUiHostBuilder::build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticUiHostError { InvalidConfig(String), InvalidStore(String), InvalidAsset(String), HttpClient(String) }
impl fmt::Display for StaticUiHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(m) => write!(f, "invalid static UI config: {m}"),
            Self::InvalidStore(m) => write!(f, "invalid store config: {m}"),
            Self::InvalidAsset(m) => write!(f, "invalid embedded asset: {m}"),
            Self::HttpClient(m) => write!(f, "failed to build proxy HTTP client: {m}"),
        }
    }
}
impl std::error::Error for StaticUiHostError {}

pub use proxy::TAILSCALE_BRIDGE_TOKEN_HEADER;

/// Request extension attached strictly by an `SO_PEERCRED`-verified Tailscale
/// Serve Unix-domain socket listener (never on TCP connections).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedTailscaleUnixPeer {
    pub uid: u32,
}

/// Builder for [`StaticUiHost`].
pub struct StaticUiHostBuilder {
    config: StaticUiConfig, embedded: Vec<(String, Bytes)>,
    plugin_packs: Vec<EmbeddedPluginAssetPack>, enabled_plugins: Vec<String>, disabled_plugins: Vec<String>,
    #[cfg(unix)]
    tailscale_unix_upstream: Option<(String, PathBuf, zeroize::Zeroizing<String>)>,
}
impl StaticUiHostBuilder {
    /// Streams overlay rebuilds to open pages (see [`StaticUiConfig::live_reload`]).
    pub fn live_reload(mut self, on: bool) -> Self { self.config.live_reload = on; self }
    /// Registers one embedded asset (e.g. `"index.html"`, `"imp-frame.html"`, `"assets/<h>/a.js"`).
    pub fn embedded_asset(mut self, path: impl Into<String>, bytes: impl Into<Bytes>) -> Self { self.embedded.push((path.into(), bytes.into())); self }
    /// Registers multiple embedded static assets.
    pub fn embedded_assets<K: Into<String>, V: Into<Bytes>>(mut self, entries: impl IntoIterator<Item = (K, V)>) -> Self {
        self.embedded.extend(entries.into_iter().map(|(k, v)| (k.into(), v.into()))); self
    }
    /// Registers compile-time first-party (`Ring1a`) plugin UI asset packs.
    pub fn embedded_plugin_packs(mut self, packs: impl IntoIterator<Item = EmbeddedPluginAssetPack>) -> Self {
        self.plugin_packs.extend(packs); self
    }
    /// Explicitly enables named embedded plugins (including `default_enabled = false` packs) unless also listed in [`Self::disabled_plugins`].
    pub fn enabled_plugins<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.enabled_plugins.extend(names.into_iter().map(Into::into)); self
    }
    /// Disables the named plugins on this host (omitted from `enabled[]` and capability gates).
    pub fn disabled_plugins<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.disabled_plugins.extend(names.into_iter().map(Into::into)); self
    }
    /// Registers an internal Unix-domain socket bridge for proxying requests to
    /// `store_id` strictly when the incoming request carries [`VerifiedTailscaleUnixPeer`].
    #[cfg(unix)]
    pub fn tailscale_unix_upstream(
        mut self,
        store_id: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        bridge_token: impl Into<String>,
    ) -> Self {
        self.tailscale_unix_upstream =
            Some((store_id.into(), socket_path.into(), zeroize::Zeroizing::new(bridge_token.into())));
        self
    }
    /// Validates all configuration at the boundary and constructs a [`StaticUiHost`].
    pub fn build(self) -> Result<StaticUiHost, StaticUiHostError> {
        let cfg = self.config;
        let base_path = normalize_static_base_path(&cfg.base_path).map_err(StaticUiHostError::InvalidConfig)?;
        let feedback_channel = cfg
            .feedback_channel
            .as_deref()
            .map(validate_static_feedback_channel)
            .transpose()
            .map_err(StaticUiHostError::InvalidConfig)?;
        let feedback_github_repo = cfg
            .feedback_github_repo
            .as_deref()
            .map(validate_feedback_github_repo)
            .transpose()
            .map_err(StaticUiHostError::InvalidConfig)?
            .unwrap_or_else(|| DEFAULT_FEEDBACK_GITHUB_REPO.to_string());
        let feedback = StaticFeedbackMeta {
            channel: feedback_channel,
            default_destination: cfg.feedback_default_destination,
            github_repo: feedback_github_repo,
        };
        let user_name = match cfg.user_name.as_deref() {
            Some(raw) => Some(sanitize_static_user_name(raw).ok_or_else(|| {
                StaticUiHostError::InvalidConfig(
                    "user_name must be a safe non-generic human handle without paths or control characters".into(),
                )
            })?),
            None => None,
        };
        let meta_ok = |s: &str| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !meta_ok(&cfg.ui_version) || !meta_ok(&cfg.asset_manifest_hash) { return Err(StaticUiHostError::InvalidConfig("bad ui_version or manifest hash".into())); }
        if cfg.max_proxy_body_bytes == 0 || cfg.proxy_connect_timeout.is_zero() { return Err(StaticUiHostError::InvalidConfig("proxy limit/timeout must be > 0".into())); }
        cfg.frame_rate_limit.validate().map_err(StaticUiHostError::InvalidConfig)?;
        if cfg.ui_dir.is_some() && cfg.ui_assets_root.is_some() {
            return Err(StaticUiHostError::InvalidConfig("ui_dir and ui_assets_root are mutually exclusive".into()));
        }
        let ui_dir = cfg.ui_dir.as_deref().map(|d| {
            if !d.try_exists().map_err(|e| StaticUiHostError::InvalidConfig(format!("ui_dir {}: {e}", d.display())))? {
                return Err(StaticUiHostError::InvalidConfig(format!("ui_dir {} does not exist", d.display())));
            }
            let c = std::fs::canonicalize(d).map_err(|e| StaticUiHostError::InvalidConfig(format!("ui_dir {}: {e}", d.display())))?;
            c.is_dir().then_some(c).ok_or_else(|| StaticUiHostError::InvalidConfig("ui_dir is not a directory".into()))
        }).transpose()?;
        let live_reload = cfg.live_reload && cfg.ui_assets_root.is_some();
        let overlay_cfg = cfg.ui_assets_root.map(|root| plugin_assets::validate_overlay_config(root, cfg.ui_assets_plugin_subdirs)).transpose()?;
        let stores = proxy::validate_stores(cfg.default_stores, &cfg.proxy_stores, &base_path)?;
        proxy::validate_default_store(cfg.default_store.as_deref(), &stores)?;
        let (shell_csp, pair_csp_connect, shell_csp_connect) = build_csp_policies(&cfg.shell_script_hashes, &cfg.allowed_store_origins, &stores, cfg.allow_any_https_store)?;
        let shell_script_hashes = cfg.shell_script_hashes;
        let mut embedded = HashMap::with_capacity(self.embedded.len());
        for (raw, bytes) in self.embedded {
            let s = raw.strip_prefix('/').unwrap_or(&raw);
            let rel = parse_strict_prefixed_path(&format!("/{s}"), "/").map(|v| v.join("/")).filter(|j| j == s).ok_or_else(|| StaticUiHostError::InvalidAsset(raw.clone()))?;
            let cap = if rel == "imp-frame.html" || rel.starts_with("frame/") { MAX_FRAME_HTML_BYTES } else { MAX_UI_ASSET_BYTES };
            if (bytes.len() as u64) > cap { return Err(StaticUiHostError::InvalidAsset(format!("{rel} exceeds {cap}B"))); }
            let etag = weak_etag(&bytes).ok_or_else(|| StaticUiHostError::InvalidAsset(format!("{rel}: bad etag")))?;
            embedded.insert(rel, (bytes, etag));
        }
        let pack_state = plugin_assets::ingest_embedded_plugin_packs(&mut embedded, &self.plugin_packs, &self.enabled_plugins, &self.disabled_plugins)?;
        let disk_mf = ui_dir.as_deref().and_then(|d| read_confined_file_checked(d, &["dist", "asset_manifest.json"], MAX_DOC_BYTES).ok().flatten().or_else(|| read_confined_file_checked(d, &["asset_manifest.json"], MAX_DOC_BYTES).ok().flatten()));
        let emb_mf = embedded.get("dist/asset_manifest.json").or_else(|| embedded.get("asset_manifest.json")).map(|(b, _)| b.to_vec());
        let manifest = build_static_asset_manifest(&cfg.ui_version, &cfg.asset_manifest_hash, [&disk_mf, &emb_mf], embedded.iter().map(|(k, (b, _))| (k.as_str(), b.as_ref())));
        let boot_id = next_static_boot_id();
        let probe_json = build_probe_json(&boot_id, &cfg.ui_version);
        let (hello_json, config_json) = proxy::build_discovery_json(
            &cfg.ui_version,
            &cfg.asset_manifest_hash,
            &base_path,
            &stores,
            cfg.default_store.as_deref(),
            &feedback,
        );
        let version_json = build_version_json(&cfg.ui_version, &cfg.asset_manifest_hash);
        let mvp_raw = embedded.get("mvp_plugins.json").map(|(b, _)| b.clone()).unwrap_or_else(|| {
            plugin_assets::build_mvp_plugins_json(
                &cfg.ui_version,
                &cfg.asset_manifest_hash,
                &base_path,
                &embedded,
                &pack_state,
                &feedback,
                user_name.as_deref(),
            )
        });
        let embedded_plugins = plugin_assets::collect_embedded_plugins(&embedded, &base_path, &pack_state).map_err(StaticUiHostError::InvalidAsset)?;
        let overlay = overlay_cfg.map(|oc| {
            plugin_assets::OverlayState::new(
                oc,
                plugin_assets::OverlayBaseMeta {
                    ui_version: &cfg.ui_version,
                    manifest_hash: &cfg.asset_manifest_hash,
                    default_store: cfg.default_store.clone(),
                    feedback: feedback.clone(),
                    user_name: user_name.clone(),
                },
                &pack_state,
                &manifest.assets,
                &embedded,
            )
        });
        let mvp_etag = weak_etag(&mvp_raw).ok_or_else(|| StaticUiHostError::InvalidConfig("bad mvp etag".into()))?;
        let embedded_packed_plugins = pack_state.packed_plugins;
        let proxy_client = (!cfg.proxy_stores.is_empty()).then(|| Client::builder().redirect(Policy::none()).no_proxy().connect_timeout(cfg.proxy_connect_timeout).build().map_err(|e| StaticUiHostError::HttpClient(e.to_string()))).transpose()?;
        #[cfg(unix)]
        let tailscale_unix_upstream = self
            .tailscale_unix_upstream
            .map(|(id, sock, tok)| {
                proxy::TailscaleUnixUpstream::build(id, &sock, tok, &cfg.proxy_stores, cfg.proxy_connect_timeout)
            })
            .transpose()?;
        Ok(StaticUiHost { state: Arc::new(HostState {
            base_path, ui_dir, overlay, live_reload, boot_id, probe_json, embedded, embedded_plugins,
            embedded_packed_plugins,
            shell_csp, shell_csp_connect, shell_script_hashes, pair_csp_connect,
            stores, default_store: cfg.default_store, hello_json, config_json, version_json,
            mvp_plugins_json: (mvp_raw, mvp_etag), manifest, frames: FrameRegistry::default(),
            proxy_stores: cfg.proxy_stores, proxy_client,
            #[cfg(unix)]
            tailscale_unix_upstream,
            max_proxy_body_bytes: cfg.max_proxy_body_bytes,
            trusted_proxies: cfg.trusted_proxies, frame_limiter: Mutex::new(rate_limit::FrameRateLimiter::new(cfg.frame_rate_limit)),
            disk_etags: Mutex::new(DiskEtagCache::default()),
            css_bundle_cache: Mutex::new(None),
            inline_index_cache: Mutex::new(None),
            ui_esm_cache: Mutex::new(None),
            mvp_esm_cache: Mutex::new(None),
        }) })
    }
}

/// Stateless, cloneable static UI host ready to mount via [`Self::router`].
#[derive(Clone)]
pub struct StaticUiHost { state: Arc<HostState> }
impl StaticUiHost {
    /// Starts building a [`StaticUiHost`] from `config`.
    pub fn builder(config: StaticUiConfig) -> StaticUiHostBuilder {
        StaticUiHostBuilder {
            config, embedded: Vec::new(), plugin_packs: Vec::new(), enabled_plugins: Vec::new(), disabled_plugins: Vec::new(),
            #[cfg(unix)]
            tailscale_unix_upstream: None,
        }
    }
    /// Returns the declarative store descriptors advertised in `GET /api/hello`.
    pub fn stores(&self) -> &[StoreEndpoint] { &self.state.stores }
    /// Returns `true` when at least one `/stores/{store_id}/*` proxy upstream is configured.
    pub fn proxy_enabled(&self) -> bool { self.state.proxy_client.is_some() }

    /// Builds an [`axum::Router`] serving static assets, `<imp-frame>`, and optional proxy routes.
    pub fn router(&self) -> Router {
        let mut r = Router::new()
            .route("/", get(handle_root)).route("/index.html", get(handle_asset)).route("/shell.html", get(handle_asset))
            .route("/sw.js", get(handle_asset)).route("/manifest.webmanifest", get(handle_asset))
            .route("/assets", get(handle_asset).options(handle_asset_options))
            .route("/assets/{*rest}", get(handle_asset).options(handle_asset_options))
            .route("/plugin-assets", get(handle_asset)).route("/plugin-assets/{*rest}", get(handle_asset))
            .route("/imp-frame.html", get(handle_frame)).route("/frame/{*rest}", get(handle_frame))
            .route("/api/frame/{cap}", get(handle_get_frame_cap))
            .route("/pair", get(handle_pair)).route("/guardrails", get(handle_guardrails))
            .route("/llms.txt", get(|State(s): State<Arc<HostState>>, m: Method, h: HeaderMap| async move { serve_dist_doc(&s, &m, &h, "llms.txt", "text/plain; charset=utf-8", try_embedded_ui_assets_bundle().map(|b| b.llms_txt)).await }))
            .route("/custom-elements.json", get(|State(s): State<Arc<HostState>>, m: Method, h: HeaderMap| async move { serve_dist_doc(&s, &m, &h, "custom-elements.json", "application/json", try_embedded_ui_assets_bundle().map(|b| b.custom_elements_json)).await }))
            .route("/api/mvp/plugins", get(plugin_assets::handle_mvp_plugins)).route("/api/version", get(handle_version))
            .route("/api/ui/events", get(handle_ui_events))
            .route("/healthz", get(handle_probe)).route("/readyz", get(handle_probe))
            .route("/config.json", get(handle_config)).route("/api/hello", get(handle_hello))
            .route("/.well-known/impromptu", get(handle_hello))
            .merge(Router::new().route("/api/frame", post(handle_post_frame_cap)).layer(DefaultBodyLimit::max(MAX_FRAME_MINT_BODY_BYTES)));
        if self.proxy_enabled() {
            r = r
                .route("/api/auth/pair/web", post(proxy::handle_primary_pair_web))
                .route("/stores/{store_id}", any(proxy::handle_proxy))
                .route("/stores/{store_id}/", any(proxy::handle_proxy))
                .route("/stores/{store_id}/{*rest}", any(proxy::handle_proxy));
        }
        let inner = r.fallback(handle_fallback).layer(middleware::from_fn_with_state(Arc::clone(&self.state), cap_asset_mw)).with_state(Arc::clone(&self.state));
        if self.state.base_path.is_empty() { inner } else {
            Router::new().route("/.well-known/impromptu", get(handle_hello).with_state(Arc::clone(&self.state))).nest_service(&self.state.base_path, inner)
        }
    }
}

#[derive(Default)]
struct DiskEtagCache { entries: HashMap<String, (FileMetaStamp, HeaderValue)>, order: VecDeque<String> }
impl DiskEtagCache {
    fn insert(&mut self, rel: String, stamp: FileMetaStamp, etag: HeaderValue) {
        if let Some(slot) = self.entries.get_mut(&rel) { *slot = (stamp, etag); return; }
        while self.entries.len() >= MAX_DISK_ETAG_CACHE { let Some(oldest) = self.order.pop_front() else { break }; self.entries.remove(&oldest); }
        self.order.push_back(rel.clone()); self.entries.insert(rel, (stamp, etag));
    }
}

#[derive(Clone)]
struct CachedCssBundles {
    manifest_hash: String,
    shell: Option<(Bytes, HeaderValue)>,
    extra: Option<(Bytes, HeaderValue)>,
    /// `true` when `shell` is present and `ui/components-extra.css` will also return 200.
    both_ready: bool,
}

#[derive(Clone)]
struct CachedInlineIndex {
    shell_etag: HeaderValue,
    mvp_etag: HeaderValue,
    body: Bytes,
    etag: HeaderValue,
}

#[derive(Clone)]
struct CachedUiEsmPack {
    manifest_hash: String,
    has_extra_css: bool,
    chunks: BTreeMap<String, (Bytes, HeaderValue)>,
    replaced_modules: BTreeSet<String>,
    importmap_json: Option<String>,
}

struct CachedMvpPlugins {
    base_etag: HeaderValue,
    manifest_hash: String,
    has_extra_css: bool,
    payload: (Bytes, HeaderValue),
}

pub(super) struct HostState {
    base_path: String, ui_dir: Option<PathBuf>, overlay: Option<plugin_assets::OverlayState>, live_reload: bool,
    boot_id: String, probe_json: Bytes, embedded: HashMap<String, (Bytes, HeaderValue)>,
    embedded_plugins: plugin_assets::EmbeddedPlugins,
    embedded_packed_plugins: BTreeMap<(String, String), Arc<plugin_assets::CachedPluginEsmPack>>,
    shell_csp: HeaderValue, shell_csp_connect: String, shell_script_hashes: Vec<String>,
    pair_csp_connect: String, stores: Vec<StoreEndpoint>, default_store: Option<String>,
    hello_json: Bytes, config_json: Bytes, version_json: Bytes, mvp_plugins_json: (Bytes, HeaderValue),
    manifest: AssetManifest, frames: FrameRegistry,
    proxy_stores: BTreeMap<String, Url>, proxy_client: Option<Client>,
    #[cfg(unix)]
    tailscale_unix_upstream: Option<proxy::TailscaleUnixUpstream>,
    max_proxy_body_bytes: usize, trusted_proxies: Vec<IpCidr>,
    frame_limiter: Mutex<rate_limit::FrameRateLimiter>, disk_etags: Mutex<DiskEtagCache>,
    css_bundle_cache: Mutex<Option<CachedCssBundles>>,
    inline_index_cache: Mutex<Option<CachedInlineIndex>>,
    ui_esm_cache: Mutex<Option<Arc<CachedUiEsmPack>>>,
    mvp_esm_cache: Mutex<Option<CachedMvpPlugins>>,
}

#[derive(Clone, Copy)]
enum AssetKind { Shell, Plain, Sandboxed }
pub(super) enum Lookup { NotModified(HeaderValue), Found(Bytes, HeaderValue), Absent }

async fn handle_probe(State(s): State<Arc<HostState>>) -> Response {
    let body = plugin_assets::refresh_overlay(&s).await.map_or_else(|| s.probe_json.clone(), |ov| ov.probe_json.clone());
    json_resp(StatusCode::OK, body)
}
async fn handle_hello(State(s): State<Arc<HostState>>) -> Response {
    let body = plugin_assets::refresh_overlay(&s).await.map_or_else(|| s.hello_json.clone(), |ov| ov.hello_json.clone());
    json_resp(StatusCode::OK, body)
}
async fn handle_config(State(s): State<Arc<HostState>>) -> Response {
    let body = plugin_assets::refresh_overlay(&s).await.map_or_else(|| s.config_json.clone(), |ov| ov.config_json.clone());
    json_resp(StatusCode::OK, body)
}
async fn handle_version(State(s): State<Arc<HostState>>) -> Response {
    let body = plugin_assets::refresh_overlay(&s).await.map_or_else(|| s.version_json.clone(), |ov| ov.version_json.clone());
    let mut r = json_resp(StatusCode::OK, body);
    r.headers_mut().insert(header::VARY, HeaderValue::from_static("Cookie, Authorization")); r
}
/// Streams the served UI build ID (`frontend_reload`) on connect and after each settled overlay
/// rebuild. `404` unless live reload is active, so production hosts hold no extra connections.
async fn handle_ui_events(State(s): State<Arc<HostState>>) -> Response {
    if !s.live_reload { return StatusCode::NOT_FOUND.into_response(); }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(1);
    tokio::spawn(async move {
        let (mut sent, mut seen) = (None::<String>, None::<String>);
        loop {
            let ver = plugin_assets::refresh_overlay(&s).await
                .map_or_else(|| s.manifest.ui_version.clone(), |ov| ov.manifest.ui_version.clone());
            // Compilers emit files one by one: announce a build only once two polls agree on it.
            if seen.as_ref() == Some(&ver) && sent.as_ref() != Some(&ver) {
                let data = serde_json::json!({ "ui_version": ver }).to_string();
                if tx.send(Ok(Event::default().event("frontend_reload").data(data))).await.is_err() { return; }
                sent = Some(ver.clone());
            }
            seen = Some(ver);
            tokio::select! {
                () = tx.closed() => return,
                () = tokio::time::sleep(UI_EVENTS_POLL) => {}
            }
        }
    });
    let mut r = Sse::new(tokio_stream::wrappers::ReceiverStream::new(rx)).keep_alive(KeepAlive::default()).into_response();
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, no-transform"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no")); r
}
fn json_resp(status: StatusCode, body: Bytes) -> Response {
    (status, [(header::CONTENT_TYPE, JSON_MIME), (header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body).into_response()
}
fn rel_req_path<'a>(state: &HostState, uri: &'a axum::http::Uri) -> Result<&'a str, StatusCode> {
    strip_base_path(uri.path(), &state.base_path).ok_or(StatusCode::NOT_FOUND)
}
fn logical_ui_asset(rel: &str) -> Option<&str> {
    let rest = rel.strip_prefix("assets/")?;
    Some(rest.split_once('/').filter(|(h, _)| is_sha16(h)).map_or(rest, |(_, r)| r))
}
fn is_frame_excluded_asset(rel: &str) -> bool {
    is_frame_excluded_ui_asset(logical_ui_asset(rel).unwrap_or(rel))
}
fn is_host_worker_asset(rel: &str) -> bool {
    logical_ui_asset(rel) == Some("ui/core/host/sse_worker.js")
}

struct AssetRoute { rel: String, segs: Vec<String>, mime: &'static str, cc: &'static str, kind: AssetKind }

fn resolve_asset_route(raw: &str) -> Result<AssetRoute, StatusCode> {
    let root = match raw {
        "/" | "/index.html" => Some(("index.html", HTML_MIME, AssetKind::Shell)),
        "/shell.html" => Some(("shell.html", HTML_MIME, AssetKind::Shell)),
        "/sw.js" => Some(("sw.js", "text/javascript; charset=utf-8", AssetKind::Plain)),
        "/manifest.webmanifest" | "/manifest.json" => Some(("manifest.webmanifest", "application/manifest+json; charset=utf-8", AssetKind::Plain)),
        _ => None,
    };
    if let Some((rel, mime, kind)) = root { return Ok(AssetRoute { rel: rel.into(), segs: vec![rel.into()], mime, cc: "no-cache", kind }); }
    let (dir, prefix, hidx) = if raw.starts_with("/assets/") { ("assets", "/assets/", 0) }
        else if raw.starts_with("/plugin-assets/") { ("plugin-assets", "/plugin-assets/", 1) } else { return Err(StatusCode::NOT_FOUND); };
    let tail = parse_strict_prefixed_path(raw, prefix).ok_or(StatusCode::BAD_REQUEST)?;
    if dir == "assets" && ((tail.first().map(String::as_str) == Some("ui") && tail.get(1).map(String::as_str) == Some("gallery"))
        || (tail.first().is_some_and(|s| is_sha16(s)) && tail.get(1).map(String::as_str) == Some("ui") && tail.get(2).map(String::as_str) == Some("gallery")))
    { return Err(StatusCode::NOT_FOUND); }
    let hashed = (tail.len() > hidx + 1 && is_sha16(&tail[hidx])) || tail.last().is_some_and(|n| {
        n.rsplit_once('.').and_then(|(s, _)| s.rsplit_once(['.', '-']))
            .is_some_and(|(_, t)| (8..=64).contains(&t.len()) && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    });
    let segs: Vec<String> = std::iter::once(dir.to_string()).chain(tail).collect();
    let rel = segs.join("/");
    let mime = strict_asset_mime(&rel).ok_or(StatusCode::NOT_FOUND)?;
    Ok(AssetRoute { rel, segs, mime, cc: if hashed { IMMUTABLE_CC } else { "no-cache" }, kind: AssetKind::Sandboxed })
}

async fn load_asset(state: &Arc<HostState>, rel: &str, segs: Vec<String>, cap: u64, cond: Option<&HeaderMap>) -> Result<Lookup, StatusCode> {
    let ov = plugin_assets::refresh_overlay(state).await;
    load_asset_with_overlay(state, ov.as_deref(), rel, segs, cap, cond).await
}

async fn load_asset_with_overlay(state: &Arc<HostState>, ov: Option<&plugin_assets::OverlaySnapshot>, rel: &str, segs: Vec<String>, cap: u64, cond: Option<&HeaderMap>) -> Result<Lookup, StatusCode> {
    load_asset_with_overlay_mode(state, ov, rel, segs, cap, cond, false).await
}

async fn load_asset_with_overlay_mode(state: &Arc<HostState>, ov: Option<&plugin_assets::OverlaySnapshot>, rel: &str, segs: Vec<String>, cap: u64, cond: Option<&HeaderMap>, for_frame: bool) -> Result<Lookup, StatusCode> {
    if let Some(ov) = ov {
        let hit = plugin_assets::load_overlay_asset(state, ov, rel, &segs, cap, cond, for_frame).await?;
        if !matches!(hit, Lookup::Absent) { return Ok(hit); }
        let css = try_load_synthesized_ui_css_bundle(state, Some(ov), &segs, cond).await?;
        if !matches!(css, Lookup::Absent) || for_frame { return Ok(css); }
        return try_load_synthesized_ui_esm_chunk(state, Some(ov), &segs, cond).await;
    }
    let embedded_plugin_asset = segs.len() >= 4 && segs[0] == "plugin-assets" && {
        let key = (segs[1].clone(), segs[2].clone());
        state.embedded_plugins.ring1.contains(&key)
            || state.embedded_plugins.sandboxed.contains_key(&key)
            || state.embedded_packed_plugins.contains_key(&key)
            || state.embedded.contains_key(rel)
    };
    if !embedded_plugin_asset {
        if let Some(root) = state.ui_dir.clone() {
            let (st, rc, segs_c, hdrs) = (Arc::clone(state), rel.to_string(), segs.clone(), cond.cloned());
            let res = tokio::task::spawn_blocking(move || load_disk(&st, &root, &rc, &segs_c, cap, hdrs.as_ref())).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            if !matches!(res, Lookup::Absent) { return Ok(res); }
        }
    }
    if segs.len() >= 4 && segs[0] == "plugin-assets" {
        let packed = plugin_assets::lookup_embedded_plugin_asset(state, &segs[1], &segs[2], &segs[3..].join("/"), cond, for_frame);
        if !matches!(packed, Lookup::Absent) { return Ok(packed); }
    }
    let emb = lookup_embedded(state, rel, cond);
    if !matches!(emb, Lookup::Absent) { return Ok(emb); }
    let css = try_load_synthesized_ui_css_bundle(state, None, &segs, cond).await?;
    if !matches!(css, Lookup::Absent) || for_frame { return Ok(css); }
    try_load_synthesized_ui_esm_chunk(state, None, &segs, cond).await
}

fn parse_ui_css_bundle_request(segs: &[String], active_hash: &str) -> Option<UiCssBundleKind> {
    match segs {
        [a, h, u, f] if a == "assets" && h == active_hash && u == "ui" => match f.as_str() {
            "bundle.css" => Some(UiCssBundleKind::Shell),
            "components-extra.css" => Some(UiCssBundleKind::Extra),
            _ => None,
        },
        _ => None,
    }
}

async fn load_raw_ui_asset_bytes(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
    active_hash: &str,
    logical_key: &str,
) -> Result<Option<Bytes>, StatusCode> {
    let mut segs = Vec::with_capacity(4);
    segs.push("assets".to_string());
    segs.push(active_hash.to_string());
    segs.extend(logical_key.split('/').map(str::to_string));
    let rel = segs.join("/");
    if let Some(ov_snap) = ov {
        return match plugin_assets::load_overlay_asset(state, ov_snap, &rel, &segs, MAX_UI_ASSET_BYTES, None, false).await? {
            Lookup::Found(b, _) => Ok(Some(b)),
            _ => Ok(None),
        };
    }
    if let Some(root) = state.ui_dir.clone() {
        let logical = logical_key.to_string();
        let segs_c = segs.clone();
        let disk = tokio::task::spawn_blocking(move || -> Result<Option<Bytes>, StatusCode> {
            let refs: Vec<&str> = segs_c.iter().map(String::as_str).collect();
            if let Some(data) = read_confined_file_checked(&root, &refs, MAX_UI_ASSET_BYTES).map_err(|_| StatusCode::FORBIDDEN)? {
                return Ok(Some(Bytes::from(data)));
            }
            for cand in map_logical_ui_path_to_disk(&logical) {
                let crefs: Vec<&str> = cand.iter().map(String::as_str).collect();
                if let Some(data) = read_confined_file_checked(&root, &crefs, MAX_UI_ASSET_BYTES).map_err(|_| StatusCode::FORBIDDEN)? {
                    return Ok(Some(Bytes::from(data)));
                }
            }
            Ok(None)
        }).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
        if disk.is_some() { return Ok(disk); }
    }
    if let Some((b, _)) = state.embedded.get(&rel).or_else(|| state.embedded.get(&format!("assets/{logical_key}"))) {
        return Ok(Some(b.clone()));
    }
    Ok(None)
}

async fn resolve_synthesized_css_bundles(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
) -> Result<CachedCssBundles, StatusCode> {
    let active_mf = ov.map_or(&state.manifest, |o| &o.manifest);
    let active_hash = active_mf.asset_manifest_hash.as_str();
    let cacheable = state.ui_dir.is_none();
    if cacheable {
        if let Some(hit) = lock_or_recover(&state.css_bundle_cache).as_ref().filter(|c| c.manifest_hash == active_hash).cloned() {
            return Ok(hit);
        }
    }
    let build_one = |kind: UiCssBundleKind, entries: &[(String, Bytes)]| -> Option<(Bytes, HeaderValue)> {
        if entries.is_empty() { return None; }
        let sheets: Vec<(&str, &[u8])> = entries.iter().map(|(k, b)| (k.strip_prefix("ui/").unwrap_or(k.as_str()), b.as_ref())).collect();
        let (raw, _map) = minify_css_bundle(kind.file_name(), &sheets);
        if (raw.len() as u64) > MAX_UI_ASSET_BYTES { return None; }
        let etag = weak_etag(&raw)?;
        Some((Bytes::from(raw), etag))
    };

    let extra_keys: Vec<String> = ordered_ui_css_keys(active_mf, UiCssBundleKind::Extra).into_iter().map(str::to_string).collect();
    let mut extra_safe = true;
    let mut extra_entries = Vec::with_capacity(extra_keys.len());
    for key in &extra_keys {
        match load_raw_ui_asset_bytes(state, ov, active_hash, key).await {
            Ok(Some(b)) if css_chunk_is_bundle_safe(&b) => extra_entries.push((key.clone(), b)),
            _ => { extra_safe = false; break; }
        }
    }
    let extra = if extra_safe { build_one(UiCssBundleKind::Extra, &extra_entries) } else { None };

    let shell_keys: Vec<String> = ordered_ui_css_keys(active_mf, UiCssBundleKind::Shell).into_iter().map(str::to_string).collect();
    let mut shell_safe = extra_safe && !shell_keys.is_empty();
    let mut shell_entries = Vec::with_capacity(shell_keys.len());
    if shell_safe {
        for key in &shell_keys {
            match load_raw_ui_asset_bytes(state, ov, active_hash, key).await {
                Ok(Some(b)) if css_chunk_is_bundle_safe(&b) => shell_entries.push((key.clone(), b)),
                _ => { shell_safe = false; break; }
            }
        }
    }
    let shell = if shell_safe { build_one(UiCssBundleKind::Shell, &shell_entries) } else { None };
    let both_ready = shell.is_some() && extra.is_some();
    let built = CachedCssBundles { manifest_hash: active_hash.to_string(), shell, extra, both_ready };
    if cacheable {
        *lock_or_recover(&state.css_bundle_cache) = Some(built.clone());
    }
    Ok(built)
}

async fn try_load_synthesized_ui_css_bundle(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
    segs: &[String],
    cond: Option<&HeaderMap>,
) -> Result<Lookup, StatusCode> {
    let active_mf = ov.map_or(&state.manifest, |o| &o.manifest);
    let Some(kind) = parse_ui_css_bundle_request(segs, &active_mf.asset_manifest_hash) else {
        return Ok(Lookup::Absent);
    };
    let bundles = resolve_synthesized_css_bundles(state, ov).await?;
    let hit = match kind {
        UiCssBundleKind::Shell | UiCssBundleKind::NonLazy => bundles.shell,
        UiCssBundleKind::Extra => bundles.extra,
    };
    let Some((bytes, etag)) = hit else { return Ok(Lookup::Absent) };
    if cond.is_some_and(|h| etag.to_str().is_ok_and(|s| if_none_match_weak(h, s))) {
        Ok(Lookup::NotModified(etag))
    } else {
        Ok(Lookup::Found(bytes, etag))
    }
}

async fn resolve_synthesized_ui_esm_pack(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
    has_extra_css: bool,
) -> Result<Option<Arc<CachedUiEsmPack>>, StatusCode> {
    let active_mf = ov.map_or(&state.manifest, |o| &o.manifest);
    let active_hash = active_mf.asset_manifest_hash.as_str();
    if !is_sha16(active_hash) {
        return Ok(None);
    }
    let cacheable = state.ui_dir.is_none();
    if cacheable {
        if let Some(hit) = lock_or_recover(&state.ui_esm_cache)
            .as_ref()
            .filter(|c| c.manifest_hash == active_hash && c.has_extra_css == has_extra_css)
            .map(Arc::clone)
        {
            return Ok(Some(hit));
        }
    }
    let mut keys: BTreeSet<String> = active_mf
        .assets
        .keys()
        .filter(|k| k.ends_with(".js") || k.ends_with(".mjs"))
        .cloned()
        .collect();
    if ov.is_none() {
        let pfx = format!("assets/{active_hash}/");
        for k in state.embedded.keys() {
            if let Some(logical) = k.strip_prefix(&pfx) {
                if logical.ends_with(".js") || logical.ends_with(".mjs") {
                    keys.insert(logical.to_string());
                }
            }
        }
    }
    let mut sources = BTreeMap::new();
    for key in &keys {
        if key.starts_with("ui/gallery/") {
            continue;
        }
        if let Ok(Some(b)) = load_raw_ui_asset_bytes(state, ov, active_hash, key).await {
            if let Ok(txt) = std::str::from_utf8(&b) {
                sources.insert(key.clone(), txt.to_string());
            }
        }
    }
    let packable = sources.keys().filter(|k| {
        k.starts_with("ui/theme/") || k.starts_with("ui/core/") || k.starts_with("ui/components/")
    }).count();
    if packable < 2 {
        let empty = Arc::new(CachedUiEsmPack {
            manifest_hash: active_hash.to_string(),
            has_extra_css,
            chunks: BTreeMap::new(),
            replaced_modules: BTreeSet::new(),
            importmap_json: None,
        });
        if cacheable {
            *lock_or_recover(&state.ui_esm_cache) = Some(Arc::clone(&empty));
        }
        return Ok(Some(empty));
    }
    let base_path = state.base_path.clone();
    let hash_owned = active_hash.to_string();
    let built = tokio::task::spawn_blocking(move || {
        let mut plan = pack_default_ui_esm_chunks(&sources, has_extra_css, &keys);
        for err in &plan.fallbacks {
            eprintln!("[impromptu-ui] ui esm chunk fallback: {err}");
        }
        let mut chunks = BTreeMap::new();
        for (lp, ch) in std::mem::take(&mut plan.chunks) {
            if (ch.bytes.len() as u64) > MAX_UI_ASSET_BYTES {
                return CachedUiEsmPack {
                    manifest_hash: hash_owned,
                    has_extra_css,
                    chunks: BTreeMap::new(),
                    replaced_modules: BTreeSet::new(),
                    importmap_json: None,
                };
            }
            let Some(etag) = weak_etag(&ch.bytes) else {
                return CachedUiEsmPack {
                    manifest_hash: hash_owned,
                    has_extra_css,
                    chunks: BTreeMap::new(),
                    replaced_modules: BTreeSet::new(),
                    importmap_json: None,
                };
            };
            chunks.insert(lp, (Bytes::from(ch.bytes), etag));
        }
        let importmap_json = (!chunks.is_empty() && !plan.module_map.is_empty())
            .then(|| build_importmap_json_with_esm(&base_path, &hash_owned, Some(&plan)).ok())
            .flatten();
        let replaced_modules = if importmap_json.is_some() {
            plan.replaced_modules
        } else {
            BTreeSet::new()
        };
        CachedUiEsmPack {
            manifest_hash: hash_owned,
            has_extra_css,
            chunks,
            replaced_modules,
            importmap_json,
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let arc = Arc::new(built);
    if cacheable {
        *lock_or_recover(&state.ui_esm_cache) = Some(Arc::clone(&arc));
    }
    Ok(Some(arc))
}

async fn try_load_synthesized_ui_esm_chunk(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
    segs: &[String],
    cond: Option<&HeaderMap>,
) -> Result<Lookup, StatusCode> {
    let active_mf = ov.map_or(&state.manifest, |o| &o.manifest);
    if segs.len() < 4 || segs[0] != "assets" || segs[1] != active_mf.asset_manifest_hash {
        return Ok(Lookup::Absent);
    }
    let logical = segs[2..].join("/");
    if !is_ui_esm_chunk_path(&logical) {
        return Ok(Lookup::Absent);
    }
    let has_extra_css = is_ui_css_bundled(state, ov).await?;
    let Some(pack) = resolve_synthesized_ui_esm_pack(state, ov, has_extra_css).await? else {
        return Ok(Lookup::Absent);
    };
    let Some((bytes, etag)) = pack.chunks.get(&logical) else {
        return Ok(Lookup::Absent);
    };
    Ok(lookup_pair(bytes, etag, cond))
}

pub(super) fn lookup_pair(bytes: &Bytes, etag: &HeaderValue, cond: Option<&HeaderMap>) -> Lookup {
    if cond.is_some_and(|h| etag.to_str().is_ok_and(|s| if_none_match_weak(h, s))) {
        Lookup::NotModified(etag.clone())
    } else {
        Lookup::Found(bytes.clone(), etag.clone())
    }
}

pub(super) fn lookup_embedded(state: &HostState, rel: &str, cond: Option<&HeaderMap>) -> Lookup {
    let Some((bytes, etag)) = state.embedded.get(rel) else { return Lookup::Absent };
    lookup_pair(bytes, etag, cond)
}

fn load_disk(state: &HostState, root: &Path, rel: &str, segs: &[String], cap: u64, cond: Option<&HeaderMap>) -> Result<Lookup, StatusCode> {
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let Some((_, stamp)) = stat_confined_file(root, &refs, cap).map_err(|_| StatusCode::FORBIDDEN)? else { return Ok(Lookup::Absent) };
    let matches = |e: &HeaderValue| cond.is_some_and(|h| e.to_str().is_ok_and(|s| if_none_match_weak(h, s)));
    let stable = cond.is_some() && !is_racy_mtime(stamp);
    if stable {
        if let Some(etag) = lock_or_recover(&state.disk_etags).entries.get(rel).filter(|(s, _)| *s == stamp).map(|(_, e)| e.clone()).filter(matches) {
            return Ok(Lookup::NotModified(etag));
        }
    }
    let Some(data) = read_confined_file_checked(root, &refs, cap).map_err(|_| StatusCode::FORBIDDEN)? else { return Ok(Lookup::Absent) };
    let etag = weak_etag(&data).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    if stable && matches!(stat_confined_file(root, &refs, cap), Ok(Some((_, p))) if p == stamp) {
        lock_or_recover(&state.disk_etags).insert(rel.to_string(), stamp, etag.clone());
    }
    Ok(if matches(&etag) { Lookup::NotModified(etag) } else { Lookup::Found(Bytes::from(data), etag) })
}

fn etag_sha256_digest(etag: &HeaderValue, bytes: &[u8]) -> [u8; 32] {
    if let Some(hex_str) = etag
        .to_str()
        .ok()
        .and_then(|s| s.strip_prefix("W/\""))
        .and_then(|s| s.strip_suffix('"'))
    {
        let mut out = [0u8; 32];
        if hex_str.len() == 64 && hex::decode_to_slice(hex_str, &mut out).is_ok() {
            return out;
        }
    }
    Sha256::digest(bytes).into()
}

fn serve_bytes_cached(method: &Method, headers: &HeaderMap, bytes: Bytes, mime: &'static str, cc: &'static str, etag: Option<HeaderValue>) -> Result<Response, StatusCode> {
    serve_bytes_with_gzip_policy(method, headers, bytes, mime, cc, etag, true)
}

fn serve_bytes_with_gzip_policy(
    method: &Method,
    headers: &HeaderMap,
    bytes: Bytes,
    mime: &'static str,
    cc: &'static str,
    etag: Option<HeaderValue>,
    cache_gzip: bool,
) -> Result<Response, StatusCode> {
    let etag = match etag { Some(e) => e, None => weak_etag(&bytes).ok_or(StatusCode::INTERNAL_SERVER_ERROR)? };
    let compressible = is_compressible_content_type(mime);
    let not_modified = etag.to_str().is_ok_and(|s| if_none_match_weak(headers, s));
    let (status, body, len, gzipped) = if not_modified {
        (StatusCode::NOT_MODIFIED, Body::empty(), 0, false)
    } else {
        let gz = if compressible && bytes.len() >= GZIP_MIN_BYTES && accepts_gzip(headers) {
            if cache_gzip {
                cached_gzip_for_digest(etag_sha256_digest(&etag, &bytes), &bytes)
            } else {
                gzip_bytes_uncached(&bytes)
            }
        } else {
            None
        };
        let (payload, is_gz) = match gz { Some(g) => (g, true), None => (bytes, false) };
        let plen = payload.len();
        let b = if *method == Method::HEAD { Body::empty() } else { Body::from(payload) };
        (StatusCode::OK, b, plen, is_gz)
    };
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(header::ETAG, etag); h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")); h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if compressible {
        append_vary_accept_encoding(h);
    }
    if status == StatusCode::OK {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        if gzipped {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        if *method == Method::HEAD || gzipped {
            if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
                h.insert(header::CONTENT_LENGTH, cl);
            }
        }
    }
    Ok(resp)
}

async fn handle_root(State(state): State<Arc<HostState>>, OriginalUri(uri): OriginalUri, req: Request) -> Result<Response, StatusCode> {
    if proxy::has_pair_query(uri.query()) {
        if let Some(store_id) = proxy::primary_proxy_store(&state) {
            // Forward only the bare `pair=` marker so the raw bootstrap token is never
            // echoed, logged, or burned on GET/HEAD (INV-CLOUD-05).
            return proxy::proxy_to_store(&state, store_id, "", Some("pair="), req).await;
        }
    }
    let rel_path = rel_req_path(&state, &uri)?;
    serve_resolved_asset(&state, req.method(), req.headers(), rel_path, uri.query(), resolve_asset_route(rel_path)?).await
}

async fn handle_asset(State(state): State<Arc<HostState>>, method: Method, OriginalUri(uri): OriginalUri, headers: HeaderMap) -> Result<Response, StatusCode> {
    let rel_path = rel_req_path(&state, &uri)?;
    serve_resolved_asset(&state, &method, &headers, rel_path, uri.query(), resolve_asset_route(rel_path)?).await
}

fn is_static_shell_html(txt: &str) -> bool {
    txt.contains("name=\"imp-static-shell\"")
        || txt.contains("name='imp-static-shell'")
        || txt.contains("data-imp-static-ui=\"1\"")
        || txt.contains("data-imp-static-ui='1'")
}

fn is_legacy_manifest_stub(raw: &[u8]) -> bool {
    raw == LEGACY_ICONLESS_MANIFEST_STUB
}

fn extract_inline_importmap_body(html: &str) -> Option<&str> {
    for tag in ["<script type=\"importmap\">", "<script type='importmap'>"] {
        if let Some(idx) = html.find(tag) {
            let start = idx + tag.len();
            let end = html[start..].find("</script>")? + start;
            return Some(&html[start..end]);
        }
    }
    None
}

fn build_shell_csp_with_extra_hashes(
    state: &HostState,
    extra_script_hashes: &[String],
    extra_style_hashes: &[String],
) -> HeaderValue {
    if extra_script_hashes.is_empty() && extra_style_hashes.is_empty() {
        return state.shell_csp.clone();
    }
    let mut script_hashes =
        Vec::with_capacity(state.shell_script_hashes.len() + extra_script_hashes.len());
    script_hashes.extend(state.shell_script_hashes.iter().cloned());
    for h in extra_script_hashes {
        if !script_hashes.contains(h) {
            script_hashes.push(h.clone());
        }
    }
    let csp = build_v2_static_shell_csp(&script_hashes, extra_style_hashes)
        .replacen("connect-src 'self'", &state.shell_csp_connect, 1);
    HeaderValue::from_str(&csp).unwrap_or_else(|_| state.shell_csp.clone())
}

fn canonical_importmap_matches(im: &str, base_path: &str, hash: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(im) else {
        return false;
    };
    let Some(obj) = val.as_object() else { return false };
    if obj.len() != 1 {
        return false;
    }
    let Some(imports) = obj.get("imports").and_then(|v| v.as_object()) else {
        return false;
    };
    if imports.len() != 3 {
        return false;
    }
    for pfx in [base_path, "."] {
        let theme = format!("{pfx}/assets/{hash}/ui/theme/index.js");
        let core = format!("{pfx}/assets/{hash}/ui/core/");
        let comps = format!("{pfx}/assets/{hash}/ui/components/");
        if imports.get("@imp/theme").and_then(|v| v.as_str()) == Some(theme.as_str())
            && imports.get("@imp/core/").and_then(|v| v.as_str()) == Some(core.as_str())
            && imports.get("@imp/components/").and_then(|v| v.as_str()) == Some(comps.as_str())
        {
            return true;
        }
    }
    false
}

fn canonical_shell_hashes_in_html(
    html: &str,
    base_path: &str,
    active_mf: &AssetManifest,
) -> (Vec<String>, Vec<String>) {
    let mut script_hashes = Vec::new();
    let mut style_hashes = Vec::new();
    let hash = &active_mf.asset_manifest_hash;
    if !active_mf.theme_bootstrap.is_empty()
        && html.contains(&format!("<script>{}</script>", active_mf.theme_bootstrap))
    {
        script_hashes.push(csp_sha256_source(&active_mf.theme_bootstrap));
    }
    if let Some(im) = extract_inline_importmap_body(html) {
        if canonical_importmap_matches(im, base_path, hash) {
            script_hashes.push(csp_sha256_source(im));
        }
    }
    if html.contains(&format!("<style>{SHELL_SKELETON_CSS}</style>")) {
        style_hashes.push(csp_sha256_source(SHELL_SKELETON_CSS));
    }
    (script_hashes, style_hashes)
}

fn enrich_static_shell_html(
    raw: Bytes,
    base_path: &str,
    active_mf: &AssetManifest,
    ui_css_bundled: bool,
) -> (Bytes, Vec<String>, Vec<String>, bool) {
    let Ok(txt) = std::str::from_utf8(&raw) else {
        return (raw, Vec::new(), Vec::new(), false);
    };
    if !is_static_shell_html(txt) {
        return (raw, Vec::new(), Vec::new(), false);
    }
    if txt.contains("<script type=\"importmap\">") || txt.contains("<script type='importmap'>") {
        let hash = active_mf.asset_manifest_hash.as_str();
        let mut out_txt = txt.to_string();
        if out_txt.contains("data-imp-ui-bundle=\"1\"") && !ui_css_bundled {
            for pfx in [base_path, "."] {
                let bundle_tag = format!(
                    "<link rel=\"stylesheet\" href=\"{pfx}/assets/{hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">"
                );
                if out_txt.contains(&bundle_tag) {
                    let mut fallback_links = String::new();
                    let keys = ordered_ui_css_keys(active_mf, UiCssBundleKind::NonLazy);
                    if keys.is_empty() {
                        fallback_links.push_str(&format!(
                            "<link rel=\"stylesheet\" href=\"{pfx}/assets/{hash}/ui/theme.css\">\n  \
                             <link rel=\"stylesheet\" href=\"{pfx}/assets/{hash}/ui/boot.css\">"
                        ));
                    } else {
                        for (idx, key) in keys.into_iter().enumerate() {
                            if idx > 0 { fallback_links.push_str("\n  "); }
                            fallback_links.push_str(&format!(
                                "<link rel=\"stylesheet\" href=\"{pfx}/assets/{hash}/{key}\">"
                            ));
                        }
                    }
                    out_txt = out_txt.replacen(&bundle_tag, &fallback_links, 1);
                    break;
                }
            }
        }
        let (script_hashes, style_hashes) =
            canonical_shell_hashes_in_html(&out_txt, base_path, active_mf);
        return if out_txt == txt {
            (raw, script_hashes, style_hashes, false)
        } else {
            (Bytes::from(out_txt), script_hashes, style_hashes, true)
        };
    }
    let hash = active_mf.asset_manifest_hash.as_str();
    let ver = active_mf.ui_version.as_str();
    let Ok(importmap_json) = build_importmap_json(base_path, hash) else {
        return (raw, Vec::new(), Vec::new(), false);
    };
    if !(txt.contains("</head>") || txt.to_ascii_lowercase().contains("</head>")) {
        return (raw, Vec::new(), Vec::new(), false);
    }
    let has_shell_boot = txt.contains("ui/shell_boot.js") || !txt.contains("ui/boot.js");
    let esc_base = escape_html(base_path);
    let esc_hash = escape_html(hash);
    let mut css_links = String::new();
    if ui_css_bundled {
        css_links.push_str(&format!(
            "  <link rel=\"stylesheet\" href=\"{esc_base}/assets/{esc_hash}/{UI_CSS_BUNDLE_LOGICAL}\" data-imp-ui-bundle=\"1\">\n"
        ));
    } else {
        let keys = ordered_ui_css_keys(active_mf, UiCssBundleKind::NonLazy);
        if keys.is_empty() {
            css_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{esc_base}/assets/{esc_hash}/ui/theme.css\">\n\
  <link rel=\"stylesheet\" href=\"{esc_base}/assets/{esc_hash}/ui/boot.css\">\n"
            ));
        } else {
            for key in keys {
                css_links.push_str(&format!(
                    "  <link rel=\"stylesheet\" href=\"{esc_base}/assets/{esc_hash}/{key}\">\n"
                ));
            }
        }
    }
    let enriched = render_canonical_static_shell(
        base_path,
        hash,
        ver,
        has_shell_boot,
        &importmap_json,
        &css_links,
    );
    (
        Bytes::from(enriched),
        vec![csp_sha256_source(&importmap_json)],
        vec![csp_sha256_source(SHELL_SKELETON_CSS)],
        true,
    )
}

struct ParsedMetaTag {
    end: usize,
    is_csp: bool,
    content: Option<(usize, usize)>,
}

/// Scans `<meta ...>` attributes starting at `attrs_start` (just after `<meta`), returning `None`
/// if the tag is unclosed.
fn parse_meta_tag(html: &str, attrs_start: usize) -> Option<ParsedMetaTag> {
    let b = html.as_bytes();
    let mut i = attrs_start;
    let mut is_csp = false;
    let mut content_range = None;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b'>' {
            return Some(ParsedMetaTag { end: i + 1, is_csp, content: content_range });
        }
        let name_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let name = &html[name_start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let (val_start, val_end) = if matches!(b[i], b'"' | b'\'') {
            let quote = b[i];
            i += 1;
            let vs = i;
            while i < b.len() && b[i] != quote {
                i += 1;
            }
            if i >= b.len() {
                return None;
            }
            let ve = i;
            i += 1;
            (vs, ve)
        } else {
            let vs = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                i += 1;
            }
            (vs, i)
        };
        if name.eq_ignore_ascii_case("http-equiv")
            && html[val_start..val_end]
                .trim_ascii()
                .eq_ignore_ascii_case("content-security-policy")
        {
            is_csp = true;
        } else if name.eq_ignore_ascii_case("content") && content_range.is_none() {
            content_range = Some((val_start, val_end));
        }
    }
    None
}

/// Replaces `old_hash` with `new_hash` strictly inside every `<meta http-equiv="Content-Security-Policy">`
/// tag's `content` attribute (case-insensitive). Returns `None` if any such `<meta>` CSP tag is
/// malformed or omits `old_hash` so callers leave the importmap un-upgraded under conjunctive CSP.
fn rewrite_meta_csp_importmap_hash(html: &str, old_hash: &str, new_hash: &str) -> Option<String> {
    let b = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"<!--") {
            let Some(rel) = html[i + 4..].find("-->") else { break };
            i += 4 + rel + 3;
            continue;
        }
        if b.len() - i >= 6
            && b[i..i + 5].eq_ignore_ascii_case(b"<meta")
            && (b[i + 5].is_ascii_whitespace() || matches!(b[i + 5], b'/' | b'>'))
        {
            let meta = parse_meta_tag(html, i + 5)?;
            if meta.is_csp {
                let (vs, ve) = meta.content?;
                let content = &html[vs..ve];
                if !content.contains(old_hash) {
                    return None;
                }
                out.push_str(&html[copied..vs]);
                out.push_str(&content.replace(old_hash, new_hash));
                copied = ve;
            }
            i = meta.end;
            continue;
        }
        i += 1;
    }
    out.push_str(&html[copied..]);
    Some(out)
}

fn upgrade_canonical_importmap(
    raw: Bytes,
    base_path: &str,
    hash: &str,
    packed_im: &str,
    extra_hashes: &mut Vec<String>,
) -> (Bytes, bool) {
    let Ok(txt) = std::str::from_utf8(&raw) else { return (raw, false) };
    if !is_static_shell_html(txt) {
        return (raw, false);
    }
    let Some(old_im) = extract_inline_importmap_body(txt) else { return (raw, false) };
    if old_im == packed_im || !canonical_importmap_matches(old_im, base_path, hash) {
        return (raw, false);
    }
    for tag in ["<script type=\"importmap\">", "<script type='importmap'>"] {
        let needle = format!("{tag}{old_im}</script>");
        if txt.contains(&needle) {
            let old_hash = csp_sha256_source(old_im);
            let new_hash = csp_sha256_source(packed_im);
            let Some(meta_updated) = rewrite_meta_csp_importmap_hash(txt, &old_hash, &new_hash)
            else {
                return (raw, false);
            };
            let replacement = format!("<script type=\"importmap\">{packed_im}</script>");
            extra_hashes.retain(|h| h != &old_hash);
            extra_hashes.push(new_hash);
            return (Bytes::from(meta_updated.replacen(&needle, &replacement, 1)), true);
        }
    }
    (raw, false)
}

fn is_extra_ui_js_asset(rel: &str) -> bool {
    let Some(rest) = rel.strip_prefix("assets/") else {
        return false;
    };
    let logical = rest
        .split_once('/')
        .filter(|(h, _)| is_sha16(h))
        .map_or(rest, |(_, r)| r);
    // Only `ui/components/*` entries in `EXTRA_UI_JS` render `EXTRA_UI_CSS` components;
    // pure `ui/core/*` helpers stay untouched so they never pull `components-extra.css`.
    logical.starts_with("ui/components/") && EXTRA_UI_JS.contains(&logical)
}

fn prepend_extra_css_preamble(raw: Bytes) -> (Bytes, bool) {
    let Ok(txt) = std::str::from_utf8(&raw) else {
        return (raw, false);
    };
    if txt.contains("data-imp-ui-extra-bundle") || txt.contains(EXTRA_CSS_PREAMBLE) {
        return (raw, false);
    }
    let mut out = Vec::with_capacity(EXTRA_CSS_PREAMBLE.len() + 1 + raw.len());
    out.extend_from_slice(EXTRA_CSS_PREAMBLE.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&raw);
    if (out.len() as u64) > MAX_UI_ASSET_BYTES {
        return (raw, false);
    }
    (Bytes::from(out), true)
}

async fn is_ui_css_bundled(
    state: &Arc<HostState>,
    ov: Option<&plugin_assets::OverlaySnapshot>,
) -> Result<bool, StatusCode> {
    if resolve_synthesized_css_bundles(state, ov).await?.both_ready {
        return Ok(true);
    }
    let active_mf = ov.map_or(&state.manifest, |o| &o.manifest);
    let active_hash = active_mf.asset_manifest_hash.as_str();
    let has_bundle = load_raw_ui_asset_bytes(state, ov, active_hash, UI_CSS_BUNDLE_LOGICAL)
        .await?
        .is_some();
    if !has_bundle {
        return Ok(false);
    }
    Ok(load_raw_ui_asset_bytes(
        state,
        ov,
        active_hash,
        &format!("ui/{}", UiCssBundleKind::Extra.file_name()),
    )
    .await?
    .is_some())
}

fn escape_json_for_html_script(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for ch in json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}

fn inject_inline_mvp_plugins(
    state: &HostState,
    shell: Bytes,
    shell_etag: Option<&HeaderValue>,
    mvp_json: &Bytes,
    mvp_etag: &HeaderValue,
) -> (Bytes, Option<HeaderValue>) {
    let shell_etag_owned = match shell_etag {
        Some(se) => Some(se.clone()),
        None => weak_etag(&shell),
    };
    if let Some(se) = shell_etag_owned.as_ref() {
        if let Some(cached) = lock_or_recover(&state.inline_index_cache).as_ref() {
            if cached.shell_etag == *se && cached.mvp_etag == *mvp_etag {
                return (cached.body.clone(), Some(cached.etag.clone()));
            }
        }
    }
    let (Ok(html), Ok(json)) = (std::str::from_utf8(&shell), std::str::from_utf8(mvp_json)) else {
        return (shell, shell_etag.cloned());
    };
    if !is_static_shell_html(html)
        || html.contains("id=\"imp-mvp-plugins\"")
        || html.contains("id='imp-mvp-plugins'")
    {
        return (shell, shell_etag.cloned());
    }
    let Some(insert_at) = html
        .find("<script type=\"module\"")
        .or_else(|| html.find("<script type='module'"))
        .or_else(|| html.rfind("</body>"))
        .or_else(|| html.to_ascii_lowercase().rfind("</body>"))
    else {
        return (shell, shell_etag.cloned());
    };
    const OPEN: &str = "<script type=\"application/json\" id=\"imp-mvp-plugins\">";
    const CLOSE: &str = "</script>\n";
    let escaped = escape_json_for_html_script(json);
    let total = html.len() + OPEN.len() + escaped.len() + CLOSE.len();
    if (total as u64) > MAX_DOC_BYTES {
        return (shell, shell_etag.cloned());
    }
    let mut out = String::with_capacity(total);
    out.push_str(&html[..insert_at]);
    out.push_str(OPEN);
    out.push_str(&escaped);
    out.push_str(CLOSE);
    out.push_str(&html[insert_at..]);
    let body = Bytes::from(out);
    let etag = weak_etag(&body);
    if let (Some(se), Some(et)) = (shell_etag_owned, etag.as_ref()) {
        *lock_or_recover(&state.inline_index_cache) = Some(CachedInlineIndex {
            shell_etag: se,
            mvp_etag: mvp_etag.clone(),
            body: body.clone(),
            etag: et.clone(),
        });
    }
    (body, etag)
}

async fn serve_resolved_asset(state: &Arc<HostState>, method: &Method, headers: &HeaderMap, rel_path: &str, query: Option<&str>, r: AssetRoute) -> Result<Response, StatusCode> {
    let (rel, segs, mime, cc, kind) = (r.rel, r.segs, r.mime, r.cc, r.kind);
    let ov = plugin_assets::refresh_overlay(state).await;
    if segs.first().map(String::as_str) == Some("plugin-assets") {
        plugin_assets::authorize_plugin_asset_segs(state, ov.as_deref(), &segs, false).await?;
    }
    let active_mf = ov.as_deref().map_or(&state.manifest, |o| &o.manifest);
    let is_extra_js = is_extra_ui_js_asset(&rel);
    let transforms_body = matches!(kind, AssetKind::Shell)
        || rel == "sw.js"
        || rel == "manifest.webmanifest"
        || is_extra_js;
    let cond = (!transforms_body).then_some(headers);
    let mut shell_extra_script_hashes: Vec<String> = Vec::new();
    let mut shell_extra_style_hashes: Vec<String> = Vec::new();
    let mut resp = match load_asset_with_overlay(state, ov.as_deref(), &rel, segs, MAX_UI_ASSET_BYTES, cond).await? {
        Lookup::NotModified(e) => serve_bytes_cached(method, headers, Bytes::new(), mime, cc, Some(e))?,
        Lookup::Found(b, e) if matches!(kind, AssetKind::Shell) => {
            let is_static_shell = std::str::from_utf8(&b).ok().is_some_and(is_static_shell_html);
            let ui_css_bundled = if is_static_shell {
                is_ui_css_bundled(state, ov.as_deref()).await?
            } else {
                false
            };
            let (mut out_bytes, mut extra_script_hashes, extra_style_hashes, mut changed) =
                enrich_static_shell_html(b, &state.base_path, active_mf, ui_css_bundled);
            if is_static_shell {
                if let Some(pack) = resolve_synthesized_ui_esm_pack(state, ov.as_deref(), ui_css_bundled).await? {
                    if let Some(ref packed_im) = pack.importmap_json {
                        let (upgraded, im_changed) = upgrade_canonical_importmap(
                            out_bytes,
                            &state.base_path,
                            &active_mf.asset_manifest_hash,
                            packed_im,
                            &mut extra_script_hashes,
                        );
                        out_bytes = upgraded;
                        changed |= im_changed;
                    }
                }
            }
            if state.live_reload {
                if let Some(txt) = std::str::from_utf8(&out_bytes).ok().filter(|t| is_static_shell_html(t) && t.contains("</head>")) {
                    out_bytes = Bytes::from(txt.replacen("</head>", &format!("{LIVE_RELOAD_META}\n</head>"), 1));
                    changed = true;
                }
            }
            shell_extra_script_hashes = extra_script_hashes;
            shell_extra_style_hashes = extra_style_hashes;
            let mut reuse_etag = (!changed).then_some(e);
            if rel == "index.html"
                && std::str::from_utf8(&out_bytes).ok().is_some_and(is_static_shell_html)
            {
                if let Some((mvp_json, mvp_etag)) =
                    plugin_assets::resolve_inline_mvp_plugins(state, ov.as_deref()).await
                {
                    let (injected, injected_etag) = inject_inline_mvp_plugins(
                        state,
                        out_bytes,
                        reuse_etag.as_ref(),
                        &mvp_json,
                        &mvp_etag,
                    );
                    out_bytes = injected;
                    reuse_etag = injected_etag;
                }
            }
            serve_bytes_cached(method, headers, out_bytes, mime, cc, reuse_etag)?
        }
        Lookup::Found(b, e) if rel == "sw.js" => {
            if let Some(substituted) = substitute_sw_placeholders(
                &b,
                &active_mf.ui_version,
                &active_mf.asset_manifest_hash,
                "",
                &state.base_path,
                false,
            ) {
                serve_bytes_cached(method, headers, Bytes::from(substituted), mime, cc, None)?
            } else {
                serve_bytes_cached(method, headers, b, mime, cc, Some(e))?
            }
        }
        Lookup::Found(b, e) if rel == "manifest.webmanifest" => {
            let upgraded = is_legacy_manifest_stub(&b);
            let source = if upgraded { Bytes::from_static(DEFAULT_MANIFEST_BYTES) } else { b };
            let theme_hex = resolve_manifest_theme_hex(query, headers);
            if !state.base_path.is_empty() || theme_hex.is_some() {
                serve_bytes_cached(method, headers, rewrite_manifest(source, &state.base_path, theme_hex), mime, cc, None)?
            } else if upgraded {
                serve_bytes_cached(method, headers, source, mime, cc, None)?
            } else {
                serve_bytes_cached(method, headers, source, mime, cc, Some(e))?
            }
        }
        Lookup::Found(b, e) if is_extra_js => {
            if is_ui_css_bundled(state, ov.as_deref()).await? {
                let (out_bytes, changed) = prepend_extra_css_preamble(b);
                let reuse_etag = (!changed).then_some(e);
                serve_bytes_cached(method, headers, out_bytes, mime, cc, reuse_etag)?
            } else {
                serve_bytes_cached(method, headers, b, mime, cc, Some(e))?
            }
        }
        Lookup::Found(b, e) => serve_bytes_cached(method, headers, b, mime, cc, Some(e))?,
        Lookup::Absent if rel == "manifest.webmanifest" => {
            let theme_hex = resolve_manifest_theme_hex(query, headers);
            serve_bytes_cached(method, headers, rewrite_manifest(Bytes::from_static(DEFAULT_MANIFEST_BYTES), &state.base_path, theme_hex), mime, cc, None)?
        }
        Lookup::Absent => return Err(StatusCode::NOT_FOUND),
    };
    let shell_pp = if matches!(kind, AssetKind::Shell) && plugin_assets::shell_allows_microphone(state).await {
        PERMISSIONS_POLICY_MIC_SELF
    } else {
        PERMISSIONS_POLICY
    };
    let h = resp.headers_mut();
    if rel == "sw.js" { if let Ok(v) = HeaderValue::from_str(&format!("{}/", state.base_path)) { h.insert("service-worker-allowed", v); } }
    else if rel == "manifest.webmanifest" {
        h.insert(header::VARY, HeaderValue::from_static("Cookie, Sec-CH-Prefers-Color-Scheme"));
        append_vary_accept_encoding(h);
    }
    match kind {
        AssetKind::Shell => {
            let csp = build_shell_csp_with_extra_hashes(
                state,
                &shell_extra_script_hashes,
                &shell_extra_style_hashes,
            );
            h.insert(header::CONTENT_SECURITY_POLICY, csp);
            h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
            h.insert(PERM_HDR, HeaderValue::from_static(shell_pp));
            if let Ok(v) = HeaderValue::from_str(&active_mf.ui_version) {
                h.insert(UI_BUILD_ID_HDR, v);
            }
        }
        AssetKind::Sandboxed => {
            if is_host_worker_asset(&rel) {
                // SharedWorker enforces its own script response CSP (CSP3), so
                // `default-src 'none'; sandbox` blocks its same-origin fetch/SSE mux.
                let csp = HeaderValue::from_str(&format!(
                    "default-src 'none'; script-src 'self'; {}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
                    state.shell_csp_connect
                ))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                h.insert(header::CONTENT_SECURITY_POLICY, csp);
            } else {
                h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_ASSET_CSP));
            }
            if rel_path.starts_with("/assets/") && !is_frame_excluded_asset(&rel) { stamp_public_cors_headers(h); } else { h.insert(CORP_HDR, HeaderValue::from_static("same-origin")); }
        }
        AssetKind::Plain => {}
    }
    Ok(resp)
}

async fn handle_asset_options(State(state): State<Arc<HostState>>, OriginalUri(uri): OriginalUri) -> Result<Response, StatusCode> {
    let r = resolve_asset_route(rel_req_path(&state, &uri)?)?;
    let ov = plugin_assets::refresh_overlay(&state).await;
    if r.segs.first().map(String::as_str) == Some("plugin-assets") {
        plugin_assets::authorize_plugin_asset_segs(&state, ov.as_deref(), &r.segs, false).await?;
    }
    if !matches!(load_asset_with_overlay(&state, ov.as_deref(), &r.rel, r.segs, MAX_UI_ASSET_BYTES, None).await?, Lookup::Found(_, _)) { return Err(StatusCode::NOT_FOUND); }
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NO_CONTENT;
    let h = resp.headers_mut();
    if is_frame_excluded_asset(&r.rel) { h.insert(CORP_HDR, HeaderValue::from_static("same-origin")); } else {
        stamp_public_cors_headers(h);
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, HEAD, OPTIONS"));
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("If-None-Match"));
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("86400"));
    }
    Ok(resp)
}

async fn handle_frame(State(state): State<Arc<HostState>>, OriginalUri(uri): OriginalUri, headers: HeaderMap) -> Result<Response, StatusCode> {
    if headers.get_all("sec-fetch-site").iter().any(|v| v.as_bytes() != b"same-origin") { return Err(StatusCode::FORBIDDEN); }
    let rel_path = rel_req_path(&state, &uri)?;
    let (rel, segs, fallback) = if rel_path == "/imp-frame.html" {
        ("imp-frame.html".into(), vec!["imp-frame.html".into()], true)
    } else {
        let tail = parse_strict_prefixed_path(rel_path, "/frame/").ok_or(StatusCode::BAD_REQUEST)?;
        if !tail.last().is_some_and(|s| s.ends_with(".html")) { return Err(StatusCode::NOT_FOUND); }
        let segs: Vec<String> = std::iter::once("frame".to_string()).chain(tail).collect();
        (segs.join("/"), segs, false)
    };
    let raw = match load_asset(&state, &rel, segs, MAX_FRAME_HTML_BYTES, None).await? {
        Lookup::Found(b, _) => b,
        Lookup::Absent if fallback => Bytes::from_static(DEFAULT_FRAME_HTML.as_bytes()),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    render_static_frame_template(&raw)
}

async fn handle_post_frame_cap(State(state): State<Arc<HostState>>, ci: Option<Extension<ConnectInfo<SocketAddr>>>, tp: Option<Extension<TrustedProxy>>, ts: Option<Extension<VerifiedTailscaleUnixPeer>>, headers: HeaderMap, Json(req): Json<FrameMintRequest>) -> Response {
    let eff_tp = tp.map(|Extension(t)| t).or_else(|| ts.map(|_| TrustedProxy(true)));
    let trusted = match rate_limit::check_request(&state.frame_limiter, ci.map(|Extension(c)| c.0.ip()), eff_tp, &state.trusted_proxies, &headers) {
        Ok(t) => t, Err(retry) => return rate_limit::rate_limited_response(retry),
    };
    let err_json = |st, msg: String| json_resp(st, Bytes::from(serde_json::json!({ "error": msg }).to_string()));
    let (mint, raw_src) = match validate_static_frame_mint(&headers, req, trusted) { Ok(v) => v, Err((st, msg)) => return err_json(st, msg) };
    let (src_url, cap_prefix) = match raw_src.as_deref() { Some(raw) => match resolve_static_src_url(&state, raw, &mint.origin).await { Ok(v) => v, Err((st, msg)) => return err_json(st, msg) }, None => (None, None) };
    register_static_frame(&state.frames, mint, src_url, cap_prefix, &state.base_path).unwrap_or_else(|(st, msg)| err_json(st, msg))
}

async fn resolve_static_src_url(state: &Arc<HostState>, raw: &str, origin: &str) -> Result<(Option<String>, Option<String>), (StatusCode, String)> {
    let ov = plugin_assets::refresh_overlay(state).await;
    let active_mf = ov.as_ref().map_or(&state.manifest, |o| &o.manifest);
    match parse_frame_src_url(raw, origin, &state.base_path, active_mf) {
        Ok(ParsedFrameSrcUrl::Core(u)) => Ok((Some(u), None)),
        Ok(ParsedFrameSrcUrl::Scoped { scope, existing_cap, rel }) => {
            let segs = scope.asset_segs(rel.split('/').map(str::to_string));
            if let crate::frame::FrameAssetScope::Plugin { .. } = &scope {
                if let Err(st) = plugin_assets::authorize_plugin_asset_segs(state, ov.as_deref(), &segs, true).await {
                    return Err((st, "frame srcUrl plugin asset rejected".into()));
                }
            }
            match load_asset_with_overlay_mode(state, ov.as_deref(), &segs.join("/"), segs, MAX_UI_ASSET_BYTES, None, true).await {
                Ok(Lookup::Found(_, _)) => finalize_static_frame_scoped_src_url(&state.frames, &scope, existing_cap, &rel, origin, &state.base_path),
                Ok(_) => Err((StatusCode::BAD_REQUEST, "frame srcUrl asset not found".into())),
                Err(st) => Err((st, "frame srcUrl asset rejected".into())),
            }
        }
        Err(e) => {
            if let Some((logical, segs)) = is_static_frame_core_asset_path(raw, &state.base_path, &active_mf.asset_manifest_hash) {
                match load_asset(state, &segs.join("/"), segs, MAX_UI_ASSET_BYTES, None).await {
                    Ok(Lookup::Found(_, _)) => return Ok((Some(format!("{origin}{}/assets/{}/{logical}", state.base_path, active_mf.asset_manifest_hash)), None)),
                    Ok(_) => {}
                    Err(st) => return Err((st, "frame srcUrl asset rejected".into())),
                }
            }
            Err((StatusCode::BAD_REQUEST, e))
        }
    }
}

async fn handle_get_frame_cap(State(state): State<Arc<HostState>>, tp: Option<Extension<TrustedProxy>>, method: Method, headers: HeaderMap, AxumPath(cap): AxumPath<String>) -> Response {
    let ov = plugin_assets::refresh_overlay(&state).await;
    let active_mf = ov.as_ref().map_or(&state.manifest, |o| &o.manifest);
    serve_static_frame_cap(&state.frames, &method, &headers, &cap, &state.base_path, active_mf, tp.is_some_and(|Extension(t)| t.0))
}

async fn cap_asset_mw(State(state): State<Arc<HostState>>, req: Request, next: Next) -> Response {
    let rel_path = match req.extensions().get::<OriginalUri>() {
        Some(OriginalUri(u)) => match strip_base_path(u.path(), &state.base_path) { Some(p) => p.to_string(), None => return next.run(req).await },
        None => req.uri().path().to_string(),
    };
    if !is_cap_scoped_asset_path(&rel_path) { return next.run(req).await; }
    let trust_fwd = req.extensions().get::<TrustedProxy>().is_some_and(|tp| tp.0);
    let c = match verify_static_cap_asset(&state.frames, req.method(), req.headers(), &rel_path, trust_fwd) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let segs = c.scope.asset_segs(c.rel_segs);
    let ov = plugin_assets::refresh_overlay(&state).await;
    if matches!(&c.scope, crate::frame::FrameAssetScope::Plugin { .. })
        && plugin_assets::authorize_plugin_asset_segs(&state, ov.as_deref(), &segs, true).await.is_err()
    {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    }
    let lookup = match load_asset_with_overlay_mode(&state, ov.as_deref(), &segs.join("/"), segs, MAX_UI_ASSET_BYTES, Some(req.headers()), true).await {
        Ok(v) if !matches!(v, Lookup::Absent) => v,
        _ => return frame_err(StatusCode::NOT_FOUND, "not found"),
    };
    if !state.frames.verify_asset_cap(&c.cap, &c.req_origin, &c.scope) { return frame_err(StatusCode::NOT_FOUND, "not found"); }
    if *req.method() == Method::OPTIONS { return cap_asset_options_response(); }
    let res = match lookup {
        Lookup::NotModified(e) => serve_bytes_cached(req.method(), req.headers(), Bytes::new(), c.mime, "private, max-age=31536000, immutable", Some(e)),
        Lookup::Found(b, e) => serve_bytes_cached(req.method(), req.headers(), b, c.mime, "private, max-age=31536000, immutable", Some(e)),
        Lookup::Absent => return frame_err(StatusCode::NOT_FOUND, "not found"),
    };
    let Ok(mut resp) = res else { return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "error"); };
    stamp_cap_asset_headers(resp.headers_mut()); resp
}

async fn handle_pair(State(state): State<Arc<HostState>>, OriginalUri(uri): OriginalUri) -> Result<Response, StatusCode> {
    let qrej = has_forbidden_pair_query_param(uri.query());
    let nonce = CspNonce::generate().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?.to_string();
    let csp = HeaderValue::from_str(&format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; img-src 'self'; manifest-src 'self'; connect-src 'self'{}; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; object-src 'none'", state.pair_csp_connect)).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let stores_json = serde_json::to_string(&state.stores).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let html = STATIC_PAIR_HTML.replace("__NONCE__", &nonce).replace("__QREJ__", if qrej { "1" } else { "0" }).replace("__ERR__", if qrej { "Pairing codes in the URL query string are rejected." } else { "" }).replace("__BASE__", &escape_html(&state.base_path)).replace("__DEFSTORE__", &escape_html(state.default_store.as_deref().unwrap_or(""))).replace("__STORES__", &escape_html(&stores_json));
    let mut resp = (if qrej { StatusCode::BAD_REQUEST } else { StatusCode::OK }, html).into_response();
    let h = resp.headers_mut();
    for (k, v) in [(header::CONTENT_TYPE, HTML_MIME), (header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"), (header::X_FRAME_OPTIONS, "DENY")] { h.insert(k, HeaderValue::from_static(v)); }
    h.insert(header::CONTENT_SECURITY_POLICY, csp); Ok(resp)
}

async fn handle_guardrails(State(state): State<Arc<HostState>>, OriginalUri(uri): OriginalUri) -> Result<Response, StatusCode> {
    let mut loc = format!("{}/?view=guardrails", state.base_path);
    let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-'|b'.'|b'_'|b'~'|b'%'|b'!'|b'$'|b'\''|b'('|b')'|b'*'|b'+'|b','|b';'|b'='|b':'|b'@'|b'/'|b'?');
    for pair in uri.query().into_iter().flat_map(|q| q.split('&')).filter(|p| !p.is_empty() && p.bytes().all(safe)) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k != "view" && k != "token" && !(k == "layout" && v == "mvp") { loc.push('&'); loc.push_str(pair); }
    }
    let hv = HeaderValue::from_str(&loc).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((StatusCode::SEE_OTHER, [(header::LOCATION, hv), (header::CACHE_CONTROL, HeaderValue::from_static("no-store")), (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"))]).into_response())
}

async fn serve_dist_doc(state: &Arc<HostState>, method: &Method, headers: &HeaderMap, name: &str, mime: &'static str, bundled: Option<&'static str>) -> Result<Response, StatusCode> {
    for (rel, segs) in [(format!("dist/{name}"), vec!["dist".into(), name.into()]), (name.into(), vec![name.into()])] {
        match load_asset(state, &rel, segs, MAX_DOC_BYTES, Some(headers)).await? {
            Lookup::NotModified(e) => return serve_bytes_cached(method, headers, Bytes::new(), mime, "no-cache", Some(e)),
            Lookup::Found(b, e) => { std::str::from_utf8(&b).map_err(|_| StatusCode::FORBIDDEN)?; return serve_bytes_cached(method, headers, b, mime, "no-cache", Some(e)); }
            Lookup::Absent => {}
        }
    }
    serve_bytes_cached(method, headers, Bytes::from_static(bundled.ok_or(StatusCode::NOT_FOUND)?.as_bytes()), mime, "no-cache", None)
}

fn resolve_logo_bytes(asset: LogoAsset, rel_path: &str, query: Option<&str>) -> (Bytes, bool) {
    if rel_path == "/favicon.svg" {
        if let Some(live) = LogoColors::from_favicon_query(query) {
            return (Bytes::from(render_logo_svg(live).into_bytes()), true);
        }
    }
    (Bytes::copy_from_slice(&render_logo_asset(asset, LogoColors::default())), false)
}

pub(super) fn has_bad_percent_escape(p: &str) -> bool {
    let b = p.as_bytes();
    b.windows(3).any(|w| w[0] == b'%' && matches!(w[1..], [b'0', b'0'] | [b'2', b'e' | b'E' | b'f' | b'F'] | [b'5', b'c' | b'C']))
}

async fn handle_fallback(State(state): State<Arc<HostState>>, method: Method, OriginalUri(uri): OriginalUri, headers: HeaderMap) -> Result<Response, StatusCode> {
    let rel_path = rel_req_path(&state, &uri)?;
    if rel_path.contains("..") || rel_path.contains('\\') || rel_path.contains("//") || has_bad_percent_escape(rel_path) || rel_path.bytes().any(|b| b <= 0x20 || b >= 0x7f) { return Err(StatusCode::BAD_REQUEST); }
    if rel_path == "/manifest.json" {
        if !matches!(method, Method::GET | Method::HEAD) { return Err(StatusCode::METHOD_NOT_ALLOWED); }
        return serve_resolved_asset(&state, &method, &headers, rel_path, uri.query(), resolve_asset_route("/manifest.webmanifest")?).await;
    }
    if let Some(asset) = LogoAsset::from_path(rel_path) {
        if !matches!(method, Method::GET | Method::HEAD) { return Err(StatusCode::METHOD_NOT_ALLOWED); }
        let file = rel_path.trim_start_matches('/');
        let mut resp = match load_asset(&state, file, vec![file.into()], MAX_UI_ASSET_BYTES, Some(&headers)).await? {
            Lookup::NotModified(e) => serve_bytes_cached(&method, &headers, Bytes::new(), asset.content_type(), "no-cache", Some(e))?,
            Lookup::Found(b, e) => serve_bytes_cached(&method, &headers, b, asset.content_type(), "no-cache", Some(e))?,
            Lookup::Absent => {
                let (bytes, dynamic) = resolve_logo_bytes(asset, rel_path, uri.query());
                serve_bytes_with_gzip_policy(&method, &headers, bytes, asset.content_type(), "no-cache", None, !dynamic)?
            }
        };
        if asset.is_svg() { resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_ASSET_CSP)); }
        return Ok(resp);
    }
    let masked = ["/api", "/stores", "/assets", "/plugin-assets", "/user-assets", "/frame", "/widget_frame", "/__gallery", "/.well-known"].iter().any(|p| rel_path == *p || rel_path.starts_with(&format!("{p}/")));
    if masked || !matches!(method, Method::GET | Method::HEAD) || rel_path.rsplit('/').next().is_some_and(|s| s.contains('.')) {
        return Ok(json_resp(StatusCode::NOT_FOUND, Bytes::from_static(br#"{"error":"not found"}"#)));
    }
    match serve_resolved_asset(&state, &method, &headers, "/", uri.query(), resolve_asset_route("/")?).await {
        Ok(r) => Ok(r), Err(StatusCode::NOT_FOUND) => Ok(json_resp(StatusCode::NOT_FOUND, Bytes::from_static(br#"{"error":"not found"}"#))), Err(st) => Err(st),
    }
}

fn normalize_static_base_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) { return Err("base_path must not contain control characters".into()); }
    let t = raw.trim();
    if t.is_empty() || t == "/" { Ok(String::new()) } else { normalize_base_path(&if t.starts_with('/') { t.to_string() } else { format!("/{t}") }) }
}

fn build_csp_policies(hashes: &[String], raw_origins: &[String], stores: &[StoreEndpoint], any_https: bool) -> Result<(HeaderValue, String, String), StaticUiHostError> {
    for h in hashes {
        if h.strip_prefix("'sha256-").and_then(|s| s.strip_suffix('\'')).and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok()).is_none_or(|d| d.len() != 32) {
            return Err(StaticUiHostError::InvalidConfig(format!("bad CSP sha256 hash '{h}'")));
        }
    }
    let mut origins = BTreeSet::new();
    for raw in raw_origins {
        let n = validate_cors_origin(raw).map_err(StaticUiHostError::InvalidConfig)?;
        if !n.starts_with("http://") && !n.starts_with("https://") { return Err(StaticUiHostError::InvalidConfig(format!("expected http(s) origin: {n}"))); }
        origins.insert(n);
    }
    let (mut connect, mut pair_extra) = (String::from("connect-src 'self'"), String::new());
    for o in &origins { connect.push(' '); connect.push_str(o); pair_extra.push(' '); pair_extra.push_str(o); }
    for o in stores.iter().filter(|s| !s.proxied).filter_map(|s| Url::parse(&s.url).ok()).filter_map(|u| validate_cors_origin(&u.origin().ascii_serialization()).ok()) {
        if origins.insert(o.clone()) { pair_extra.push(' '); pair_extra.push_str(&o); }
    }
    if any_https { connect.push_str(" https:"); pair_extra.push_str(" https:"); }
    let csp = build_v2_static_shell_csp(hashes, &[]).replacen("connect-src 'self'", &connect, 1);
    Ok((HeaderValue::from_str(&csp).map_err(|e| StaticUiHostError::InvalidConfig(e.to_string()))?, pair_extra, connect))
}

fn rewrite_manifest_icons(icons: Option<&mut serde_json::Value>, base_path: &str) {
    for icon in icons.and_then(|v| v.as_array_mut()).into_iter().flatten() {
        if let Some(src) = icon.get("src").and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) {
            if let Some(m) = icon.as_object_mut() { m.insert("src".into(), serde_json::Value::String(prefix_base_path(base_path, &src))); }
        }
    }
}

/// Resolves the canonical PWA surface hex matching `clients/web/theme/theme.ts` when an explicit
/// `theme`/`scheme`/`contrast` query parameter or `imp_theme` cookie is supplied. Returns `None`
/// otherwise so default and custom manifests remain byte-identical.
fn resolve_manifest_theme_hex(query: Option<&str>, headers: &HeaderMap) -> Option<&'static str> {
    let (mut theme, mut scheme, mut contrast, mut cookie_dark) = (None, None, None, None);
    let mut explicit = false;
    for raw in headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()) {
        for part in raw.split(';') {
            if let Some(("imp_theme", val)) = part.trim().split_once('=') {
                let mut segs = val.trim().split('.');
                if let Some(t) = segs.next().filter(|s| !s.is_empty()) { theme = Some(t); explicit = true; }
                if let Some(s) = segs.next().filter(|s| !s.is_empty()) { scheme = Some(s); }
                if let Some(c) = segs.next().filter(|s| !s.is_empty()) { contrast = Some(c); }
                if let Some(d) = segs.next() {
                    cookie_dark = match d { "d" => Some(true), "l" => Some(false), _ => None };
                }
            }
        }
    }
    for pair in query.into_iter().flat_map(|q| q.split('&')) {
        let Some((k, v)) = pair.split_once('=') else { continue };
        match k {
            "theme" if !v.is_empty() => { theme = Some(v); explicit = true; }
            "scheme" if !v.is_empty() => { scheme = Some(v); explicit = true; }
            "contrast" if !v.is_empty() => { contrast = Some(v); explicit = true; }
            _ => {}
        }
    }
    if !explicit { return None; }
    let ch_dark = headers
        .get("sec-ch-prefers-color-scheme")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| match v.trim().trim_matches('"') { "dark" => Some(true), "light" => Some(false), _ => None });
    let dark = match scheme {
        Some("dark") => true,
        Some("light") => false,
        _ => cookie_dark.or(ch_dark).unwrap_or(true),
    };
    let (light_hex, dark_hex) = if contrast == Some("more") {
        ("#ffffff", "#050607")
    } else {
        match theme.unwrap_or("terminal-one-dark") {
            "warm-paper" => ("#f7f3ed", "#17130f"),
            "terminal" => ("#f2f5f4", "#0c1110"),
            "terminal-one-dark" => ("#f3f4f6", "#282c34"),
            // "default" and unknown themes fall back to the default palette, matching theme.ts.
            _ => ("#fbfbfa", "#101012"),
        }
    };
    Some(if dark { dark_hex } else { light_hex })
}

fn rewrite_manifest(raw: Bytes, base_path: &str, theme_hex: Option<&str>) -> Bytes {
    if base_path.is_empty() && theme_hex.is_none() { return raw; }
    let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&raw) else { return raw };
    if let Some(obj) = val.as_object_mut() {
        if !base_path.is_empty() {
            for key in ["id", "start_url", "scope"] {
                if let Some(s) = obj.get(key).and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) { obj.insert(key.into(), serde_json::Value::String(prefix_base_path(base_path, &s))); }
            }
            rewrite_manifest_icons(obj.get_mut("icons"), base_path);
            for sc in obj.get_mut("shortcuts").and_then(|v| v.as_array_mut()).into_iter().flatten() {
                if let Some(m) = sc.as_object_mut() {
                    if let Some(url) = m.get("url").and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) {
                        m.insert("url".into(), serde_json::Value::String(prefix_base_path(base_path, &url)));
                    }
                    rewrite_manifest_icons(m.get_mut("icons"), base_path);
                }
            }
            if let Some(st) = obj.get_mut("share_target").and_then(|v| v.as_object_mut()) {
                if let Some(action) = st.get("action").and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) {
                    st.insert("action".into(), serde_json::Value::String(prefix_base_path(base_path, &action)));
                }
            }
        }
        if let Some(hex) = theme_hex {
            obj.insert("background_color".into(), serde_json::Value::String(hex.into()));
            obj.insert("theme_color".into(), serde_json::Value::String(hex.into()));
        }
        if let Ok(out) = serde_json::to_vec(&val) { return Bytes::from(out); }
    }
    raw
}

fn weak_etag(bytes: &[u8]) -> Option<HeaderValue> { HeaderValue::from_str(&format!("W/\"{}\"", hex::encode(Sha256::digest(bytes)))).ok() }

fn next_static_boot_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{}-{ms}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))
}

pub(super) fn build_probe_json(boot_id: &str, ui_version: &str) -> Bytes {
    Bytes::from(serde_json::json!({ "ok": true, "role": "ui", "boot_id": boot_id, "ui_version": ui_version }).to_string())
}

pub(super) fn build_version_json(ui_version: &str, asset_manifest_hash: &str) -> Bytes {
    Bytes::from(serde_json::json!({
        "build_id": format!("{}-{asset_manifest_hash}", env!("CARGO_PKG_VERSION")),
        "server_version": env!("CARGO_PKG_VERSION"), "server_update": serde_json::Value::Null,
        "ui_version": ui_version, "ui_build_id": ui_version, "css_build_id": ui_version,
        "hot_reload_watching": false, "asset_manifest_hash": asset_manifest_hash,
        "schema_version": 0, "min_client_schema": MIN_CLIENT_SCHEMA_VERSION, "read_only": false, "plugins": [],
    }).to_string())
}

fn strip_weak_etag(tag: &str) -> Option<&str> {
    let t = tag.trim();
    let core = t.strip_prefix("W/").unwrap_or(t);
    (core.len() >= 2 && core.starts_with('"') && core.ends_with('"')).then_some(core)
}

/// RFC 9110 §8.8.3.2 weak entity-tag comparison for `If-None-Match` (zero dep on legacy `server`).
pub(super) fn if_none_match_weak(headers: &HeaderMap, etag: &str) -> bool {
    let Some(want) = strip_weak_etag(etag) else { return false };
    for val in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(raw) = val.to_str() else { continue };
        let (mut in_quotes, mut escaped, mut start, bytes) = (false, false, 0usize, raw.as_bytes());
        for i in 0..=bytes.len() {
            let at_end = i == bytes.len();
            let b = if at_end { b',' } else { bytes[i] };
            if !at_end && in_quotes {
                if escaped { escaped = false; } else if b == b'\\' { escaped = true; } else if b == b'"' { in_quotes = false; }
                continue;
            }
            if !at_end && b == b'"' { in_quotes = true; continue; }
            if b == b',' {
                let part = raw[start..i].trim();
                if part == "*" || strip_weak_etag(part) == Some(want) { return true; }
                start = i + 1;
            }
        }
    }
    false
}
