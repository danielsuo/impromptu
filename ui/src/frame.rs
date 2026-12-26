//! Capability-scoped `/api/frame` + `/api/frame/{cap}` document endpoint for `<imp-frame>`
//! (`ui/SPEC.md` §7.2.6): `blob:`-free HTTP-header CSP (`'imp'` & `'mcp-apps'` SEP-1865 profiles),
//! CORS immutable `/assets/<sha16>/ui/*` importmap (omitting direct-network transports), and
//! nonced private `MessageChannel` bootstrap.

use crate::asset_pack::{
    build_cached_asset_response, fill_os_csprng, is_sha16, load_asset_manifest_for_overlay,
    lookup_plugin_asset_for_frame, parse_strict_prefixed_path, resolve_user_asset_cached,
    stamp_public_cors_headers, strict_asset_mime, AssetManifest, CachedAsset, CspNonce,
    PluginAssetLookupError, UiAssetOverlay, IMMUTABLE_PRIVATE_CC, SANDBOX_ASSET_CSP,
};
use crate::auth::{is_https_request, resolve_http_caller, TrustedProxy};
use crate::server::{blocking, hdr, json_ok, ApiErr, AppState};
use crate::settings::strip_base_path;
use crate::ui_construct::ui_assets_dir_for_config;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, OriginalUri, Path, Request, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::is_valid_plugin_ident;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_FRAME_SOURCE_BYTES: usize = 256 * 1024;
const MAX_FRAME_MINT_BODY_BYTES: usize = 320 * 1024;
const MAX_FRAME_TITLE_BYTES: usize = 256;
const MAX_FRAME_URL_BYTES: usize = 1024;
const MAX_PENDING_CAPS: usize = 256;
const FRAME_CAP_TTL: Duration = Duration::from_secs(60);
const MAX_ASSET_CAPS: usize = 512;
const FRAME_ASSET_CAP_TTL: Duration = Duration::from_secs(15 * 60);
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";

/// Path prefix for host-only `@imp/core` modules structurally withheld from sandboxed frames
/// (direct network, native bridge, SharedWorker/SSE, Service Worker facade, and server-drive relay).
pub(crate) const HOST_CORE_PREFIX: &str = "ui/core/host/";
/// Root Service Worker entrypoint withheld from sandboxed frames alongside `*.sw`/`*.worker`.
pub(crate) const SW_CORE_ENTRY: &str = "ui/core/sw.js";
/// Path-encoded filename suffixes (before `.js`/`.mjs`) withheld from sandboxed frames.
pub(crate) const FRAME_EXCLUDED_CORE_SUFFIXES: &[&str] = &[".host", ".sw", ".worker"];

/// Returns `true` when a `ui/core/`-relative path (with or without `.js`/`.mjs`) belongs to a
/// host-only or worker execution zone and must stay out of sandboxed frames.
pub(crate) fn is_frame_excluded_core_rel(rel: &str) -> bool {
    let stem = rel
        .strip_suffix(".js")
        .or_else(|| rel.strip_suffix(".mjs"))
        .unwrap_or(rel);
    let host_rel = HOST_CORE_PREFIX.strip_prefix("ui/core/").unwrap_or("host/");
    let sw_stem = SW_CORE_ENTRY
        .strip_prefix("ui/core/")
        .and_then(|s| s.strip_suffix(".js"))
        .unwrap_or("sw");
    stem.starts_with(host_rel)
        || stem == sw_stem
        || FRAME_EXCLUDED_CORE_SUFFIXES.iter().any(|sfx| stem.ends_with(sfx))
}

/// Returns `true` when a logical `ui/*` asset path belongs to a host-only or worker `ui/core/`
/// execution zone and must be withheld from sandboxed frame importmaps, `srcUrl`, and public CORS.
pub(crate) fn is_frame_excluded_core_asset(logical: &str) -> bool {
    logical
        .strip_prefix("ui/core/")
        .is_some_and(is_frame_excluded_core_rel)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameProtocol {
    #[serde(rename = "imp")]
    Imp,
    #[serde(rename = "mcp-apps")]
    McpApps,
}

impl FrameProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imp => "imp",
            Self::McpApps => "mcp-apps",
        }
    }

    pub fn resolve(raw: Option<&str>, src_url: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some("imp") => Ok(Self::Imp),
            Some("mcp-apps") => Ok(Self::McpApps),
            Some(other) => Err(format!("unsupported frame protocol '{other}'")),
            None => {
                if src_url.is_some_and(|u| u.trim_start().starts_with("ui://")) {
                    Ok(Self::McpApps)
                } else {
                    Ok(Self::Imp)
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FrameMintRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    src_html: Option<String>,
    #[serde(default)]
    src_module: Option<String>,
    #[serde(default)]
    src_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrameMintResponse {
    cap: String,
    url: String,
    init_nonce: String,
    protocol: FrameProtocol,
}

/// Immutable asset namespace bound to a per-frame 128-bit CORS asset capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameAssetScope {
    Plugin { plugin: String, sha16: String },
    User { sha16: String },
}

impl FrameAssetScope {
    pub fn validate(&self) -> Result<(), String> {
        let ok = match self {
            Self::Plugin { plugin, sha16 } => is_valid_plugin_ident(plugin) && is_sha16(sha16),
            Self::User { sha16 } => is_sha16(sha16),
        };
        if ok {
            Ok(())
        } else {
            Err("invalid frame asset scope".into())
        }
    }

    pub fn cap_prefix(&self, cap: &str) -> String {
        match self {
            Self::Plugin { plugin, sha16 } => format!("/plugin-assets/{plugin}/{sha16}/{cap}/"),
            Self::User { sha16 } => format!("/user-assets/{sha16}/{cap}/"),
        }
    }
}

#[derive(Debug, Clone)]
struct PendingFrame {
    principal: String,
    origin: String,
    title: String,
    protocol: FrameProtocol,
    init_nonce: String,
    src_html: String,
    src_module: Option<String>,
    src_url: Option<String>,
    cap_prefix: Option<String>,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct FrameAssetCap {
    principal: String,
    origin: String,
    scope: FrameAssetScope,
    expires_at: Instant,
    last_seq: u64,
}

#[derive(Default)]
struct RegistryInner {
    entries: HashMap<String, PendingFrame>,
    order: VecDeque<String>,
    assets: HashMap<String, FrameAssetCap>,
    asset_lru: BTreeMap<u64, String>,
    asset_expiry: BTreeSet<(Instant, String)>,
    asset_seq: u64,
}

/// Bounded in-memory registry of single-use 128-bit `/api/frame/{cap}` document capabilities and
/// TTL/LRU-bounded per-frame 128-bit asset capabilities, both bound to `(principal, origin)`.
#[derive(Default)]
pub struct FrameRegistry {
    inner: std::sync::Mutex<RegistryInner>,
}

impl FrameRegistry {
    fn remove_asset(inner: &mut RegistryInner, cap: &str) {
        if let Some(old) = inner.assets.remove(cap) {
            inner.asset_lru.remove(&old.last_seq);
            inner.asset_expiry.remove(&(old.expires_at, cap.to_string()));
        }
    }

    fn purge_expired(inner: &mut RegistryInner, now: Instant) {
        while let Some(front) = inner.order.front() {
            let expired = inner.entries.get(front).is_none_or(|e| e.expires_at <= now);
            if expired {
                if let Some(k) = inner.order.pop_front() {
                    inner.entries.remove(&k);
                }
            } else {
                break;
            }
        }
        if inner.order.len() > MAX_PENDING_CAPS * 2 {
            inner.order.retain(|k| inner.entries.contains_key(k));
        }
        while inner.asset_expiry.first().is_some_and(|(exp, _)| *exp <= now) {
            let Some((_, cap)) = inner.asset_expiry.pop_first() else {
                break;
            };
            if inner.assets.get(&cap).is_some_and(|e| e.expires_at <= now) {
                if let Some(old) = inner.assets.remove(&cap) {
                    inner.asset_lru.remove(&old.last_seq);
                }
            }
        }
    }

    fn insert(&self, cap: String, entry: PendingFrame, now: Instant) {
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        while inner.entries.len() >= MAX_PENDING_CAPS {
            let Some(oldest) = inner.order.pop_front() else { break };
            inner.entries.remove(&oldest);
        }
        inner.order.push_back(cap.clone());
        inner.entries.insert(cap, entry);
    }

    fn take(&self, cap: &str, now: Instant) -> Option<PendingFrame> {
        if !is_hex128(cap) {
            return None;
        }
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        inner.entries.remove(cap).filter(|e| e.expires_at > now)
    }

    fn insert_asset_at(&self, cap: String, mut entry: FrameAssetCap, now: Instant) {
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        Self::remove_asset(&mut inner, &cap);
        if entry.expires_at <= now {
            return;
        }
        while inner.assets.len() >= MAX_ASSET_CAPS {
            let Some((_, oldest)) = inner.asset_lru.pop_first() else {
                break;
            };
            if let Some(old) = inner.assets.remove(&oldest) {
                inner.asset_expiry.remove(&(old.expires_at, oldest));
            }
        }
        inner.asset_seq = inner.asset_seq.saturating_add(1);
        entry.last_seq = inner.asset_seq;
        inner.asset_lru.insert(entry.last_seq, cap.clone());
        inner.asset_expiry.insert((entry.expires_at, cap.clone()));
        inner.assets.insert(cap, entry);
    }

    /// Mints a fresh 128-bit asset capability bound to `(principal, origin, scope)`.
    pub fn mint_asset_cap(
        &self,
        principal: &str,
        origin: &str,
        scope: FrameAssetScope,
    ) -> Result<String, String> {
        if principal.trim().is_empty() {
            return Err("frame asset capability requires a principal".into());
        }
        if origin.trim().is_empty() {
            return Err("frame asset capability requires an origin".into());
        }
        scope.validate()?;
        let cap = mint_hex128()?;
        let now = Instant::now();
        self.insert_asset_at(
            cap.clone(),
            FrameAssetCap {
                principal: principal.to_string(),
                origin: origin.to_string(),
                scope,
                expires_at: now + FRAME_ASSET_CAP_TTL,
                last_seq: 0,
            },
            now,
        );
        Ok(cap)
    }

    fn verify_asset_cap_at(
        &self,
        cap: &str,
        principal: Option<&str>,
        origin: &str,
        scope: &FrameAssetScope,
        now: Instant,
    ) -> bool {
        if !is_hex128(cap) {
            return false;
        }
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        let Some(old_seq) = inner.assets.get(cap).and_then(|e| {
            (e.expires_at > now
                && e.origin == origin
                && &e.scope == scope
                && principal.is_none_or(|p| e.principal == p))
            .then_some(e.last_seq)
        }) else {
            return false;
        };
        inner.asset_lru.remove(&old_seq);
        inner.asset_seq = inner.asset_seq.saturating_add(1);
        let seq = inner.asset_seq;
        if let Some(entry) = inner.assets.get_mut(cap) {
            entry.last_seq = seq;
        }
        inner.asset_lru.insert(seq, cap.to_string());
        true
    }

    /// Checks whether `cap` is a live capability for `(origin, scope)`, refreshing its LRU rank.
    pub fn verify_asset_cap(&self, cap: &str, origin: &str, scope: &FrameAssetScope) -> bool {
        self.verify_asset_cap_at(cap, None, origin, scope, Instant::now())
    }

    fn verify_asset_cap_for_principal(
        &self,
        cap: &str,
        principal: &str,
        origin: &str,
        scope: &FrameAssetScope,
    ) -> bool {
        self.verify_asset_cap_at(cap, Some(principal), origin, scope, Instant::now())
    }

    /// Revokes all pending frame document and scoped asset capabilities minted by `principal`,
    /// returning the number of removed entries.
    pub fn revoke_principal(&self, principal: &str) -> usize {
        let mut guard = lock_or_recover(&self.inner);
        let inner = &mut *guard;
        let before_docs = inner.entries.len();
        inner.entries.retain(|_, e| e.principal != principal);
        let removed_docs = before_docs - inner.entries.len();
        if removed_docs > 0 {
            inner.order.retain(|k| inner.entries.contains_key(k));
        }
        let revoked_assets: Vec<String> = inner
            .assets
            .iter()
            .filter(|(_, e)| e.principal == principal)
            .map(|(k, _)| k.clone())
            .collect();
        let removed_assets = revoked_assets.len();
        for cap in revoked_assets {
            Self::remove_asset(inner, &cap);
        }
        removed_docs + removed_assets
    }
}

pub(crate) fn auth_routes(state: AppState) -> Router {
    Router::new()
        .route("/api/frame", post(handle_post_frame))
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_FRAME_MINT_BODY_BYTES))
}

pub(crate) fn cap_routes(state: AppState) -> Router {
    Router::new()
        .route("/api/frame/{cap}", get(handle_get_frame))
        .with_state(state)
}

fn mint_hex128() -> Result<String, String> {
    let mut buf = [0u8; 16];
    fill_os_csprng(&mut buf)?;
    Ok(hex::encode(buf))
}

pub fn is_hex128(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validates HTTP `Host` + scheme into a strict `<scheme>://<authority>` origin safe for CSP headers,
/// stripping scheme-default ports (`:80` for `http`, `:443` for `https`).
pub fn resolve_request_origin(headers: &HeaderMap) -> Result<String, String> {
    resolve_request_origin_with(headers, false)
}

/// Same as [`resolve_request_origin`], also honoring the outermost `X-Forwarded-Host` and
/// `X-Forwarded-Proto` when `trust_forwarded` is `true` (i.e. immediate peer is in
/// `[ui].trusted_proxies`).
pub fn resolve_request_origin_with(
    headers: &HeaderMap,
    trust_forwarded: bool,
) -> Result<String, String> {
    let forwarded = if trust_forwarded {
        hdr(headers, "x-forwarded-host")
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let raw_host = forwarded
        .or_else(|| hdr(headers, header::HOST.as_str()).map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| "missing Host header".to_string())?;
    if !raw_host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return Err("invalid Host header".into());
    }
    let auth: Authority = raw_host.parse().map_err(|_| "invalid Host authority".to_string())?;
    if auth.as_str() != raw_host || auth.host().is_empty() {
        return Err("malformed Host authority".into());
    }
    let scheme = if trust_forwarded && is_https_request(headers) {
        "https"
    } else {
        "http"
    };
    let host_lc = auth.host().to_ascii_lowercase();
    let non_default_port = auth
        .port_u16()
        .filter(|&p| !((scheme == "http" && p == 80) || (scheme == "https" && p == 443)));
    match non_default_port {
        Some(port) => Ok(format!("{scheme}://{host_lc}:{port}")),
        None => Ok(format!("{scheme}://{host_lc}")),
    }
}

/// Validates an optional single-use sandboxed asset prefix (`/plugin-assets/<plugin>/<sha16>/<cap>/`
/// or `/user-assets/<sha16>/<cap>/`).
pub fn validate_cap_prefix(prefix: &str) -> Result<(), String> {
    let Some(inner) = prefix.strip_prefix('/').and_then(|s| s.strip_suffix('/')) else {
        return Err("capability prefix must start and end with '/'".into());
    };
    let segs: Vec<&str> = inner.split('/').collect();
    let ok = match segs.as_slice() {
        ["plugin-assets", plugin, sha16, cap] => {
            is_valid_plugin_ident(plugin) && is_sha16(sha16) && is_hex128(cap)
        }
        ["user-assets", sha16, cap] => is_sha16(sha16) && is_hex128(cap),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("invalid sandboxed asset capability prefix '{prefix}'"))
    }
}

fn is_clean_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && rel.split('/').all(|seg| {
            !seg.is_empty()
                && !seg.starts_with('.')
                && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn is_module_ext(path: &str) -> bool {
    path.ends_with(".js") || path.ends_with(".mjs")
}

fn normalize_origin_header(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_suffix(":80")
        .filter(|p| p.len() > 7 && p[..7].eq_ignore_ascii_case("http://"))
        .or_else(|| {
            trimmed
                .strip_suffix(":443")
                .filter(|p| p.len() > 8 && p[..8].eq_ignore_ascii_case("https://"))
        })
        .unwrap_or(trimmed)
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedFrameSrcUrl {
    Core(String),
    Scoped {
        scope: FrameAssetScope,
        existing_cap: Option<String>,
        rel: String,
    },
}

fn split_optional_cap_rel(tail: &str) -> Option<(Option<String>, String)> {
    let (existing_cap, rel) = match tail.split_once('/') {
        Some((first, after)) if is_hex128(first) => (Some(first.to_string()), after),
        _ => (None, tail),
    };
    (is_module_ext(rel) && is_clean_rel_path(rel)).then(|| (existing_cap, rel.to_string()))
}

/// Parses and syntactically validates a frame `srcUrl` (`.js`/`.mjs`).
/// Rejects `blob:`, `data:`, `javascript:`, external origins, traversal, and unmapped `ui://`.
fn parse_frame_src_url(
    raw: &str,
    origin: &str,
    base_path: &str,
    manifest: &AssetManifest,
) -> Result<ParsedFrameSrcUrl, String> {
    let u = raw.trim();
    if u.is_empty() || u.len() > MAX_FRAME_URL_BYTES || u.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
        return Err("invalid srcUrl".into());
    }
    let rel_u = strip_base_path(u, base_path).unwrap_or(u);
    if let Some(rest) = rel_u.strip_prefix("/assets/") {
        let Some((sha16, logical)) = rest.split_once('/') else {
            return Err("invalid /assets/ srcUrl".into());
        };
        if sha16 != manifest.asset_manifest_hash
            || !logical.starts_with("ui/")
            || logical.starts_with("ui/gallery/")
            || !is_module_ext(logical)
            || !is_clean_rel_path(logical)
            || is_frame_excluded_core_asset(logical)
            || !manifest.assets.contains_key(logical)
        {
            return Err("srcUrl is not a permitted immutable UI module".into());
        }
        return Ok(ParsedFrameSrcUrl::Core(format!(
            "{origin}{base_path}/assets/{sha16}/{logical}"
        )));
    }
    if let Some(rest) = rel_u.strip_prefix("/plugin-assets/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if let [plugin, sha16, tail] = parts.as_slice() {
            let scope = FrameAssetScope::Plugin {
                plugin: (*plugin).to_string(),
                sha16: (*sha16).to_string(),
            };
            if scope.validate().is_ok() {
                if let Some((existing_cap, rel)) = split_optional_cap_rel(tail) {
                    return Ok(ParsedFrameSrcUrl::Scoped {
                        scope,
                        existing_cap,
                        rel,
                    });
                }
            }
        }
        return Err("invalid plugin-assets srcUrl".into());
    }
    if let Some(rest) = rel_u.strip_prefix("/user-assets/") {
        if let Some((sha16, tail)) = rest.split_once('/') {
            let scope = FrameAssetScope::User {
                sha16: sha16.to_string(),
            };
            if scope.validate().is_ok() {
                if let Some((existing_cap, rel)) = split_optional_cap_rel(tail) {
                    return Ok(ParsedFrameSrcUrl::Scoped {
                        scope,
                        existing_cap,
                        rel,
                    });
                }
            }
        }
        return Err("invalid user-assets srcUrl".into());
    }
    Err("srcUrl scheme or path is not allowed in <imp-frame>".into())
}

async fn lookup_scoped_asset(
    s: &AppState,
    scope: &FrameAssetScope,
    rel_segs: Vec<String>,
) -> Result<CachedAsset, PluginAssetLookupError> {
    match scope {
        FrameAssetScope::Plugin { plugin, sha16 } => {
            lookup_plugin_asset_for_frame(s, plugin.clone(), sha16.clone(), rel_segs).await
        }
        FrameAssetScope::User { sha16 } => {
            let ui_dir = ui_assets_dir_for_config(s.cfg.config_path.as_deref())
                .ok_or(PluginAssetLookupError::NotFound)?;
            let sha16 = sha16.clone();
            tokio::task::spawn_blocking(move || {
                resolve_user_asset_cached(&ui_dir, &sha16, &rel_segs)
            })
            .await
            .ok()
            .flatten()
            .ok_or(PluginAssetLookupError::NotFound)
        }
    }
}

async fn resolve_and_mint_src_url(
    s: &AppState,
    raw: &str,
    principal: &str,
    origin: &str,
    manifest: &AssetManifest,
) -> Result<(String, Option<String>), ApiErr> {
    let base_path = &s.cfg.base_path;
    match parse_frame_src_url(raw, origin, base_path, manifest).map_err(ApiErr::bad)? {
        ParsedFrameSrcUrl::Core(url) => Ok((url, None)),
        ParsedFrameSrcUrl::Scoped {
            scope,
            existing_cap,
            rel,
        } => {
            if let Some(ref cap) = existing_cap {
                if !s
                    .frames
                    .verify_asset_cap_for_principal(cap, principal, origin, &scope)
                {
                    return Err(ApiErr::bad("invalid or expired frame asset capability"));
                }
            }
            let rel_segs: Vec<String> = rel.split('/').map(str::to_string).collect();
            match lookup_scoped_asset(s, &scope, rel_segs).await {
                Ok(_) => {}
                Err(PluginAssetLookupError::Forbidden(reason)) => {
                    return Err(ApiErr(StatusCode::FORBIDDEN, reason.into()));
                }
                Err(PluginAssetLookupError::NotFound) => {
                    return Err(ApiErr::bad("frame srcUrl asset not found"));
                }
            }
            let asset_cap = match existing_cap {
                Some(cap) => {
                    if !s
                        .frames
                        .verify_asset_cap_for_principal(&cap, principal, origin, &scope)
                    {
                        return Err(ApiErr::bad("invalid or expired frame asset capability"));
                    }
                    cap
                }
                None => s
                    .frames
                    .mint_asset_cap(principal, origin, scope.clone())
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?,
            };
            let prefix = scope.cap_prefix(&asset_cap);
            validate_cap_prefix(&prefix)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            Ok((format!("{origin}{base_path}{prefix}{rel}"), Some(prefix)))
        }
    }
}

/// Builds the exact HTTP-header `Content-Security-Policy` for `<imp-frame>` (`ui/SPEC.md` §7.2.6):
/// zero `blob:`, zero `'unsafe-eval'`, zero `'unsafe-inline'` script or `<style>` elements,
/// explicit `frame-ancestors <origin>`, and `style-src-attr 'unsafe-inline'` strictly on `'mcp-apps'`.
pub fn build_frame_csp(
    protocol: FrameProtocol,
    nonce: &str,
    origin: &str,
    manifest_hash: &str,
    cap_prefix: Option<&str>,
) -> Result<String, String> {
    build_frame_csp_with_base_path(protocol, nonce, origin, "", manifest_hash, cap_prefix)
}

fn build_frame_csp_with_base_path(
    protocol: FrameProtocol,
    nonce: &str,
    origin: &str,
    base_path: &str,
    manifest_hash: &str,
    cap_prefix: Option<&str>,
) -> Result<String, String> {
    if !is_sha16(manifest_hash) {
        return Err("invalid asset_manifest_hash".into());
    }
    if nonce.len() < 16
        || nonce.len() > 128
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
    {
        return Err("invalid CSP nonce".into());
    }
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"))
    else {
        return Err("invalid frame origin scheme".into());
    };
    if rest.is_empty()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return Err("invalid frame origin authority".into());
    }
    let mut allowed = format!("{origin}{base_path}/assets/{manifest_hash}/ui/");
    if let Some(prefix) = cap_prefix {
        validate_cap_prefix(prefix)?;
        allowed.push(' ');
        allowed.push_str(origin);
        allowed.push_str(base_path);
        allowed.push_str(prefix);
    }
    let style_extra = match protocol {
        FrameProtocol::Imp => String::new(),
        FrameProtocol::McpApps => {
            format!("; style-src-elem 'nonce-{nonce}' {allowed}; style-src-attr 'unsafe-inline'")
        }
    };
    Ok(format!(
        "default-src 'none'; script-src 'nonce-{nonce}' {allowed}; style-src 'nonce-{nonce}' {allowed}{style_extra}; \
img-src data: {allowed}; font-src data: {allowed}; connect-src 'none'; worker-src 'none'; frame-src 'none'; \
object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors {origin}"
    ))
}

pub(crate) fn build_frame_importmap_json(origin: &str, manifest: &AssetManifest) -> String {
    let base = format!("{origin}/assets/{}/ui", manifest.asset_manifest_hash);
    let mut imports: BTreeMap<String, String> = BTreeMap::new();
    imports.insert("@imp/theme".into(), format!("{base}/theme/index.js"));
    imports.insert("@imp/theme/".into(), format!("{base}/theme/"));
    imports.insert("@imp/components/".into(), format!("{base}/components/"));
    if manifest.assets.contains_key("ui/core/transports/frame.js") {
        imports.insert("@imp/core/transport".into(), format!("{base}/core/transports/frame.js"));
    }
    for key in manifest.assets.keys() {
        if !key.starts_with("ui/core/") || !key.ends_with(".js") {
            continue;
        }
        if is_frame_excluded_core_asset(key.as_str()) {
            continue;
        }
        let rel = &key["ui/core/".len()..];
        let url = format!("{base}/core/{rel}");
        imports.insert(format!("@imp/core/{rel}"), url.clone());
        if let Some(stem) = rel.strip_suffix(".js") {
            imports.insert(format!("@imp/core/{stem}"), url);
        }
    }
    let json = serde_json::to_string(&serde_json::json!({ "imports": imports }))
        .unwrap_or_else(|_| "{\"imports\":{}}".into());
    json.replace('<', "\\u003c")
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Neutralizes case-insensitive `</script` and `<!--` sequences inside nonced inline `<script>`
/// so guest code can never exit script-data or enter HTML5 script-data-double-escaped state.
fn escape_inline_script(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if i + 4 <= bytes.len() && &bytes[i..i + 4] == b"<!--" {
                out.push_str("<\\!--");
                i += 4;
                continue;
            }
            if i + 8 <= bytes.len()
                && bytes[i + 1] == b'/'
                && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"script")
            {
                out.push_str("<\\/");
                i += 2;
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Self-contained nonced `<head>` bootstrap: scrubs all script nonces before guest evaluation,
/// completes the single 128-bit `frame.hello` -> `MessageChannel` `port2` handshake (keeping
/// `port2` inside its private closure), applies 44-token live theme updates via a private
/// `CSSStyleSheet` (zero `style-src-attr` usage), forwards trusted non-IME
/// `F6`/`Shift+F6`/platform-gated dynamic host escape chords (default `Mod+Shift+p`, `Mod+Shift+f`,
/// `Mod+p`, `Mod+1..9`)/unhandled `Escape` via `frame.escape_focus`,
/// and exposes the typed `impFrame` + SEP-1865 MCP Apps JSON-RPC bridge.
fn render_bootstrap_js(origin: &str, init_nonce: &str, protocol: FrameProtocol) -> String {
    let safe_origin: String = origin
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '-' | '[' | ']'))
        .collect();
    let init_nonce: String = init_nonce.chars().filter(char::is_ascii_hexdigit).collect();
    let proto = protocol.as_str();
    format!(
        r#"(()=>{{
'use strict';
const ORIGIN='{safe_origin}',NONCE='{init_nonce}',PROTO='{proto}',win=window,doc=document,root=doc.documentElement,parentWin=win.parent;
const fnCall=Function.prototype.call,mpPost=typeof MessagePort==='function'?fnCall.bind(MessagePort.prototype.postMessage):null;
const qPush=fnCall.bind(Array.prototype.push),qShift=fnCall.bind(Array.prototype.shift);
const bindGet=(P,k)=>{{const g=P&&Object.getOwnPropertyDescriptor(P,k)?.get;return g?fnCall.bind(g):null;}};
const meData=bindGet(win.MessageEvent?.prototype,'data'),mePorts=bindGet(win.MessageEvent?.prototype,'ports');
for(const s of doc.querySelectorAll('script')){{s.nonce='';s.removeAttribute('nonce');}}
doc.currentScript?.remove();
let port=null,fid='',caps=Object.freeze({{capabilities:Object.freeze([]),tainted:true}}),curTheme=null,curParams=null,curAvail=null,rseq=0,mseq=0,readySent=false,manualReady=false,resReady;
let IS_MAC=/mac|iphone|ipad|ipod/i.test((win.navigator?.platform??'')+' '+(win.navigator?.userAgent??''));
const DEF_CHORDS='F6 Shift+F6 Escape Mod+Shift+p Mod+Shift+f Mod+p Mod+1 Mod+2 Mod+3 Mod+4 Mod+5 Mod+6 Mod+7 Mod+8 Mod+9'.split(' ');
const SPUNCT=new Set('?!@#$%^&*()_+{{}}|:"<>~'),KEY_MAP=Object.assign(Object.create(null),{{'.':'Period',',':'Comma','/':'Slash','\\':'Backslash',';':'Semicolon',"'":'Quote','`':'Backquote','-':'Minus','=':'Equal','[':'BracketLeft',']':'BracketRight',' ':'Space',escape:'Escape',enter:'Enter',tab:'Tab',space:'Space',backspace:'Backspace',delete:'Delete',insert:'Insert',home:'Home',end:'End',pageup:'PageUp',pagedown:'PageDown',arrowup:'ArrowUp',arrowdown:'ArrowDown',arrowleft:'ArrowLeft',arrowright:'ArrowRight'}});
const MOD_KEYS=new Set('Control Shift Alt Meta AltGraph CapsLock NumLock ScrollLock Fn Hyper Super OS Compose'.split(' '));
let escChords=new Set(DEF_CHORDS);
const setChords=(list)=>{{
  if(!Array.isArray(list))return;
  const s=new Set(['F6','Shift+F6','Escape']);
  for(const c of list){{if(typeof c==='string'&&c.length>0&&c.length<=48&&!/\s/.test(c)&&s.size<64)s.add(c);}}
  escChords=s;
}};
const matchChord=(e)=>{{
  if(typeof e.key!=='string'||!e.key||MOD_KEYS.has(e.key)||e.getModifierState?.('AltGraph')||(!IS_MAC&&e.ctrlKey&&e.altKey&&!e.metaKey))return null;
  let rk=e.key;
  if(IS_MAC&&e.altKey&&!e.ctrlKey&&!e.metaKey&&typeof e.code==='string'){{rk=/^Key[A-Z]$/.test(e.code)?e.code[3].toLowerCase():/^Digit\d$/.test(e.code)?e.code[5]:rk;}}
  const kl=rk.toLowerCase();
  const k=rk.length===1&&((kl>='a'&&kl<='z')||(rk>='0'&&rk<='9')||SPUNCT.has(rk))?kl:(KEY_MAP[kl]||(/^f([1-9]|1\d|2[0-4])$/i.test(rk)?'F'+rk.slice(1):''));
  if(!k)return null;
  const sh=e.shiftKey&&!SPUNCT.has(k),mk=(pm,ct,al,sf,mt)=>[pm&&'Mod',ct&&'Ctrl',al&&'Alt',sf&&'Shift',mt&&'Meta',k].filter(Boolean).join('+');
  const pOn=IS_MAC?e.metaKey:e.ctrlKey,modC=pOn?mk(true,IS_MAC&&e.ctrlKey,e.altKey,sh,!IS_MAC&&e.metaKey):'',rawC=mk(false,e.ctrlKey,e.altKey,sh,e.metaKey);
  if(modC&&escChords.has(modC))return modC;
  return escChords.has(rawC)?rawC:null;
}};
const readyP=new Promise((r)=>{{resReady=r;}});
const q=[],rpcP=new Map(),mcpP=new Map(),tools=new Map(),thSubs=new Set(),sySubs=new Set(),prSubs=new Set(),avSubs=new Set(),msgSubs=new Set(),mcpSubs=new Set();
const TOK_RE=/^--imp-[a-z0-9-]+$/,ID_RE=/^[a-z][a-z0-9-]{{0,31}}$/,BAD_CSS=/[;{{}}\r\n\\]|url\s*\(|@import|expression\s*\(/i;
const BASE_CSS='@layer base{{html,body{{margin:0;box-sizing:border-box;min-inline-size:0;max-inline-size:100%;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}}html{{inline-size:100%;}}pre{{box-sizing:border-box;min-inline-size:0;max-inline-size:100%;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}}:where(div,section,article,figure,main,aside){{min-inline-size:0;}}:where(div,section,article,figure):has(>table),:where([style*="overflow-x:auto" i],[style*="overflow-x: auto" i],[style*="overflow-x:scroll" i],[style*="overflow-x: scroll" i],[style*="overflow:auto" i],[style*="overflow: auto" i],[style*="overflow:scroll" i],[style*="overflow: scroll" i]){{box-sizing:border-box;max-inline-size:100%;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}}}}';
let sheet=null;
try{{sheet=new CSSStyleSheet();sheet.replaceSync(BASE_CSS);doc.adoptedStyleSheets=[sheet];}}catch{{}}
const keepSheet=()=>{{if(!sheet)return;try{{const a=doc.adoptedStyleSheets;if(a[0]!==sheet)doc.adoptedStyleSheets=[sheet,...a.filter((x)=>x!==sheet)];}}catch{{}}}};
const num=(v,lo,hi,fb)=>typeof v==='number'&&Number.isFinite(v)?Math.round(Math.min(hi,Math.max(lo,v))*1e3)/1e3:fb;
const applyTheme=(t)=>{{
  if(!t||typeof t!=='object')return;
  curTheme=t;
  const id=typeof t.id==='string'&&ID_RE.test(t.id)?t.id:'default';
  const sc=(t.scheme??t.colorScheme??t.theme)==='dark'?'dark':'light';
  const ct=t.contrast==='more'?'more':'normal';
  const rm=Boolean(t.reducedMotion);
  const dn=num(t.density,0.75,1.5,1),ts=num(t.textScale,0.75,2.5,1),ms=rm?0:num(t.motionScale,0,10,1);
  root.setAttribute('data-theme',id);
  root.setAttribute('data-scheme',sc);
  root.setAttribute('data-contrast',ct);
  root.setAttribute('data-motion',rm?'reduce':'full');
  if(t.dir==='rtl'||t.dir==='ltr')root.setAttribute('dir',t.dir);
  const vars=t.tokens&&typeof t.tokens==='object'?t.tokens:(t.styles&&t.styles.variables&&typeof t.styles.variables==='object'?t.styles.variables:null);
  if(sheet){{
    let css=BASE_CSS+':root{{color-scheme:'+sc+';--imp-density:'+dn+';--imp-text-scale:'+ts+';--imp-motion-scale:'+ms+';';
    if(vars){{for(const k of Object.keys(vars)){{const v=vars[k];if(TOK_RE.test(k)&&typeof v==='string'&&v.length<=256&&!BAD_CSS.test(v))css+=k+':'+v+';';}}}}
    css+='}}';
    try{{sheet.replaceSync(css);keepSheet();}}catch{{}}
  }}
}};
const rawSend=(m)=>{{
  if(port){{try{{mpPost?mpPost(port,m):port.postMessage(m);return true;}}catch{{return false;}}}}
  if(q.length<32){{qPush(q,m);return true;}}
  return false;
}};
const mkErr=(c,msg)=>{{const e=new Error(typeof msg==='string'?msg:c);e.code=typeof c==='string'?c:'E_FRAME_RPC';return e;}};
const onPortMsg=(ev)=>{{
  const m=ev.data;
  if(!m||typeof m!=='object')return;
  if(m.jsonrpc==='2.0'){{
    if(m.method==='ui/notifications/host-context-changed'&&m.params&&typeof m.params==='object')applyTheme(m.params);
    if((typeof m.id==='string'||typeof m.id==='number')&&mcpP.has(m.id)){{
      const p=mcpP.get(m.id);mcpP.delete(m.id);
      if(m.error)p[1](mkErr(m.error.data?.code??String(m.error.code??'E_MCP'),m.error.message??'MCP error'));
      else p[0](m.result);
    }}
    for(const fn of [...mcpSubs]){{try{{fn(m);}}catch{{}}}}
    try{{win.dispatchEvent(new MessageEvent('message',{{data:m}}));}}catch{{}}
    return;
  }}
  if(m.v!==1||typeof m.type!=='string')return;
  if(m.type==='host.theme'){{applyTheme(m.theme);for(const fn of [...thSubs]){{try{{fn(m.theme);}}catch{{}}}}}}
  else if(m.type==='host.sync'){{for(const fn of [...sySubs]){{try{{fn(m.event,m.subId);}}catch{{}}}}}}
  else if(m.type==='host.params'&&m.params&&typeof m.params==='object'&&!Array.isArray(m.params)){{curParams=m.params;for(const fn of [...prSubs]){{try{{fn(m.params);}}catch{{}}}}}}
  else if(m.type==='host.availability'&&m.availability&&typeof m.availability==='object'&&!Array.isArray(m.availability)){{curAvail=m.availability;for(const fn of [...avSubs]){{try{{fn(m.availability);}}catch{{}}}}}}
  else if(m.type==='host.chords'){{setChords(m.chords);return;}}
  else if(m.type==='host.rpc_result'&&typeof m.reqId==='string'){{
    const p=rpcP.get(m.reqId);if(p){{rpcP.delete(m.reqId);m.ok?p[0](m.data):p[1](mkErr(m.error?.code,m.error?.message));}}
  }}else if(m.type==='host.tool_call'&&typeof m.callId==='string'&&typeof m.name==='string'){{
    const fn=tools.get(m.name);
    if(!fn){{rawSend({{v:1,type:'frame.tool_result',callId:m.callId,ok:false,error:'Unknown tool'}});return;}}
    Promise.resolve().then(()=>fn(m.args&&typeof m.args==='object'?m.args:{{}})).then(
      (value)=>rawSend({{v:1,type:'frame.tool_result',callId:m.callId,ok:true,value}}),
      (err)=>rawSend({{v:1,type:'frame.tool_result',callId:m.callId,ok:false,error:err instanceof Error?err.message.slice(0,200):'Tool failed'}})
    );
  }}
  for(const fn of [...msgSubs]){{try{{fn(m);}}catch{{}}}}
}};
const onInit=(ev)=>{{
  const d=meData?meData(ev):ev.data,pts=mePorts?mePorts(ev):ev.ports;
  if(port||ev.source!==parentWin||ev.origin!==ORIGIN||!d||d.v!==1||d.type!=='host.init'||d.initNonce!==NONCE||!pts||pts.length!==1)return;
  ev.stopImmediatePropagation();
  win.removeEventListener('message',onInit,true);
  port=pts[0];
  fid=typeof d.frameId==='string'?d.frameId:'';
  if(d.capabilities&&typeof d.capabilities==='object')caps=Object.freeze({{...d.capabilities}});
  if(d.platform==='mac'||d.platform==='other')IS_MAC=d.platform==='mac';
  if(Array.isArray(d.escapeChords))setChords(d.escapeChords);
  if(d.theme)applyTheme(d.theme);
  port.onmessage=onPortMsg;
  port.start();
  while(q.length)rawSend(qShift(q));
  if(d.theme){{for(const fn of [...thSubs]){{try{{fn(d.theme);}}catch{{}}}}}}
  resReady(bridge);
}};
win.addEventListener('message',onInit,true);
const rpc=(msg)=>new Promise((res,rej)=>{{const reqId='r'+(++rseq);rpcP.set(reqId,[res,rej]);if(!rawSend({{...msg,reqId}})){{rpcP.delete(reqId);rej(mkErr('E_CLOSED','Port closed'));}}}});
const sub=(set,fn)=>(set.add(fn),()=>{{set.delete(fn);}});
const bridge=Object.freeze({{
  get frameId(){{return fid;}},
  get protocol(){{return PROTO;}},
  get capabilities(){{return caps;}},
  get theme(){{return curTheme;}},
  get params(){{return curParams;}},
  get availability(){{return curAvail;}},
  get connected(){{return port!==null;}},
  get ready(){{manualReady=true;return readyP;}},
  send:(msg)=>rawSend(msg),
  notifyReady:()=>{{if(readySent)return true;readySent=true;return rawSend({{v:1,type:'frame.ready'}});}},
  resize:(height)=>rawSend({{v:1,type:'frame.resize',height}}),
  escapeFocus:(dir)=>rawSend({{v:1,type:'frame.escape_focus',dir}}),
  reportError:(detail)=>rawSend({{v:1,type:'frame.error',detail:String(detail??'').slice(0,256)}}),
  dispatch:(command,args)=>rpc({{v:1,type:'frame.dispatch',command,...(args!==undefined?{{args}}:{{}})}}),
  state:(method,payload)=>rpc({{v:1,type:'frame.state',method,payload}}),
  open:(intent)=>rpc({{v:1,type:'frame.open',intent}}),
  setSelection:(selection)=>rpc({{v:1,type:'frame.selection',selection}}),
  registerTools:(decls,state)=>{{
    const wire=[];const next=new Map();
    if(Array.isArray(decls)){{for(const t of decls){{if(t&&typeof t==='object'){{const {{run,...rest}}=t;wire.push(rest);if(typeof t.name==='string'&&typeof run==='function')next.set(t.name,run);}}}}}}
    return rpc({{v:1,type:'frame.tools',tools:wire,...(state!==undefined?{{state}}:{{}})}}).then((r)=>{{tools.clear();for(const [k,v] of next)tools.set(k,v);return r;}});
  }},
  mcpRequest:(method,params)=>new Promise((res,rej)=>{{const id=++mseq;mcpP.set(id,[res,rej]);if(!rawSend({{jsonrpc:'2.0',id,method,...(params!==undefined?{{params}}:{{}})}})){{mcpP.delete(id);rej(mkErr('E_CLOSED','Port closed'));}}}}),
  mcpNotify:(method,params)=>rawSend({{jsonrpc:'2.0',method,...(params!==undefined?{{params}}:{{}})}}),
  onTheme:(fn)=>sub(thSubs,fn),
  onSync:(fn)=>sub(sySubs,fn),
  onParams:(fn)=>sub(prSubs,fn),
  onAvailability:(fn)=>sub(avSubs,fn),
  onMessage:(fn)=>sub(msgSubs,fn),
  onMcp:(fn)=>sub(mcpSubs,fn),
}});
Object.defineProperty(win,'impFrame',{{value:bridge,configurable:false,enumerable:false,writable:false}});
const sendChord=(dir,chord)=>rawSend({{v:1,type:'frame.escape_focus',dir,chord,nonce:NONCE}});
win.addEventListener('keydown',(e)=>{{
  if(!e.isTrusted||e.isComposing||e.keyCode===229)return;
  if(e.key==='F6'&&!e.ctrlKey&&!e.metaKey&&!e.altKey){{e.preventDefault();e.stopImmediatePropagation();sendChord(e.shiftKey?'prev':'region',e.shiftKey?'Shift+F6':'F6');return;}}
  const k=typeof e.key==='string'?e.key.toLowerCase():'';
  if((IS_MAC?e.metaKey&&!e.ctrlKey:e.ctrlKey&&!e.metaKey)&&!e.altKey&&!e.shiftKey&&!e.getModifierState?.('AltGraph')&&k.length===1&&k>='1'&&k<='9'&&escChords.has('Mod+'+k)){{e.preventDefault();e.stopImmediatePropagation();sendChord('prev','Mod+'+k);return;}}
  if(!e.ctrlKey&&!e.metaKey&&!e.altKey)return;
  const ch=matchChord(e);
  if(ch&&ch!=='Escape'){{e.preventDefault();e.stopImmediatePropagation();sendChord('prev',ch);}}
}},true);
win.addEventListener('keydown',(e)=>{{
  if(e.isTrusted&&e.key==='Escape'&&!e.defaultPrevented&&!e.isComposing&&e.keyCode!==229&&!e.ctrlKey&&!e.metaKey&&!e.altKey&&!e.shiftKey){{sendChord('prev','Escape');}}
}},false);
win.addEventListener('error',(e)=>{{rawSend({{v:1,type:'frame.error',detail:String(e.message||'Script error').slice(0,256)}});}});
win.addEventListener('unhandledrejection',(e)=>{{rawSend({{v:1,type:'frame.error',detail:String(e.reason?.message??e.reason??'Unhandled rejection').slice(0,256)}});}});
win.addEventListener('load',()=>{{if(PROTO==='imp'&&!readySent&&!manualReady){{readySent=true;rawSend({{v:1,type:'frame.ready'}});}}}},{{once:true}});
try{{parentWin.postMessage({{v:1,type:'frame.hello',initNonce:NONCE}},ORIGIN);}}catch{{}}
}})();"#
    )
}

/// Inputs for rendering a nonced `<imp-frame>` sandbox HTML document.
pub struct FrameDocumentSpec<'a> {
    pub origin: &'a str,
    pub manifest: &'a AssetManifest,
    pub csp_nonce: &'a str,
    pub init_nonce: &'a str,
    pub protocol: FrameProtocol,
    pub title: &'a str,
    pub src_html: &'a str,
    pub src_module: Option<&'a str>,
    pub src_url: Option<&'a str>,
}

/// Renders the nonced `<imp-frame>` sandbox HTML document. Guest `src_html` is emitted inside
/// `<body>` with zero CSP nonces so unnonced `<script>`/`<style>` tags are blocked by HTTP CSP.
pub fn render_frame_document(spec: &FrameDocumentSpec<'_>) -> String {
    render_frame_document_with_base_path(spec, "")
}

fn render_frame_document_with_base_path(spec: &FrameDocumentSpec<'_>, base_path: &str) -> String {
    let asset_origin = format!("{}{base_path}", spec.origin);
    let theme_css =
        format!("{asset_origin}/assets/{}/ui/theme.css", spec.manifest.asset_manifest_hash);
    let importmap = build_frame_importmap_json(&asset_origin, spec.manifest);
    let bootstrap = render_bootstrap_js(spec.origin, spec.init_nonce, spec.protocol);
    let safe_title = escape_html(spec.title);
    let mut theme_links = format!("  <link rel=\"stylesheet\" href=\"{theme_css}\" crossorigin>\n");
    for extra_theme in [
        "ui/theme/themes/warm-paper.css",
        "ui/theme/themes/terminal.css",
        "ui/theme/themes/terminal-one-dark.css",
    ] {
        if spec.manifest.assets.contains_key(extra_theme) {
            theme_links.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{asset_origin}/assets/{}/{extra_theme}\" crossorigin>\n",
                spec.manifest.asset_manifest_hash
            ));
        }
    }
    let csp_nonce = spec.csp_nonce;
    let src_html = spec.src_html;
    let mut module_tags = String::new();
    if let Some(url) = spec.src_url {
        module_tags.push_str(&format!(
            "  <script type=\"module\" src=\"{}\" crossorigin></script>\n",
            escape_html(url)
        ));
    }
    if let Some(code) = spec.src_module {
        module_tags.push_str(&format!(
            "  <script type=\"module\" nonce=\"{csp_nonce}\">{}\n</script>\n",
            escape_inline_script(code)
        ));
    }
    let scrub = format!(
        "  <script nonce=\"{csp_nonce}\">{{for(const s of document.querySelectorAll('script')){{s.nonce='';s.removeAttribute('nonce');}}document.currentScript?.remove();}}</script>\n"
    );
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
  <title>{safe_title}</title>\n\
{theme_links}\
  <script type=\"importmap\" nonce=\"{csp_nonce}\">{importmap}</script>\n\
  <script nonce=\"{csp_nonce}\">{bootstrap}</script>\n\
{module_tags}\
{scrub}\
</head>\n\
<body>{src_html}</body>\n\
</html>\n"
    )
}

async fn handle_post_frame(
    State(s): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    Json(req): Json<FrameMintRequest>,
) -> Result<Response, ApiErr> {
    if let Some(site) = hdr(&headers, "sec-fetch-site") {
        if !site.trim().eq_ignore_ascii_case("same-origin") {
            return Err(ApiErr(StatusCode::FORBIDDEN, "cross-site frame mint rejected".into()));
        }
    }
    let trust_fwd = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let origin = resolve_request_origin_with(&headers, trust_fwd).map_err(ApiErr::bad)?;
    if let Some(hdr_origin) = hdr(&headers, header::ORIGIN.as_str()) {
        if !normalize_origin_header(hdr_origin).eq_ignore_ascii_case(&origin) {
            return Err(ApiErr(StatusCode::FORBIDDEN, "origin mismatch".into()));
        }
    }
    let principal = resolve_http_caller(&headers)?.principal;
    let protocol =
        FrameProtocol::resolve(req.protocol.as_deref(), req.src_url.as_deref()).map_err(ApiErr::bad)?;
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("Sandboxed frame");
    if title.len() > MAX_FRAME_TITLE_BYTES || title.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ApiErr::bad("invalid frame title"));
    }
    let src_html = req.src_html.unwrap_or_default();
    let src_module = req.src_module.filter(|m| !m.is_empty());
    let total = src_html.len().saturating_add(src_module.as_ref().map_or(0, String::len));
    if total > MAX_FRAME_SOURCE_BYTES {
        return Err(ApiErr(StatusCode::PAYLOAD_TOO_LARGE, "frame source exceeds 256 KiB".into()));
    }

    let overlay = UiAssetOverlay::from_config(&s.cfg);
    let manifest = blocking(move || {
        load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await?;

    let (src_url, cap_prefix) = match req.src_url.as_deref().map(str::trim).filter(|u| !u.is_empty())
    {
        Some(raw) => {
            let (u, p) =
                resolve_and_mint_src_url(&s, raw, &principal, &origin, &manifest).await?;
            (Some(u), p)
        }
        None => (None, None),
    };

    let cap = mint_hex128().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let init_nonce = mint_hex128().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let now = Instant::now();
    s.frames.insert(
        cap.clone(),
        PendingFrame {
            principal,
            origin,
            title: title.to_string(),
            protocol,
            init_nonce: init_nonce.clone(),
            src_html,
            src_module,
            src_url,
            cap_prefix,
            expires_at: now + FRAME_CAP_TTL,
        },
        now,
    );
    let url = format!("{}/api/frame/{cap}", s.cfg.base_path);
    let mut resp =
        json_ok(StatusCode::CREATED, FrameMintResponse { cap, url, init_nonce, protocol });
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn handle_get_frame(
    State(s): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    method: Method,
    headers: HeaderMap,
    Path(cap): Path<String>,
) -> Response {
    if method != Method::GET {
        return frame_err(StatusCode::METHOD_NOT_ALLOWED, "GET required");
    }
    if let Some(dest) = hdr(&headers, "sec-fetch-dest") {
        if !dest.trim().eq_ignore_ascii_case("iframe") {
            return frame_err(StatusCode::FORBIDDEN, "iframe destination required");
        }
    }
    if let Some(site) = hdr(&headers, "sec-fetch-site") {
        if !site.trim().eq_ignore_ascii_case("same-origin") {
            return frame_err(StatusCode::FORBIDDEN, "same-origin parent required");
        }
    }
    let trust_fwd = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let Ok(req_origin) = resolve_request_origin_with(&headers, trust_fwd) else {
        return frame_err(StatusCode::BAD_REQUEST, "invalid Host header");
    };
    let Some(entry) = s.frames.take(&cap, Instant::now()) else {
        return frame_err(StatusCode::NOT_FOUND, "frame capability not found or expired");
    };
    if entry.origin != req_origin {
        return frame_err(StatusCode::FORBIDDEN, "frame origin mismatch");
    }

    let overlay = UiAssetOverlay::from_config(&s.cfg);
    let Ok(Ok(manifest)) =
        tokio::task::spawn_blocking(move || load_asset_manifest_for_overlay(&overlay)).await
    else {
        return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "asset manifest unavailable");
    };
    let Ok(nonce) = CspNonce::generate() else {
        return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "nonce generation failed");
    };
    let nonce_str = nonce.to_string();
    let Ok(csp) = build_frame_csp_with_base_path(
        entry.protocol,
        &nonce_str,
        &entry.origin,
        &s.cfg.base_path,
        &manifest.asset_manifest_hash,
        entry.cap_prefix.as_deref(),
    ) else {
        return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "invalid frame CSP");
    };
    let Ok(csp_hdr) = HeaderValue::from_str(&csp) else {
        return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "invalid frame CSP header");
    };

    let html = render_frame_document_with_base_path(
        &FrameDocumentSpec {
            origin: &entry.origin,
            manifest: &manifest,
            csp_nonce: &nonce_str,
            init_nonce: &entry.init_nonce,
            protocol: entry.protocol,
            title: &entry.title,
            src_html: &entry.src_html,
            src_module: entry.src_module.as_deref(),
            src_url: entry.src_url.as_deref(),
        },
        &s.cfg.base_path,
    );
    let len = html.len();
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    resp
}

/// Returns `true` only when `rel_path` carries a 32-hex `<cap>` segment in
/// `/plugin-assets/<plugin>/<sha16>/<cap>/{*rest}` or `/user-assets/<sha16>/<cap>/{*rest}`,
/// leaving uncapped `/plugin-assets/<plugin>/<sha16>/*` and `/user-assets/<sha16>/*` behind
/// `auth_middleware`.
fn is_cap_scoped_asset_path(rel_path: &str) -> bool {
    if let Some(tail) = rel_path.strip_prefix("/plugin-assets/") {
        let mut parts = tail.splitn(4, '/');
        return matches!(
            (parts.next(), parts.next(), parts.next(), parts.next()),
            (Some(_), Some(_), Some(cap), Some(_)) if is_hex128(cap)
        );
    }
    if let Some(tail) = rel_path.strip_prefix("/user-assets/") {
        let mut parts = tail.splitn(3, '/');
        return matches!(
            (parts.next(), parts.next(), parts.next()),
            (Some(_), Some(cap), Some(_)) if is_hex128(cap)
        );
    }
    false
}

fn parse_cap_asset_path(rel_path: &str) -> Option<(FrameAssetScope, String, Vec<String>, &'static str)> {
    let (scope, cap, rel_segs) = if rel_path.starts_with("/plugin-assets/") {
        let segs = parse_strict_prefixed_path(rel_path, "/plugin-assets/")?;
        if segs.len() < 4 || !is_hex128(&segs[2]) {
            return None;
        }
        (
            FrameAssetScope::Plugin {
                plugin: segs[0].clone(),
                sha16: segs[1].clone(),
            },
            segs[2].clone(),
            segs[3..].to_vec(),
        )
    } else if rel_path.starts_with("/user-assets/") {
        let segs = parse_strict_prefixed_path(rel_path, "/user-assets/")?;
        if segs.len() < 3 || !is_hex128(&segs[1]) {
            return None;
        }
        (
            FrameAssetScope::User {
                sha16: segs[0].clone(),
            },
            segs[1].clone(),
            segs[2..].to_vec(),
        )
    } else {
        return None;
    };
    scope.validate().ok()?;
    let mime = strict_asset_mime(rel_segs.last()?.as_str())?;
    Some((scope, cap, rel_segs, mime))
}

fn stamp_cap_asset_headers(h: &mut HeaderMap) {
    stamp_public_cors_headers(h);
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SANDBOX_ASSET_CSP),
    );
}

/// Dispatches `GET | HEAD | OPTIONS` for `/plugin-assets/<plugin>/<sha16>/<cap>/{*rest}` and
/// `/user-assets/<sha16>/<cap>/{*rest}` outside `auth_middleware` without letting `matchit`
/// shadow authenticated `/plugin-assets/<plugin>/<sha16>/*` paths (e.g. `.../ui/dist/entry.js`).
pub(crate) async fn cap_asset_middleware(
    State(s): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let rel_path = match req.extensions().get::<OriginalUri>() {
        Some(OriginalUri(u)) => match strip_base_path(u.path(), &s.cfg.base_path) {
            Some(p) => p.to_string(),
            None => return next.run(req).await,
        },
        None => req.uri().path().to_string(),
    };
    if !is_cap_scoped_asset_path(&rel_path) {
        return next.run(req).await;
    }
    let trust_fwd = req
        .extensions()
        .get::<TrustedProxy>()
        .is_some_and(|tp| tp.0);
    serve_cap_asset(&s, req.method(), req.headers(), trust_fwd, &rel_path).await
}

async fn serve_cap_asset(
    s: &AppState,
    method: &Method,
    headers: &HeaderMap,
    trust_fwd: bool,
    rel_path: &str,
) -> Response {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return frame_err(StatusCode::METHOD_NOT_ALLOWED, "GET, HEAD, or OPTIONS required");
    }
    let Some((scope, cap, rel_segs, mime)) = parse_cap_asset_path(rel_path) else {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    };
    let Ok(req_origin) = resolve_request_origin_with(headers, trust_fwd) else {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    };
    if let Some(hdr_origin) = hdr(headers, header::ORIGIN.as_str()) {
        let trimmed = hdr_origin.trim();
        if trimmed != "null" && !normalize_origin_header(trimmed).eq_ignore_ascii_case(&req_origin)
        {
            return frame_err(StatusCode::NOT_FOUND, "not found");
        }
    }
    if !s.frames.verify_asset_cap(&cap, &req_origin, &scope) {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    }
    let Ok(asset) = lookup_scoped_asset(s, &scope, rel_segs).await else {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    };
    if !s.frames.verify_asset_cap(&cap, &req_origin, &scope) {
        return frame_err(StatusCode::NOT_FOUND, "not found");
    }
    if *method == Method::OPTIONS {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NO_CONTENT;
        let h = resp.headers_mut();
        stamp_cap_asset_headers(h);
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
            HeaderValue::from_static("600"),
        );
        return resp;
    }
    let mut resp = build_cached_asset_response(method, headers, mime, IMMUTABLE_PRIVATE_CC, asset);
    stamp_cap_asset_headers(resp.headers_mut());
    resp
}

fn frame_err(status: StatusCode, msg: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        msg,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset_pack::embedded_asset_manifest;

    #[test]
    fn frame_csp_profiles_enforce_blob_free_opaque_sandbox() {
        let origin = "http://127.0.0.1:7700";
        let sha16 = "0123456789abcdef";
        let nonce = "AAAAAAAAAAAAAAAAAAAAAA==";

        let imp = build_frame_csp(FrameProtocol::Imp, nonce, origin, sha16, None).unwrap();
        assert!(imp.contains("default-src 'none'"));
        assert!(imp.contains(&format!(
            "script-src 'nonce-{nonce}' {origin}/assets/{sha16}/ui/;"
        )));
        assert!(imp.contains(&format!(
            "style-src 'nonce-{nonce}' {origin}/assets/{sha16}/ui/;"
        )));
        assert!(imp.contains("connect-src 'none'"));
        assert!(imp.contains("worker-src 'none'"));
        assert!(imp.contains("frame-src 'none'"));
        assert!(imp.contains("object-src 'none'"));
        assert!(imp.contains("form-action 'none'"));
        assert!(imp.contains("base-uri 'none'"));
        assert!(imp.contains(&format!("frame-ancestors {origin}")));
        assert!(!imp.contains("blob:"));
        assert!(!imp.contains("unsafe-inline"));
        assert!(!imp.contains("unsafe-eval"));

        let mcp = build_frame_csp(FrameProtocol::McpApps, nonce, origin, sha16, None).unwrap();
        assert!(mcp.contains("style-src-attr 'unsafe-inline'"));
        assert!(mcp.contains(&format!(
            "style-src-elem 'nonce-{nonce}' {origin}/assets/{sha16}/ui/;"
        )));
        assert!(mcp.contains(&format!(
            "script-src 'nonce-{nonce}' {origin}/assets/{sha16}/ui/;"
        )));
        assert!(!mcp.contains("blob:"));
        assert!(!mcp.contains("unsafe-eval"));

        let cap = "a".repeat(32);
        let pfx = format!("/plugin-assets/demo/{sha16}/{cap}/");
        let scoped =
            build_frame_csp(FrameProtocol::Imp, nonce, origin, sha16, Some(&pfx)).unwrap();
        assert!(scoped.contains(&format!("{origin}{pfx}")));
        assert!(build_frame_csp(
            FrameProtocol::Imp,
            nonce,
            origin,
            sha16,
            Some("/plugin-assets/demo/bad/cap/")
        )
        .is_err());
    }

    #[test]
    fn frame_protocol_auto_detects_mcp_apps_for_ui_scheme() {
        assert_eq!(FrameProtocol::resolve(None, None).unwrap(), FrameProtocol::Imp);
        assert_eq!(
            FrameProtocol::resolve(None, Some("ui://server/widget")).unwrap(),
            FrameProtocol::McpApps
        );
        assert_eq!(
            FrameProtocol::resolve(Some("imp"), Some("ui://server/widget")).unwrap(),
            FrameProtocol::Imp
        );
        assert!(FrameProtocol::resolve(Some("other"), None).is_err());
    }

    #[test]
    fn frame_registry_is_single_use_and_importmap_omits_store_transport() {
        let reg = FrameRegistry::default();
        let cap = "b".repeat(32);
        let now = Instant::now();
        reg.insert(
            cap.clone(),
            PendingFrame {
                principal: "human:alice".into(),
                origin: "http://127.0.0.1:7700".into(),
                title: "Test".into(),
                protocol: FrameProtocol::Imp,
                init_nonce: "c".repeat(32),
                src_html: "<p>ok</p>".into(),
                src_module: Some("const x = '</SCRIPT>';".into()),
                src_url: None,
                cap_prefix: None,
                expires_at: now + FRAME_CAP_TTL,
            },
            now,
        );
        assert!(reg.take(&cap, now).is_some());
        assert!(reg.take(&cap, now).is_none());

        let m = embedded_asset_manifest();
        let html = render_frame_document(&FrameDocumentSpec {
            origin: "http://127.0.0.1:7700",
            manifest: m,
            csp_nonce: "AAAAAAAAAAAAAAAAAAAAAA==",
            init_nonce: &"c".repeat(32),
            protocol: FrameProtocol::Imp,
            title: "Demo <frame>",
            src_html: "*/ window.__n = document.querySelector('script[type=module]').nonce; // --></script>",
            src_module: Some("const s = '</script>'; const t = \"<!--<script>\"; /*"),
            src_url: None,
        });
        assert!(!html.contains("transports/store.js"));
        assert!(!html.contains("transports/sse_worker.js"));
        assert!(!html.contains("core/host/"));
        assert!(html.contains("transports/frame.js"));
        assert!(html.contains("<\\/script>"));
        assert!(html.contains("<\\!--<script>"));
        let head = html.split("</head>").next().unwrap();
        assert!(!head.contains("<!--"), "raw HTML comment opener leaked inside nonced <script>");
        assert!(html.contains("ev.stopImmediatePropagation()"));
        assert!(html.contains("ev.origin!==ORIGIN"));
        assert!(html.contains("Demo &lt;frame&gt;"));
        assert!(html.contains("html,body{margin:0;"));
        assert!(html.contains("overscroll-behavior-x:contain;touch-action:pan-x pan-y"));
        assert!(html.contains("-webkit-overflow-scrolling:touch"));
        assert!(html.contains(":has(>table)"));
        assert!(html.contains("BASE_CSS+':root{color-scheme:'"));

        let imap = build_frame_importmap_json("http://127.0.0.1:7700", m);
        assert!(!imap.contains('<'));
        let parsed_imap: serde_json::Value = serde_json::from_str(&imap).unwrap();
        let imports = parsed_imap["imports"].as_object().expect("imports object");
        let expected_host_and_sw = [
            "ui/core/host/client.js",
            "ui/core/host/platform.js",
            "ui/core/host/sse_worker.js",
            "ui/core/host/store.js",
            "ui/core/host/sw.js",
            "ui/core/host/webmcp_server.js",
            "ui/core/sw.js",
        ];
        for excluded in expected_host_and_sw {
            assert!(m.assets.contains_key(excluded), "manifest must pack {excluded}");
            assert!(is_frame_excluded_core_asset(excluded), "{excluded} must be frame-excluded");
            assert!(!imap.contains(excluded), "{excluded} leaked into frame importmap: {imap}");
            let src_url = format!("/assets/{}/{excluded}", m.asset_manifest_hash);
            assert!(
                parse_frame_src_url(&src_url, "http://127.0.0.1:7700", "", m).is_err(),
                "frame srcUrl must reject excluded core module {excluded}"
            );
        }
        for legacy_spec in [
            "@imp/core/client",
            "@imp/core/client.js",
            "@imp/core/platform",
            "@imp/core/platform.js",
            "@imp/core/sw",
            "@imp/core/sw.js",
            "@imp/core/transports/store",
            "@imp/core/transports/store.js",
            "@imp/core/transports/sse_worker",
            "@imp/core/transports/sse_worker.js",
            "@imp/core/webmcp/server",
            "@imp/core/webmcp/server.js",
            "@imp/core/host/client",
            "@imp/core/host/platform",
            "@imp/core/host/store",
            "@imp/core/host/sse_worker",
            "@imp/core/host/sw",
            "@imp/core/host/webmcp_server",
        ] {
            assert!(!imports.contains_key(legacy_spec), "{legacy_spec} leaked into frame importmap");
        }
        assert!(imports.contains_key("@imp/core/transport"));
        assert!(imports.contains_key("@imp/core/transports/frame"));
        assert!(imports.contains_key("@imp/core/reactive"));
        assert!(!is_frame_excluded_core_asset("ui/core/reactive.js"));
        assert!(!is_frame_excluded_core_asset("ui/core/transports/frame.js"));
        assert!(!is_frame_excluded_core_asset("ui/core/webmcp/registry.js"));
        // Synthetic future host/worker modules are excluded purely by path with zero denylist edits.
        let mut synth = m.clone();
        let sample_entry = m.assets["ui/core/reactive.js"].clone();
        for future_excluded in [
            "ui/core/host/future_secret.js",
            "ui/core/host/nested/bridge.mjs",
            "ui/core/cache.sw.js",
            "ui/core/sync.worker.js",
            "ui/core/relay.host.js",
        ] {
            synth.assets.insert(future_excluded.to_string(), sample_entry.clone());
        }
        synth.assets.insert("ui/core/future_safe.js".to_string(), sample_entry);
        let synth_imap = build_frame_importmap_json("http://127.0.0.1:7700", &synth);
        assert!(synth_imap.contains("ui/core/future_safe.js"));
        for future_excluded in [
            "ui/core/host/future_secret.js",
            "ui/core/host/nested/bridge.mjs",
            "ui/core/cache.sw.js",
            "ui/core/sync.worker.js",
            "ui/core/relay.host.js",
        ] {
            assert!(
                !synth_imap.contains(future_excluded),
                "synthetic {future_excluded} leaked into frame importmap: {synth_imap}"
            );
            let src_url = format!("/assets/{}/{future_excluded}", synth.asset_manifest_hash);
            assert!(
                parse_frame_src_url(&src_url, "http://127.0.0.1:7700", "", &synth).is_err(),
                "frame srcUrl must reject synthetic {future_excluded}"
            );
        }

        // Tombstone compaction keeps `order` bounded under heavy mint+take churn with live entries.
        let live = format!("{:032x}", u128::MAX);
        reg.insert(
            live.clone(),
            PendingFrame {
                principal: "human:alice".into(),
                origin: "http://127.0.0.1:7700".into(),
                title: "Live".into(),
                protocol: FrameProtocol::Imp,
                init_nonce: "c".repeat(32),
                src_html: String::new(),
                src_module: None,
                src_url: None,
                cap_prefix: None,
                expires_at: now + FRAME_CAP_TTL,
            },
            now,
        );
        for i in 0..(MAX_PENDING_CAPS * 3) {
            let k = format!("{i:032x}");
            reg.insert(
                k.clone(),
                PendingFrame {
                    principal: "human:alice".into(),
                    origin: "http://127.0.0.1:7700".into(),
                    title: "T".into(),
                    protocol: FrameProtocol::Imp,
                    init_nonce: "d".repeat(32),
                    src_html: String::new(),
                    src_module: None,
                    src_url: None,
                    cap_prefix: None,
                    expires_at: now + FRAME_CAP_TTL,
                },
                now,
            );
            assert!(reg.take(&k, now).is_some());
        }
        let inner = lock_or_recover(&reg.inner);
        assert_eq!(inner.entries.len(), 1);
        assert!(inner.entries.contains_key(&live));
        assert!(inner.order.len() <= MAX_PENDING_CAPS * 2);
    }

    #[test]
    fn origin_cap_prefix_and_src_url_reject_injection_default_ports_and_edge_cases() {
        for bad_prefix in ["", "/", "//", "///", "plugin-assets/", "/plugin-assets/", "/user-assets/"] {
            assert!(validate_cap_prefix(bad_prefix).is_err(), "expected Err for {bad_prefix:?}");
            assert!(
                build_frame_csp(
                    FrameProtocol::Imp,
                    "AAAAAAAAAAAAAAAAAAAAAA==",
                    "http://127.0.0.1:8080",
                    "0123456789abcdef",
                    Some(bad_prefix),
                )
                .is_err(),
                "expected CSP Err for {bad_prefix:?}"
            );
        }

        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8080"));
        assert_eq!(resolve_request_origin(&h).unwrap(), "http://127.0.0.1:8080");

        let mut h80 = HeaderMap::new();
        h80.insert(header::HOST, HeaderValue::from_static("Example.COM:80"));
        assert_eq!(resolve_request_origin(&h80).unwrap(), "http://example.com");

        let mut h443 = HeaderMap::new();
        h443.insert(header::HOST, HeaderValue::from_static("internal:7700"));
        h443.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        h443.insert("x-forwarded-host", HeaderValue::from_static("App.Example.com:443, proxy:8080"));
        // Ignored when trust_forwarded is false; honored (and :443 stripped) when true.
        assert_eq!(resolve_request_origin_with(&h443, false).unwrap(), "http://internal:7700");
        assert_eq!(resolve_request_origin_with(&h443, true).unwrap(), "https://app.example.com");

        let mut bad = HeaderMap::new();
        bad.insert(header::HOST, HeaderValue::from_static("evil.com; script-src *"));
        assert!(resolve_request_origin(&bad).is_err());

        let m = embedded_asset_manifest();
        for bad_url in [
            "blob:http://127.0.0.1:8080/123",
            "data:text/javascript,alert(1)",
            "javascript:alert(1)",
            "https://evil.example/mod.js",
            "ui://unmapped/widget",
            "/plugin-assets/demo/badsha/entry.js",
            "/plugin-assets/demo/0123456789abcdef/style.css",
            "/plugin-assets/demo/0123456789abcdef/../secret.js",
            "/plugin-assets/demo/0123456789abcdef/.hidden.js",
            "/user-assets/badsha/widgets/entry.mjs",
            "/user-assets/0123456789abcdef/widgets/..%2fsecret.js",
            "/user-assets/0123456789abcdef/widgets/data.json",
            &format!("/assets/{}/ui/core/transports/store.js", m.asset_manifest_hash),
            &format!("/assets/{}/ui/core/host/store.js", m.asset_manifest_hash),
            &format!("/assets/{}/ui/core/host/client.js", m.asset_manifest_hash),
            &format!("/assets/{}/ui/core/sw.js", m.asset_manifest_hash),
        ] {
            assert!(
                parse_frame_src_url(bad_url, "http://127.0.0.1:8080", "", m).is_err(),
                "expected rejection for {bad_url}"
            );
        }
        assert_eq!(
            parse_frame_src_url(
                "/imp/plugin-assets/demo/0123456789abcdef/ui/dist/entry.mjs",
                "http://127.0.0.1:8080",
                "/imp",
                m,
            )
            .unwrap(),
            ParsedFrameSrcUrl::Scoped {
                scope: FrameAssetScope::Plugin {
                    plugin: "demo".into(),
                    sha16: "0123456789abcdef".into(),
                },
                existing_cap: None,
                rel: "ui/dist/entry.mjs".into(),
            }
        );
        let cap = "e".repeat(32);
        assert_eq!(
            parse_frame_src_url(
                &format!("/user-assets/0123456789abcdef/{cap}/widgets/card.mjs"),
                "http://127.0.0.1:8080",
                "",
                m,
            )
            .unwrap(),
            ParsedFrameSrcUrl::Scoped {
                scope: FrameAssetScope::User {
                    sha16: "0123456789abcdef".into(),
                },
                existing_cap: Some(cap),
                rel: "widgets/card.mjs".into(),
            }
        );
    }

    fn hdr_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
        raw_headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    #[tokio::test]
    async fn frame_http_routes_enforce_auth_csrf_csp_single_use_fetch_metadata_and_proxy() {
        use agent_test_common::http::raw_http;

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::ServerConfig::new(dir.path().join("frame_http.db"));
        cfg.port = 0;
        cfg.auth_token = Some("frame-test-secret".into());
        let srv = crate::start_server(cfg).await.unwrap();
        let addr = srv.addr();
        let origin = format!("http://{addr}");
        let auth = ("Authorization", "Bearer frame-test-secret");
        let ctype = ("Content-Type", "application/json");
        let body = r#"{"title":"Frame <1>","protocol":"imp","srcHtml":"<p>hi</p>","srcModule":"const k = '<!--<script></SCRIPT>';"}"#;

        // 1. Unauthenticated POST /api/frame -> 401.
        let unauth = raw_http(addr, "POST", "/api/frame", &[ctype], Some(body)).await;
        assert_eq!(unauth.status, 401, "expected 401, got {}", unauth.body());

        // 2. Cross-site Sec-Fetch-Site and mismatched Origin -> 403.
        let xsite = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[auth, ctype, ("Sec-Fetch-Site", "cross-site")],
            Some(body),
        )
        .await;
        assert_eq!(xsite.status, 403);
        for bad_origin in ["https://evil.example", "http://127.0.0.1:1"] {
            let bad_o = raw_http(
                addr,
                "POST",
                "/api/frame",
                &[auth, ctype, ("Origin", bad_origin)],
                Some(body),
            )
            .await;
            assert_eq!(bad_o.status, 403, "expected 403 for Origin {bad_origin}");
        }

        // 3. Authenticated same-origin POST /api/frame -> 201 + single-use cap.
        let minted = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[auth, ctype, ("Origin", &origin), ("Sec-Fetch-Site", "same-origin")],
            Some(body),
        )
        .await;
        assert_eq!(minted.status, 201, "mint failed: {}", minted.body());
        assert_eq!(hdr_val(&minted.headers, "cache-control"), Some("no-store"));
        let mj: serde_json::Value = serde_json::from_str(minted.body()).unwrap();
        let cap = mj["cap"].as_str().unwrap();
        let url = mj["url"].as_str().unwrap();
        let init_nonce = mj["initNonce"].as_str().unwrap();
        assert!(is_hex128(cap) && is_hex128(init_nonce));
        assert_eq!(url, format!("/api/frame/{cap}"));

        // 4. HEAD -> 405, Sec-Fetch-Dest: document -> 403, Sec-Fetch-Site: cross-site -> 403 (all non-consuming).
        let head_res = raw_http(addr, "HEAD", url, &[], None).await;
        assert_eq!(head_res.status, 405);
        let doc_res = raw_http(addr, "GET", url, &[("Sec-Fetch-Dest", "document")], None).await;
        assert_eq!(doc_res.status, 403);
        let xget = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "cross-site")],
            None,
        )
        .await;
        assert_eq!(xget.status, 403);

        // 5. Unauthenticated iframe GET /api/frame/{cap} -> 200 with exact security headers; second GET -> 404.
        let ok = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")],
            None,
        )
        .await;
        assert_eq!(ok.status, 200);
        assert_eq!(hdr_val(&ok.headers, "cache-control"), Some("no-store"));
        assert_eq!(hdr_val(&ok.headers, "referrer-policy"), Some("no-referrer"));
        assert_eq!(hdr_val(&ok.headers, "x-content-type-options"), Some("nosniff"));
        assert_eq!(hdr_val(&ok.headers, "permissions-policy"), Some(PERMISSIONS_POLICY));
        let csp = hdr_val(&ok.headers, "content-security-policy").expect("CSP header");
        assert!(csp.starts_with("default-src 'none'; script-src 'nonce-"), "csp={csp}");
        assert!(csp.contains("connect-src 'none'") && csp.contains("sandbox allow-scripts"));
        assert!(csp.contains(&format!("frame-ancestors {origin}")), "csp={csp}");
        assert!(!csp.contains("blob:") && !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"));
        assert!(ok.body().contains("<\\!--<script><\\/SCRIPT>"));
        assert!(ok.body().contains("ev.stopImmediatePropagation()"));

        let replay = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")],
            None,
        )
        .await;
        assert_eq!(replay.status, 404);

        // 6. mcp-apps profile carries style-src-elem nonce + style-src-attr 'unsafe-inline'.
        let mcp_mint = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[auth, ctype, ("Origin", &origin), ("Sec-Fetch-Site", "same-origin")],
            Some(r#"{"protocol":"mcp-apps","srcHtml":"<div style=\"color:red\">ok</div>"}"#),
        )
        .await;
        assert_eq!(mcp_mint.status, 201);
        let mcp_url = serde_json::from_str::<serde_json::Value>(mcp_mint.body()).unwrap()["url"]
            .as_str()
            .unwrap()
            .to_string();
        let mcp_get = raw_http(addr, "GET", &mcp_url, &[("Sec-Fetch-Dest", "iframe")], None).await;
        assert_eq!(mcp_get.status, 200);
        let mcp_csp = hdr_val(&mcp_get.headers, "content-security-policy").unwrap();
        assert!(mcp_csp.contains("style-src-elem 'nonce-"));
        assert!(mcp_csp.contains("style-src-attr 'unsafe-inline'"));
        assert!(!mcp_csp.contains("blob:") && !mcp_csp.contains("unsafe-eval"));
        srv.shutdown().await;

        // 7. Reverse-proxy with trusted_proxies honors X-Forwarded-Host/Proto + strips default :443.
        let mut rcfg = crate::ServerConfig::new(dir.path().join("frame_proxy.db"));
        rcfg.port = 0;
        rcfg.allow_remote = true;
        rcfg.auth_token = Some("proxy-secret".into());
        rcfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        let rsrv = crate::start_server(rcfg).await.unwrap();
        let raddr = rsrv.addr();
        let proxy_hdrs = [
            ("Authorization", "Bearer proxy-secret"),
            ctype,
            ("Host", "127.0.0.1:7700"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "frame.example.com:443"),
            ("Origin", "https://frame.example.com"),
            ("Sec-Fetch-Site", "same-origin"),
        ];
        let pm = raw_http(raddr, "POST", "/api/frame", &proxy_hdrs, Some(r#"{"srcHtml":"<p>p</p>"}"#)).await;
        assert_eq!(pm.status, 201, "proxy mint failed: {}", pm.body());
        let purl = serde_json::from_str::<serde_json::Value>(pm.body()).unwrap()["url"]
            .as_str()
            .unwrap()
            .to_string();
        let pg = raw_http(
            raddr,
            "GET",
            &purl,
            &[
                ("Host", "127.0.0.1:7700"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "frame.example.com:443"),
                ("Sec-Fetch-Dest", "iframe"),
                ("Sec-Fetch-Site", "same-origin"),
            ],
            None,
        )
        .await;
        assert_eq!(pg.status, 200);
        let pcsp = hdr_val(&pg.headers, "content-security-policy").unwrap();
        assert!(pcsp.contains("frame-ancestors https://frame.example.com"), "pcsp={pcsp}");
        assert!(!pcsp.contains(":443"));
        rsrv.shutdown().await;
    }

    #[test]
    fn frame_registry_asset_caps_enforce_scope_origin_ttl_lru_and_principal_revocation() {
        let reg = FrameRegistry::default();
        let now = Instant::now();
        let origin = "http://127.0.0.1:7700";
        let scope_a = FrameAssetScope::Plugin {
            plugin: "alpha".into(),
            sha16: "0123456789abcdef".into(),
        };
        let scope_b = FrameAssetScope::Plugin {
            plugin: "beta".into(),
            sha16: "0123456789abcdef".into(),
        };
        let scope_u = FrameAssetScope::User {
            sha16: "fedcba9876543210".into(),
        };

        assert!(reg.mint_asset_cap("", origin, scope_a.clone()).is_err());
        assert!(reg.mint_asset_cap("human:alice", "", scope_a.clone()).is_err());
        assert!(reg
            .mint_asset_cap("human:alice", origin, FrameAssetScope::User { sha16: "bad".into() })
            .is_err());

        // TTL expiry + scope/origin/principal binding.
        let cap_ttl = format!("{:032x}", 1u128);
        reg.insert_asset_at(
            cap_ttl.clone(),
            FrameAssetCap {
                principal: "human:alice".into(),
                origin: origin.into(),
                scope: scope_a.clone(),
                expires_at: now + Duration::from_secs(10),
                last_seq: 0,
            },
            now,
        );
        assert!(reg.verify_asset_cap_at(&cap_ttl, Some("human:alice"), origin, &scope_a, now));
        assert!(!reg.verify_asset_cap_at(&cap_ttl, Some("human:bob"), origin, &scope_a, now));
        assert!(!reg.verify_asset_cap_at(&cap_ttl, None, "http://127.0.0.1:7701", &scope_a, now));
        assert!(!reg.verify_asset_cap_at(&cap_ttl, None, origin, &scope_b, now));
        assert!(!reg.verify_asset_cap_at(&cap_ttl, None, origin, &scope_u, now));
        assert!(!reg.verify_asset_cap_at(
            &cap_ttl,
            None,
            origin,
            &scope_a,
            now + Duration::from_secs(10)
        ));
        {
            let inner = lock_or_recover(&reg.inner);
            assert!(inner.assets.is_empty() && inner.asset_lru.is_empty() && inner.asset_expiry.is_empty());
        }

        // LRU eviction: touching entry 0 keeps it alive and evicts entry 1 on overflow.
        for i in 0..MAX_ASSET_CAPS {
            reg.insert_asset_at(
                format!("{i:032x}"),
                FrameAssetCap {
                    principal: if i % 2 == 0 { "human:alice" } else { "human:bob" }.into(),
                    origin: origin.into(),
                    scope: scope_a.clone(),
                    expires_at: now + FRAME_ASSET_CAP_TTL,
                    last_seq: 0,
                },
                now,
            );
        }
        let k0 = format!("{:032x}", 0u128);
        let k1 = format!("{:032x}", 1u128);
        let k_new = format!("{:032x}", MAX_ASSET_CAPS);
        assert!(reg.verify_asset_cap_at(&k0, None, origin, &scope_a, now + Duration::from_secs(1)));
        reg.insert_asset_at(
            k_new.clone(),
            FrameAssetCap {
                principal: "human:bob".into(),
                origin: origin.into(),
                scope: scope_u.clone(),
                expires_at: now + FRAME_ASSET_CAP_TTL,
                last_seq: 0,
            },
            now + Duration::from_secs(2),
        );
        assert!(reg.verify_asset_cap_at(&k0, None, origin, &scope_a, now + Duration::from_secs(2)));
        assert!(!reg.verify_asset_cap_at(&k1, None, origin, &scope_a, now + Duration::from_secs(2)));
        assert!(reg.verify_asset_cap_at(&k_new, None, origin, &scope_u, now + Duration::from_secs(2)));

        // revoke_principal removes only that principal's pending docs + asset caps.
        let doc_a = "a".repeat(32);
        let doc_b = "b".repeat(32);
        for (k, p) in [(&doc_a, "human:alice"), (&doc_b, "human:bob")] {
            reg.insert(
                k.clone(),
                PendingFrame {
                    principal: p.into(),
                    origin: origin.into(),
                    title: "T".into(),
                    protocol: FrameProtocol::Imp,
                    init_nonce: "c".repeat(32),
                    src_html: String::new(),
                    src_module: None,
                    src_url: None,
                    cap_prefix: None,
                    expires_at: now + FRAME_CAP_TTL,
                },
                now,
            );
        }
        let removed = reg.revoke_principal("human:alice");
        assert_eq!(removed, MAX_ASSET_CAPS / 2 + 1);
        assert!(reg.take(&doc_a, now).is_none());
        assert!(reg.take(&doc_b, now).is_some());
        assert!(!reg.verify_asset_cap_at(&k0, None, origin, &scope_a, now + Duration::from_secs(2)));
        assert!(reg.verify_asset_cap_at(&k_new, None, origin, &scope_u, now + Duration::from_secs(2)));
        let inner = lock_or_recover(&reg.inner);
        assert_eq!(inner.assets.len(), MAX_ASSET_CAPS / 2);
        assert_eq!(inner.asset_lru.len(), inner.assets.len());
        assert_eq!(inner.asset_expiry.len(), inner.assets.len());
    }

    fn extract_module_src(html: &str) -> String {
        let marker = "<script type=\"module\" src=\"";
        let start = html.find(marker).expect("module src tag") + marker.len();
        let end = html[start..].find('"').expect("closing quote") + start;
        html[start..end].to_string()
    }

    #[tokio::test]
    async fn frame_cap_scoped_plugin_and_user_assets_enforce_cors_corp_confinement_and_base_path() {
        use crate::asset_pack::{compute_plugin_assets_hash, compute_user_assets_hash};
        use agent_test_common::http::raw_http;

        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("leak.js"), b"export const LEAK = 1;\n").unwrap();

        for name in ["alpha", "beta"] {
            let dist = plugins_root.join(format!("{name}/ui/dist"));
            std::fs::create_dir_all(&dist).unwrap();
            std::fs::write(
                plugins_root.join(format!("{name}/plugin.toml")),
                format!("name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"{name}\"\n"),
            )
            .unwrap();
            std::fs::write(dist.join("entry.js"), format!("import {{ V }} from './dep.js'; export const P = '{name}:' + V;\n")).unwrap();
            std::fs::write(dist.join("entry.mjs"), format!("import {{ V }} from './dep.js'; export const M = '{name}:' + V;\n")).unwrap();
            std::fs::write(dist.join("dep.js"), b"export const V = 7;\n").unwrap();
            std::fs::write(dist.join("style.css"), b".box { color: rgb(1, 2, 3); }\n").unwrap();
            std::fs::write(dist.join(".hidden.js"), b"export const H = 1;\n").unwrap();
            std::fs::write(dist.join("notes.txt"), b"nope\n").unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                outside.join("leak.js"),
                plugins_root.join("alpha/ui/dist/sym.js"),
            )
            .unwrap();
        }
        let alpha_sha = compute_plugin_assets_hash(&plugins_root.join("alpha")).unwrap();
        let beta_sha = compute_plugin_assets_hash(&plugins_root.join("beta")).unwrap();

        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[plugins.alpha]\nallow = [\"widgets\"]\n[plugins.beta]\nallow = [\"widgets\"]\n",
        )
        .unwrap();
        let ui_dir = ui_assets_dir_for_config(Some(&cfg_path)).unwrap();
        let widgets_dir = ui_dir.join("widgets");
        std::fs::create_dir_all(&widgets_dir).unwrap();
        std::fs::write(widgets_dir.join("card.mjs"), b"import { U } from './dep.js'; export const C = U;\n").unwrap();
        std::fs::write(widgets_dir.join("dep.js"), b"export const U = 9;\n").unwrap();
        std::fs::write(widgets_dir.join("card.css"), b".card { color: rgb(4, 5, 6); }\n").unwrap();
        std::fs::write(widgets_dir.join(".secret.js"), b"export const S = 1;\n").unwrap();
        std::fs::write(widgets_dir.join("readme.txt"), b"nope\n").unwrap();
        std::fs::write(ui_dir.join("outside_subdir.js"), b"export const X = 1;\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("leak.js"), widgets_dir.join("sym.js")).unwrap();
            std::os::unix::fs::symlink(&outside, widgets_dir.join("symdir")).unwrap();
        }
        let user_sha = compute_user_assets_hash(&ui_dir).unwrap();

        for (idx, base_path) in ["", "/imp"].into_iter().enumerate() {
            let mut cfg = crate::ServerConfig::new(dir.path().join(format!("cap_{idx}.db")));
            cfg.port = 0;
            cfg.auth_token = Some("cap-secret".into());
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![plugins_root.join("alpha"), plugins_root.join("beta")];
            cfg.base_path = base_path.into();
            let srv = crate::start_server(cfg).await.unwrap();
            let addr = srv.addr();
            let origin = format!("http://{addr}");
            let auth = ("Authorization", "Bearer cap-secret");
            let ctype = ("Content-Type", "application/json");
            let mint_path = format!("{base_path}/api/frame");
            let alice_hdrs = [
                auth,
                ctype,
                ("Origin", origin.as_str()),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-Impromptu-Principal", "human:alice"),
            ];

            // Uncapped /plugin-assets stays 401 unauth and CORP: same-origin (no ACAO) when authed.
            let uncapped = format!("{base_path}/plugin-assets/alpha/{alpha_sha}/ui/dist/entry.js");
            assert_eq!(raw_http(addr, "GET", &uncapped, &[], None).await.status, 401);
            let authed = raw_http(addr, "GET", &uncapped, &[auth], None).await;
            assert_eq!(authed.status, 200);
            assert_eq!(hdr_val(&authed.headers, "cross-origin-resource-policy"), Some("same-origin"));
            assert_eq!(hdr_val(&authed.headers, "access-control-allow-origin"), None);

            // Missing asset, forged existing cap, and reserved 'store' principal rejected on mint.
            let missing_body = format!(r#"{{"srcUrl":"/plugin-assets/alpha/{alpha_sha}/ui/dist/missing.js"}}"#);
            assert_eq!(raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(&missing_body)).await.status, 400);
            let forged = "f".repeat(32);
            let forged_body = format!(r#"{{"srcUrl":"/plugin-assets/alpha/{alpha_sha}/{forged}/ui/dist/entry.js"}}"#);
            assert_eq!(raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(&forged_body)).await.status, 400);
            let store_hdrs = [
                auth,
                ctype,
                ("Origin", origin.as_str()),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-Impromptu-Principal", "store"),
            ];
            assert_eq!(raw_http(addr, "POST", &mint_path, &store_hdrs, Some(r#"{"srcHtml":"<p>x</p>"}"#)).await.status, 403);

            // Mint plugin .js frame (and verify .mjs + sibling dep.js + CSS under same cap).
            let p_body = format!(r#"{{"srcUrl":"{base_path}/plugin-assets/alpha/{alpha_sha}/ui/dist/entry.mjs"}}"#);
            let pm = raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(&p_body)).await;
            assert_eq!(pm.status, 201, "plugin mint: {}", pm.body());
            let p_doc_url = serde_json::from_str::<serde_json::Value>(pm.body()).unwrap()["url"].as_str().unwrap().to_string();
            let p_doc = raw_http(addr, "GET", &p_doc_url, &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")], None).await;
            assert_eq!(p_doc.status, 200);
            assert_eq!(raw_http(addr, "GET", &p_doc_url, &[("Sec-Fetch-Dest", "iframe")], None).await.status, 404);
            let p_src = extract_module_src(p_doc.body());
            let p_prefix = p_src.strip_suffix("ui/dist/entry.mjs").unwrap().to_string();
            let p_cap = p_prefix
                .strip_prefix(&format!("{origin}{base_path}/plugin-assets/alpha/{alpha_sha}/"))
                .unwrap()
                .trim_end_matches('/')
                .to_string();
            assert!(is_hex128(&p_cap));
            let p_csp = hdr_val(&p_doc.headers, "content-security-policy").unwrap();
            assert!(p_csp.contains(&p_prefix) && p_csp.contains("connect-src 'none'"), "csp={p_csp}");
            assert!(!p_csp.contains("blob:") && !p_csp.contains("unsafe-inline"));

            // Mint user .mjs frame (and verify sibling dep.js + CSS under same cap).
            let u_body = format!(r#"{{"srcUrl":"/user-assets/{user_sha}/widgets/card.mjs"}}"#);
            let um = raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(&u_body)).await;
            assert_eq!(um.status, 201, "user mint: {}", um.body());
            let u_doc_url = serde_json::from_str::<serde_json::Value>(um.body()).unwrap()["url"].as_str().unwrap().to_string();
            let u_doc = raw_http(addr, "GET", &u_doc_url, &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")], None).await;
            assert_eq!(u_doc.status, 200);
            let u_src = extract_module_src(u_doc.body());
            let u_prefix = u_src.strip_suffix("widgets/card.mjs").unwrap().to_string();
            let u_cap = u_prefix
                .strip_prefix(&format!("{origin}{base_path}/user-assets/{user_sha}/"))
                .unwrap()
                .trim_end_matches('/')
                .to_string();
            assert!(is_hex128(&u_cap));
            assert!(hdr_val(&u_doc.headers, "content-security-policy").unwrap().contains(&u_prefix));

            // Cross-principal reuse of alice's existing cap is rejected on POST /api/frame.
            let bob_hdrs = [
                auth,
                ctype,
                ("Origin", origin.as_str()),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-Impromptu-Principal", "human:bob"),
            ];
            let reuse_body = format!(r#"{{"srcUrl":"/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/entry.js"}}"#);
            assert_eq!(raw_http(addr, "POST", &mint_path, &bob_hdrs, Some(&reuse_body)).await.status, 400);
            assert_eq!(raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(&reuse_body)).await.status, 201);

            for (path, expected_ct) in [
                (format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/entry.js"), "text/javascript; charset=utf-8"),
                (format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/entry.mjs"), "text/javascript; charset=utf-8"),
                (format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/dep.js"), "text/javascript; charset=utf-8"),
                (format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/style.css"), "text/css; charset=utf-8"),
                (format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/card.mjs"), "text/javascript; charset=utf-8"),
                (format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/dep.js"), "text/javascript; charset=utf-8"),
                (format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/card.css"), "text/css; charset=utf-8"),
            ] {
                let g = raw_http(addr, "GET", &path, &[("Origin", "null")], None).await;
                assert_eq!(g.status, 200, "GET {path}: {}", g.body());
                assert_eq!(hdr_val(&g.headers, "content-type"), Some(expected_ct));
                assert_eq!(hdr_val(&g.headers, "access-control-allow-origin"), Some("*"));
                assert_eq!(hdr_val(&g.headers, "cross-origin-resource-policy"), Some("cross-origin"));
                assert_eq!(hdr_val(&g.headers, "x-content-type-options"), Some("nosniff"));
                assert_eq!(hdr_val(&g.headers, "referrer-policy"), Some("no-referrer"));
                assert_eq!(hdr_val(&g.headers, "content-security-policy"), Some(SANDBOX_ASSET_CSP));

                let hd = raw_http(addr, "HEAD", &path, &[("Origin", "null")], None).await;
                assert_eq!(hd.status, 200, "HEAD {path}");
                assert!(hd.body().is_empty());
                assert_eq!(hdr_val(&hd.headers, "access-control-allow-origin"), Some("*"));

                let opt = raw_http(addr, "OPTIONS", &path, &[("Origin", "null")], None).await;
                assert_eq!(opt.status, 204, "OPTIONS {path}");
                assert_eq!(hdr_val(&opt.headers, "access-control-allow-origin"), Some("*"));
                assert_eq!(hdr_val(&opt.headers, "cross-origin-resource-policy"), Some("cross-origin"));
                assert_eq!(hdr_val(&opt.headers, "content-security-policy"), Some(SANDBOX_ASSET_CSP));
                assert_eq!(hdr_val(&opt.headers, "access-control-allow-methods"), Some("GET, HEAD, OPTIONS"));
            }

            let p_entry = format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/entry.js");
            let u_entry = format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/card.mjs");
            assert_eq!(raw_http(addr, "POST", &p_entry, &[], None).await.status, 405);
            assert_eq!(raw_http(addr, "POST", &u_entry, &[], None).await.status, 405);
            assert_eq!(raw_http(addr, "GET", &p_entry, &[("Origin", "https://evil.example")], None).await.status, 404);
            assert_eq!(raw_http(addr, "GET", &p_entry, &[("Host", "other.example:7700"), ("Origin", "null")], None).await.status, 404);

            // Expired cap returns 404 over HTTP.
            let exp_cap = "0123456789abcdef0123456789abcdef".to_string();
            let now = Instant::now();
            srv.frame_registry().insert_asset_at(
                exp_cap.clone(),
                FrameAssetCap {
                    principal: "human:alice".into(),
                    origin: origin.clone(),
                    scope: FrameAssetScope::Plugin { plugin: "alpha".into(), sha16: alpha_sha.clone() },
                    expires_at: now + Duration::from_millis(5),
                    last_seq: 0,
                },
                now,
            );
            tokio::time::sleep(Duration::from_millis(15)).await;

            // Forged, cross-plugin, wrong-sha16, traversal, dotfile, symlink, bad MIME, expired -> 404.
            for bad in [
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{forged}/ui/dist/entry.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{exp_cap}/ui/dist/entry.js"),
                format!("{base_path}/plugin-assets/beta/{beta_sha}/{p_cap}/ui/dist/entry.js"),
                format!("{base_path}/plugin-assets/beta/{alpha_sha}/{p_cap}/ui/dist/entry.js"),
                format!("{base_path}/plugin-assets/alpha/{beta_sha}/{p_cap}/ui/dist/entry.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/../../../outside/leak.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/%2e%2e/entry.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/.hidden.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/notes.txt"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/ui/dist/sym.js"),
                format!("{base_path}/plugin-assets/alpha/{alpha_sha}/{p_cap}/"),
                format!("{base_path}/user-assets/{user_sha}/{forged}/widgets/card.mjs"),
                format!("{base_path}/user-assets/{user_sha}/{p_cap}/widgets/card.mjs"),
                format!("{base_path}/user-assets/{alpha_sha}/{u_cap}/widgets/card.mjs"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/../../outside/leak.js"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/.secret.js"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/readme.txt"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/sym.js"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/widgets/symdir/leak.js"),
                format!("{base_path}/user-assets/{user_sha}/{u_cap}/outside_subdir.js"),
            ] {
                let r = raw_http(addr, "GET", &bad, &[("Origin", "null")], None).await;
                assert_eq!(r.status, 404, "expected 404 for {bad}, got {} ({})", r.status, r.body());
                assert!(!r.body().contains("LEAK") && !r.body().contains("export"));
            }

            // Revoking alice invalidates her doc + asset caps while leaving bob's cap intact.
            let bob_cap = srv
                .frame_registry()
                .mint_asset_cap("human:bob", &origin, FrameAssetScope::User { sha16: user_sha.clone() })
                .unwrap();
            let pending_a = raw_http(addr, "POST", &mint_path, &alice_hdrs, Some(r#"{"srcHtml":"<p>a</p>"}"#)).await;
            let pending_a_url = serde_json::from_str::<serde_json::Value>(pending_a.body()).unwrap()["url"].as_str().unwrap().to_string();
            assert!(srv.frame_registry().revoke_principal("human:alice") >= 3);
            assert_eq!(raw_http(addr, "GET", &p_entry, &[("Origin", "null")], None).await.status, 404);
            assert_eq!(raw_http(addr, "GET", &u_entry, &[("Origin", "null")], None).await.status, 404);
            assert_eq!(raw_http(addr, "GET", &pending_a_url, &[("Sec-Fetch-Dest", "iframe")], None).await.status, 404);
            let bob_entry = format!("{base_path}/user-assets/{user_sha}/{bob_cap}/widgets/card.mjs");
            assert_eq!(raw_http(addr, "GET", &bob_entry, &[("Origin", "null")], None).await.status, 200);

            srv.shutdown().await;
        }
    }
}
