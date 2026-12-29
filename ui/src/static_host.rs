//! Stateless, zero-authority static PWA host for `imp ui` (`specs/service-topology.md` §1.3, §3).
//! Serves embedded or directory-backed assets with weak SHA-256 `ETag` / pre-body `304`, strict-CSP
//! nonced `<imp-frame>` sandbox documents, declarative discovery, and an optional (off-by-default)
//! allowlisted `/stores/{store_id}/*` HTTP/SSE pass-through proxy.

use crate::asset_pack::{
    build_v2_static_shell_csp, is_racy_mtime, is_sha16, parse_strict_prefixed_path,
    read_confined_file_checked, stamp_public_cors_headers, stat_confined_file, strict_asset_mime,
    try_embedded_ui_assets_bundle, AssetManifest, CspNonce, EmbeddedPluginAssetPack, FileMetaStamp,
    MAX_UI_ASSET_BYTES, MIN_CLIENT_SCHEMA_VERSION, SANDBOX_ASSET_CSP, UI_ASSETS_ROOT_ENV,
};
use crate::auth::TrustedProxy;
use crate::frame::{
    build_static_asset_manifest, cap_asset_options_response, escape_html,
    finalize_static_frame_scoped_src_url, frame_err, is_cap_scoped_asset_path,
    is_frame_excluded_ui_asset, is_static_frame_core_asset_path, parse_frame_src_url,
    register_static_frame, render_static_frame_template, serve_static_frame_cap,
    stamp_cap_asset_headers, validate_static_frame_mint, verify_static_cap_asset,
    FrameMintRequest, FrameRegistry, ParsedFrameSrcUrl, MAX_FRAME_MINT_BODY_BYTES,
};
use crate::logo::{render_logo_asset, render_logo_svg, LogoAsset, LogoColors};
use crate::settings::{normalize_base_path, prefix_base_path, strip_base_path, validate_cors_origin, IpCidr};
use crate::tailscale::has_forbidden_pair_query_param;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, OriginalUri, Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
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
const DEFAULT_MANIFEST_BYTES: &[u8] = include_bytes!("../static/manifest.webmanifest");
const DEFAULT_FRAME_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Impromptu Frame\
</title></head><body><div id=\"imp-frame-root\" data-imp-frame=\"1\"></div>\
<script nonce=\"__IMP_CSP_NONCE__\">/* imp-frame sandbox host */</script></body></html>\n";
const STATIC_PAIR_HTML: &str = r#"<!doctype html><html lang="en" data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>Pair Device — Impromptu</title><link rel="manifest" href="__BASE__/manifest.webmanifest"><link rel="icon" href="__BASE__/favicon.svg" type="image/svg+xml" sizes="any"><style nonce="__NONCE__">:root{color-scheme:light dark}body{margin:0;min-block-size:100vh;display:grid;place-items:center;font:14px/1.45 ui-monospace,monospace;background:#21252b;color:#f1f3f8;padding:16px;box-sizing:border-box}.card{inline-size:min(400px,100%);padding:20px;border-radius:6px;background:#282c34;border:1px solid #424854;box-sizing:border-box}h1{margin:0 0 8px;font-size:17px}label{display:block;margin:8px 0 4px;font-size:12px}input,select,button,.btn{inline-size:100%;box-sizing:border-box;min-block-size:44px;padding:8px 10px;border-radius:6px;font:inherit;margin-block-end:10px}input,select{border:1px solid #424854;background:#21252b;color:#f1f3f8}button[type=submit]{border:0;background:#1e62d0;color:#fff;font-weight:600;cursor:pointer}.btn{display:inline-flex;align-items:center;justify-content:center;border:1px solid #424854;color:#f1f3f8;text-decoration:none}[hidden]{display:none}#code-ready{margin:0 0 10px;font-size:12px;color:#98c379}#err{color:#ef5350;font-size:12px;min-block-size:16px}</style></head><body data-base-path="__BASE__" data-default-store="__DEFSTORE__" data-stores="__STORES__" data-query-rejected="__QREJ__"><form class="card" id="pair-form" novalidate><h1>Connect to Impromptu</h1><p id="code-ready" role="status" hidden>Pairing code loaded from link. Tap Open in Impromptu App or Connect This Browser.</p><select id="store-sel" aria-label="Store"></select><div id="code-wrap"><label for="pair-code">Pairing code</label><input id="pair-code" type="text" placeholder="K7M4-P9Q2" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" maxlength="64"></div><label for="device-label">Device label</label><input id="device-label" type="text" maxlength="128" value="Web Browser"><button type="submit" id="connect-btn">Connect This Browser</button><a class="btn" id="open-app" rel="noreferrer" hidden>Open in Impromptu App</a><div id="err" role="alert" aria-live="polite">__ERR__</div></form><script nonce="__NONCE__">(function(){var b=document.body,base=b.getAttribute('data-base-path')||'',defStore=b.getAttribute('data-default-store')||'',stores=[],rawHash=location.hash||'';try{stores=JSON.parse(b.getAttribute('data-stores')||'[]');}catch(e){}try{history.replaceState(null,'',base+'/pair');}catch(e){}var sel=document.getElementById('store-sel'),ce=document.getElementById('pair-code'),cr=document.getElementById('code-ready'),err=document.getElementById('err'),al=document.getElementById('open-app');if(!stores.length){sel.hidden=true;}else{stores.forEach(function(s,i){var o=document.createElement('option');o.value=String(i);o.textContent=(s.label||s.id)+' ('+s.url+')';sel.appendChild(o);if(defStore&&s.id===defStore){sel.value=String(i);}});}var pc='';if(b.getAttribute('data-query-rejected')==='1'){err.textContent='Pairing codes in the URL query string are rejected. Run imp pair for a fresh code.';}else if(rawHash.length>1){var hp=new URLSearchParams(rawHash.slice(1));pc=(hp.get('code')||'').trim();var hs=(hp.get('store')||'').replace(/\/+$/,'');if(hs){for(var i=0;i<stores.length;i++){if(String(stores[i].url||'').replace(/\/+$/,'')===hs){sel.value=String(i);break;}}}}rawHash='';function target(){var s=stores[Number(sel.value)||0];if(!s)return{webUrl:base+'/api/auth/pair/web',originUrl:location.origin+base,sameOrigin:true};var u=String(s.url||'').replace(/\/+$/,''),same=!!s.proxied||u.indexOf('/')===0||u===location.origin||u.indexOf(location.origin+'/')===0,useRoot=!!s.proxied&&(stores.length===1||(!!defStore&&s.id===defStore));return{webUrl:u+'/api/auth/pair/web',originUrl:useRoot?(location.origin+base):(u.indexOf('/')===0?(location.origin+u):u),sameOrigin:same};}function sync(){var c=pc||ce.value.trim(),t=target();cr.hidden=!pc;ce.placeholder=pc?'Loaded from link (optional override)':'K7M4-P9Q2';if(c){al.href='impromptu://pair#code='+encodeURIComponent(c)+'&store='+encodeURIComponent(t.originUrl);al.hidden=false;}else{al.removeAttribute('href');al.hidden=true;}}ce.addEventListener('input',function(){pc='';sync();});sel.addEventListener('change',sync);sync();document.getElementById('pair-form').addEventListener('submit',async function(e){e.preventDefault();err.textContent='';var c=pc||ce.value.trim(),t=target();if(!c){err.textContent='Enter the pairing code.';return;}if(!t.sameOrigin){err.textContent='Cross-origin direct store pairing in browser is unsupported; use Open in Impromptu App or a proxied store.';return;}try{var r=await fetch(t.webUrl,{method:'POST',credentials:'same-origin',cache:'no-store',headers:{'Content-Type':'application/json'},body:JSON.stringify({code:c,device_label:document.getElementById('device-label').value.trim()||'Web Browser',platform:'web'})});if(r.ok){location.replace(base+'/');return;}err.textContent=r.status===401?'Pairing code is invalid, expired, or already used. Run imp pair for a fresh code.':(r.status===429?'Too many attempts. Wait a moment and try again.':'Pairing failed.');}catch(ex){err.textContent='Network error during pairing.';}});})();</script></body></html>"#;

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
        }
    }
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

/// Builder for [`StaticUiHost`].
pub struct StaticUiHostBuilder {
    config: StaticUiConfig, embedded: Vec<(String, Bytes)>,
    plugin_packs: Vec<EmbeddedPluginAssetPack>, disabled_plugins: Vec<String>,
}
impl StaticUiHostBuilder {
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
    /// Disables the named plugins on this host (omitted from `enabled[]` and capability gates).
    pub fn disabled_plugins<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.disabled_plugins.extend(names.into_iter().map(Into::into)); self
    }
    /// Validates all configuration at the boundary and constructs a [`StaticUiHost`].
    pub fn build(self) -> Result<StaticUiHost, StaticUiHostError> {
        let cfg = self.config;
        let base_path = normalize_static_base_path(&cfg.base_path).map_err(StaticUiHostError::InvalidConfig)?;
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
        let overlay_cfg = cfg.ui_assets_root.map(|root| plugin_assets::validate_overlay_config(root, cfg.ui_assets_plugin_subdirs)).transpose()?;
        let stores = proxy::validate_stores(cfg.default_stores, &cfg.proxy_stores, &base_path)?;
        proxy::validate_default_store(cfg.default_store.as_deref(), &stores)?;
        let (shell_csp, pair_csp_connect) = build_csp_policies(&cfg.shell_script_hashes, &cfg.allowed_store_origins, &stores, cfg.allow_any_https_store)?;
        let mut embedded = HashMap::with_capacity(self.embedded.len());
        for (raw, bytes) in self.embedded {
            let s = raw.strip_prefix('/').unwrap_or(&raw);
            let rel = parse_strict_prefixed_path(&format!("/{s}"), "/").map(|v| v.join("/")).filter(|j| j == s).ok_or_else(|| StaticUiHostError::InvalidAsset(raw.clone()))?;
            let cap = if rel == "imp-frame.html" || rel.starts_with("frame/") { MAX_FRAME_HTML_BYTES } else { MAX_UI_ASSET_BYTES };
            if (bytes.len() as u64) > cap { return Err(StaticUiHostError::InvalidAsset(format!("{rel} exceeds {cap}B"))); }
            let etag = weak_etag(&bytes).ok_or_else(|| StaticUiHostError::InvalidAsset(format!("{rel}: bad etag")))?;
            embedded.insert(rel, (bytes, etag));
        }
        let pack_state = plugin_assets::ingest_embedded_plugin_packs(&mut embedded, &self.plugin_packs, &self.disabled_plugins)?;
        let disk_mf = ui_dir.as_deref().and_then(|d| read_confined_file_checked(d, &["dist", "asset_manifest.json"], MAX_DOC_BYTES).ok().flatten().or_else(|| read_confined_file_checked(d, &["asset_manifest.json"], MAX_DOC_BYTES).ok().flatten()));
        let emb_mf = embedded.get("dist/asset_manifest.json").or_else(|| embedded.get("asset_manifest.json")).map(|(b, _)| b.to_vec());
        let manifest = build_static_asset_manifest(&cfg.ui_version, &cfg.asset_manifest_hash, [&disk_mf, &emb_mf], embedded.iter().map(|(k, (b, _))| (k.as_str(), b.as_ref())));
        let boot_id = next_static_boot_id();
        let probe_json = build_probe_json(&boot_id, &cfg.ui_version);
        let (hello_json, config_json) = proxy::build_discovery_json(&cfg.ui_version, &cfg.asset_manifest_hash, &base_path, &stores, cfg.default_store.as_deref());
        let version_json = build_version_json(&cfg.ui_version, &cfg.asset_manifest_hash);
        let mvp_raw = embedded.get("mvp_plugins.json").map(|(b, _)| b.clone()).unwrap_or_else(|| plugin_assets::build_mvp_plugins_json(&cfg.ui_version, &cfg.asset_manifest_hash, &base_path, &embedded, &pack_state));
        let embedded_plugins = plugin_assets::collect_embedded_plugins(&embedded, &base_path, &pack_state).map_err(StaticUiHostError::InvalidAsset)?;
        let overlay = overlay_cfg.map(|oc| plugin_assets::OverlayState::new(oc, &cfg.ui_version, &cfg.asset_manifest_hash, cfg.default_store.clone(), &pack_state, &manifest.assets, &embedded));
        let mvp_etag = weak_etag(&mvp_raw).ok_or_else(|| StaticUiHostError::InvalidConfig("bad mvp etag".into()))?;
        let proxy_client = (!cfg.proxy_stores.is_empty()).then(|| Client::builder().redirect(Policy::none()).no_proxy().connect_timeout(cfg.proxy_connect_timeout).build().map_err(|e| StaticUiHostError::HttpClient(e.to_string()))).transpose()?;
        Ok(StaticUiHost { state: Arc::new(HostState {
            base_path, ui_dir, overlay, boot_id, probe_json, embedded, embedded_plugins, shell_csp, pair_csp_connect, stores, default_store: cfg.default_store, hello_json, config_json, version_json,
            mvp_plugins_json: (mvp_raw, mvp_etag), manifest, frames: FrameRegistry::default(),
            proxy_stores: cfg.proxy_stores, proxy_client, max_proxy_body_bytes: cfg.max_proxy_body_bytes,
            trusted_proxies: cfg.trusted_proxies, frame_limiter: Mutex::new(rate_limit::FrameRateLimiter::new(cfg.frame_rate_limit)),
            disk_etags: Mutex::new(DiskEtagCache::default()),
        }) })
    }
}

/// Stateless, cloneable static UI host ready to mount via [`Self::router`].
#[derive(Clone)]
pub struct StaticUiHost { state: Arc<HostState> }
impl StaticUiHost {
    /// Starts building a [`StaticUiHost`] from `config`.
    pub fn builder(config: StaticUiConfig) -> StaticUiHostBuilder {
        StaticUiHostBuilder { config, embedded: Vec::new(), plugin_packs: Vec::new(), disabled_plugins: Vec::new() }
    }
    /// Returns the declarative store descriptors advertised in `GET /api/hello`.
    pub fn stores(&self) -> &[StoreEndpoint] { &self.state.stores }
    /// Returns `true` when at least one `/stores/{store_id}/*` proxy upstream is configured.
    pub fn proxy_enabled(&self) -> bool { self.state.proxy_client.is_some() }

    /// Builds an [`axum::Router`] serving static assets, `<imp-frame>`, and optional proxy routes.
    pub fn router(&self) -> Router {
        let mut r = Router::new()
            .route("/", get(handle_asset)).route("/index.html", get(handle_asset)).route("/shell.html", get(handle_asset))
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
            .route("/healthz", get(handle_probe)).route("/readyz", get(handle_probe))
            .route("/config.json", get(handle_config)).route("/api/hello", get(handle_hello))
            .route("/.well-known/impromptu", get(handle_hello))
            .merge(Router::new().route("/api/frame", post(handle_post_frame_cap)).layer(DefaultBodyLimit::max(MAX_FRAME_MINT_BODY_BYTES)));
        if self.proxy_enabled() {
            r = r.route("/stores/{store_id}", any(proxy::handle_proxy)).route("/stores/{store_id}/", any(proxy::handle_proxy)).route("/stores/{store_id}/{*rest}", any(proxy::handle_proxy));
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

pub(super) struct HostState {
    base_path: String, ui_dir: Option<PathBuf>, overlay: Option<plugin_assets::OverlayState>,
    boot_id: String, probe_json: Bytes, embedded: HashMap<String, (Bytes, HeaderValue)>,
    embedded_plugins: plugin_assets::EmbeddedPlugins,
    shell_csp: HeaderValue, pair_csp_connect: String, stores: Vec<StoreEndpoint>, default_store: Option<String>,
    hello_json: Bytes, config_json: Bytes, version_json: Bytes, mvp_plugins_json: (Bytes, HeaderValue),
    manifest: AssetManifest, frames: FrameRegistry,
    proxy_stores: BTreeMap<String, Url>, proxy_client: Option<Client>,
    max_proxy_body_bytes: usize, trusted_proxies: Vec<IpCidr>,
    frame_limiter: Mutex<rate_limit::FrameRateLimiter>, disk_etags: Mutex<DiskEtagCache>,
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
fn json_resp(status: StatusCode, body: Bytes) -> Response {
    (status, [(header::CONTENT_TYPE, JSON_MIME), (header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body).into_response()
}
fn rel_req_path<'a>(state: &HostState, uri: &'a axum::http::Uri) -> Result<&'a str, StatusCode> {
    strip_base_path(uri.path(), &state.base_path).ok_or(StatusCode::NOT_FOUND)
}
fn is_frame_excluded_asset(rel: &str) -> bool {
    let logical = rel.strip_prefix("assets/").and_then(|s| s.split_once('/').filter(|(h, _)| is_sha16(h)).map(|(_, r)| r).or(Some(s))).unwrap_or(rel);
    is_frame_excluded_ui_asset(logical)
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
    if let Some(ov) = ov {
        return plugin_assets::load_overlay_asset(state, ov, rel, &segs, cap, cond).await;
    }
    let embedded_plugin_asset = segs.len() >= 4 && segs[0] == "plugin-assets" && {
        let key = (segs[1].clone(), segs[2].clone());
        state.embedded_plugins.ring1.contains(&key)
            || state.embedded_plugins.sandboxed.contains_key(&key)
            || state.embedded.contains_key(rel)
    };
    if !embedded_plugin_asset {
        if let Some(root) = state.ui_dir.clone() {
            let (st, rc, hdrs) = (Arc::clone(state), rel.to_string(), cond.cloned());
            let res = tokio::task::spawn_blocking(move || load_disk(&st, &root, &rc, &segs, cap, hdrs.as_ref())).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            if !matches!(res, Lookup::Absent) { return Ok(res); }
        }
    }
    Ok(lookup_embedded(state, rel, cond))
}

pub(super) fn lookup_embedded(state: &HostState, rel: &str, cond: Option<&HeaderMap>) -> Lookup {
    let Some((bytes, etag)) = state.embedded.get(rel) else { return Lookup::Absent };
    if cond.is_some_and(|h| etag.to_str().is_ok_and(|s| if_none_match_weak(h, s))) { Lookup::NotModified(etag.clone()) } else { Lookup::Found(bytes.clone(), etag.clone()) }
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

fn serve_bytes_cached(method: &Method, headers: &HeaderMap, bytes: Bytes, mime: &'static str, cc: &'static str, etag: Option<HeaderValue>) -> Result<Response, StatusCode> {
    let etag = match etag { Some(e) => e, None => weak_etag(&bytes).ok_or(StatusCode::INTERNAL_SERVER_ERROR)? };
    let (status, body) = if etag.to_str().is_ok_and(|s| if_none_match_weak(headers, s)) { (StatusCode::NOT_MODIFIED, Body::empty()) }
        else if *method == Method::HEAD { (StatusCode::OK, Body::empty()) } else { (StatusCode::OK, Body::from(bytes)) };
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(header::ETAG, etag); h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")); h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if status == StatusCode::OK { h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime)); }
    Ok(resp)
}

async fn handle_asset(State(state): State<Arc<HostState>>, method: Method, OriginalUri(uri): OriginalUri, headers: HeaderMap) -> Result<Response, StatusCode> {
    let rel_path = rel_req_path(&state, &uri)?;
    serve_resolved_asset(&state, &method, &headers, rel_path, resolve_asset_route(rel_path)?).await
}

async fn serve_resolved_asset(state: &Arc<HostState>, method: &Method, headers: &HeaderMap, rel_path: &str, r: AssetRoute) -> Result<Response, StatusCode> {
    let (rel, segs, mime, cc, kind) = (r.rel, r.segs, r.mime, r.cc, r.kind);
    let ov = plugin_assets::refresh_overlay(state).await;
    if segs.first().map(String::as_str) == Some("plugin-assets") {
        plugin_assets::authorize_plugin_asset_segs(state, ov.as_deref(), &segs, false).await?;
    }
    let cond = (rel != "manifest.webmanifest" || state.base_path.is_empty()).then_some(headers);
    let mut resp = match load_asset_with_overlay(state, ov.as_deref(), &rel, segs, MAX_UI_ASSET_BYTES, cond).await? {
        Lookup::NotModified(e) => serve_bytes_cached(method, headers, Bytes::new(), mime, cc, Some(e))?,
        Lookup::Found(b, _) if rel == "manifest.webmanifest" && !state.base_path.is_empty() => {
            serve_bytes_cached(method, headers, rewrite_manifest_base(b, &state.base_path), mime, cc, None)?
        }
        Lookup::Found(b, e) => serve_bytes_cached(method, headers, b, mime, cc, Some(e))?,
        Lookup::Absent if rel == "manifest.webmanifest" => {
            serve_bytes_cached(method, headers, rewrite_manifest_base(Bytes::from_static(DEFAULT_MANIFEST_BYTES), &state.base_path), mime, cc, None)?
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
    else if rel == "manifest.webmanifest" { h.insert(header::VARY, HeaderValue::from_static("Cookie, Sec-CH-Prefers-Color-Scheme")); }
    match kind {
        AssetKind::Shell => { h.insert(header::CONTENT_SECURITY_POLICY, state.shell_csp.clone()); h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")); h.insert(PERM_HDR, HeaderValue::from_static(shell_pp)); }
        AssetKind::Sandboxed => {
            h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_ASSET_CSP));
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

async fn handle_post_frame_cap(State(state): State<Arc<HostState>>, ci: Option<Extension<ConnectInfo<SocketAddr>>>, tp: Option<Extension<TrustedProxy>>, headers: HeaderMap, Json(req): Json<FrameMintRequest>) -> Response {
    let trusted = match rate_limit::check_request(&state.frame_limiter, ci.map(|Extension(c)| c.0.ip()), tp.map(|Extension(t)| t), &state.trusted_proxies, &headers) {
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
            match load_asset_with_overlay(state, ov.as_deref(), &segs.join("/"), segs, MAX_UI_ASSET_BYTES, None).await {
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
    let lookup = match load_asset_with_overlay(&state, ov.as_deref(), &segs.join("/"), segs, MAX_UI_ASSET_BYTES, Some(req.headers())).await {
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

fn resolve_logo_bytes(asset: LogoAsset, rel_path: &str, query: Option<&str>) -> Bytes {
    if rel_path == "/favicon.svg" { if let Some(live) = LogoColors::from_favicon_query(query) { return Bytes::from(render_logo_svg(live).into_bytes()); } }
    Bytes::copy_from_slice(&render_logo_asset(asset, LogoColors::default()))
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
        return serve_resolved_asset(&state, &method, &headers, rel_path, resolve_asset_route("/manifest.webmanifest")?).await;
    }
    if let Some(asset) = LogoAsset::from_path(rel_path) {
        if !matches!(method, Method::GET | Method::HEAD) { return Err(StatusCode::METHOD_NOT_ALLOWED); }
        let file = rel_path.trim_start_matches('/');
        let mut resp = match load_asset(&state, file, vec![file.into()], MAX_UI_ASSET_BYTES, Some(&headers)).await? {
            Lookup::NotModified(e) => serve_bytes_cached(&method, &headers, Bytes::new(), asset.content_type(), "no-cache", Some(e))?,
            Lookup::Found(b, e) => serve_bytes_cached(&method, &headers, b, asset.content_type(), "no-cache", Some(e))?,
            Lookup::Absent => serve_bytes_cached(&method, &headers, resolve_logo_bytes(asset, rel_path, uri.query()), asset.content_type(), "no-cache", None)?,
        };
        if asset.is_svg() { resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_ASSET_CSP)); }
        return Ok(resp);
    }
    let masked = ["/api", "/stores", "/assets", "/plugin-assets", "/user-assets", "/frame", "/widget_frame", "/__gallery", "/.well-known"].iter().any(|p| rel_path == *p || rel_path.starts_with(&format!("{p}/")));
    if masked || !matches!(method, Method::GET | Method::HEAD) || rel_path.rsplit('/').next().is_some_and(|s| s.contains('.')) {
        return Ok(json_resp(StatusCode::NOT_FOUND, Bytes::from_static(br#"{"error":"not found"}"#)));
    }
    match serve_resolved_asset(&state, &method, &headers, "/", resolve_asset_route("/")?).await {
        Ok(r) => Ok(r), Err(StatusCode::NOT_FOUND) => Ok(json_resp(StatusCode::NOT_FOUND, Bytes::from_static(br#"{"error":"not found"}"#))), Err(st) => Err(st),
    }
}

fn normalize_static_base_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) { return Err("base_path must not contain control characters".into()); }
    let t = raw.trim();
    if t.is_empty() || t == "/" { Ok(String::new()) } else { normalize_base_path(&if t.starts_with('/') { t.to_string() } else { format!("/{t}") }) }
}

fn build_csp_policies(hashes: &[String], raw_origins: &[String], stores: &[StoreEndpoint], any_https: bool) -> Result<(HeaderValue, String), StaticUiHostError> {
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
    Ok((HeaderValue::from_str(&csp).map_err(|e| StaticUiHostError::InvalidConfig(e.to_string()))?, pair_extra))
}

fn rewrite_manifest_base(raw: Bytes, base_path: &str) -> Bytes {
    if base_path.is_empty() { return raw; }
    let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&raw) else { return raw };
    if let Some(obj) = val.as_object_mut() {
        for key in ["id", "start_url", "scope"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) { obj.insert(key.into(), serde_json::Value::String(prefix_base_path(base_path, &s))); }
        }
        for icon in obj.get_mut("icons").and_then(|v| v.as_array_mut()).into_iter().flatten() {
            if let Some(src) = icon.get("src").and_then(|v| v.as_str()).filter(|s| s.starts_with('/')).map(str::to_string) {
                if let Some(m) = icon.as_object_mut() { m.insert("src".into(), serde_json::Value::String(prefix_base_path(base_path, &src))); }
            }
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
