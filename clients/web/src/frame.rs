//! Capability-scoped `/api/frame` + `/api/frame/{cap}` document helpers for `<imp-frame>`
//! (`clients/web/SPEC.md` §7.2.6): `blob:`-free HTTP-header CSP (`'imp'` & `'mcp-apps'` SEP-1865 profiles),
//! CORS immutable `/assets/<sha16>/ui/*` importmap (omitting direct-network transports),
//! nonced private `MessageChannel` bootstrap, and scoped `frame.state('commit')` validation.

use crate::asset_pack::{
    fill_os_csprng, is_sha16, parse_strict_prefixed_path, stamp_public_cors_headers,
    strict_asset_mime, AssetManifest, CspNonce, SANDBOX_ASSET_CSP,
};
use crate::auth::{hdr, is_https_request};
use crate::settings::strip_base_path;
use axum::body::Body;
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use impromptu_core::lock_or_recover;
pub use impromptu_core::pkg::TrustRing as FrameTrustRing;
use impromptu_core::pkg::{
    has_proto_key, is_proto_segment, is_valid_capability_scope, is_wildcard_scope,
    validate_emit_allow_scope, validate_package_namespace, validate_table_scope,
    validate_ui_write_scope,
};
use impromptu_core::plugin::{is_reserved_core_table, is_valid_plugin_ident};
use impromptu_core::state::{
    is_human_principal, sha256_hex_json, validate_client_op_id, Caller, CommitError, CommitMeta,
    CommitOp, CommitResult, Handle, Node, OneWayApproval, Precondition, OMITTED_ACTOR,
};
pub use impromptu_core::tool::DoorClass as FrameDoorClass;
use impromptu_core::types::AgentId;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

pub(crate) const MAX_FRAME_SOURCE_BYTES: usize = 256 * 1024;
pub(crate) const MAX_FRAME_MINT_BODY_BYTES: usize = 320 * 1024;
const MAX_FRAME_TITLE_BYTES: usize = 256;
const MAX_FRAME_URL_BYTES: usize = 1024;
const MAX_PENDING_CAPS: usize = 256;
const FRAME_CAP_TTL: Duration = Duration::from_secs(60);
const MAX_ASSET_CAPS: usize = 512;
const FRAME_ASSET_CAP_TTL: Duration = Duration::from_secs(15 * 60);
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";
const DNS_PREFETCH_CONTROL_OFF: &str = "off";
const RESOURCE_HINT_RELS: &[&str] =
    &["preconnect", "dns-prefetch", "prefetch", "preload", "modulepreload", "prerender"];
const BLOCKED_SUBFRAME_TAGS: &[&str] = &["iframe", "frame", "fencedframe", "object", "embed"];
const RAWTEXT_TAGS: &[&str] =
    &["script", "style", "textarea", "title", "xmp", "noembed", "noframes", "noscript"];
const _: () = assert!(RAWTEXT_TAGS.len() < 16);
const CDATA_NO_CLOSE_BIT: u16 = 1u16 << RAWTEXT_TAGS.len();

/// Path prefix for host-only `@imp/core` modules structurally withheld from sandboxed frames
/// (direct network, native bridge, SharedWorker/SSE, and Service Worker facade).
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

/// Returns `true` when a logical `ui/*` asset path must be withheld from sandboxed frames and
/// public CORS (host-only/worker `ui/core/*`, `ui/shell/*`, `ui/shell_boot.js`, and ESM chunks).
pub(crate) fn is_frame_excluded_ui_asset(logical: &str) -> bool {
    is_frame_excluded_core_asset(logical)
        || logical.starts_with("ui/shell/")
        || logical == "ui/shell_boot.js"
        || crate::esm_bundle::is_ui_esm_chunk_path(logical)
        || logical
            .strip_suffix(".map")
            .is_some_and(crate::esm_bundle::is_ui_esm_chunk_path)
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
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) protocol: Option<String>,
    #[serde(default)]
    pub(crate) src_html: Option<String>,
    #[serde(default)]
    pub(crate) src_module: Option<String>,
    #[serde(default)]
    pub(crate) src_url: Option<String>,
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

    pub(crate) fn asset_segs(&self, tail: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut segs = match self {
            Self::Plugin { plugin, sha16 } => vec!["plugin-assets".into(), plugin.clone(), sha16.clone()],
            Self::User { sha16 } => vec!["user-assets".into(), sha16.clone()],
        };
        segs.extend(tail);
        segs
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
    owner_human: bool,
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
        self.mint_asset_cap_with_owner(principal, origin, scope, false)
    }

    pub(crate) fn mint_asset_cap_with_owner(
        &self,
        principal: &str,
        origin: &str,
        scope: FrameAssetScope,
        owner_human: bool,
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
                owner_human,
                expires_at: now + FRAME_ASSET_CAP_TTL,
                last_seq: 0,
            },
            now,
        );
        Ok(cap)
    }

    fn lookup_asset_cap_at(
        &self,
        cap: &str,
        principal: Option<&str>,
        origin: &str,
        scope: &FrameAssetScope,
        now: Instant,
    ) -> Option<(String, bool)> {
        if !is_hex128(cap) {
            return None;
        }
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        let (old_seq, info) = inner.assets.get(cap).and_then(|e| {
            (e.expires_at > now
                && e.origin == origin
                && &e.scope == scope
                && principal.is_none_or(|p| e.principal == p))
            .then(|| (e.last_seq, (e.principal.clone(), e.owner_human)))
        })?;
        inner.asset_lru.remove(&old_seq);
        inner.asset_seq = inner.asset_seq.saturating_add(1);
        let seq = inner.asset_seq;
        if let Some(entry) = inner.assets.get_mut(cap) {
            entry.last_seq = seq;
        }
        inner.asset_lru.insert(seq, cap.to_string());
        Some(info)
    }

    fn verify_asset_cap_at(
        &self,
        cap: &str,
        principal: Option<&str>,
        origin: &str,
        scope: &FrameAssetScope,
        now: Instant,
    ) -> bool {
        self.lookup_asset_cap_at(cap, principal, origin, scope, now)
            .is_some()
    }

    /// Checks whether `cap` is a live capability for `(origin, scope)`, refreshing its LRU rank.
    pub fn verify_asset_cap(&self, cap: &str, origin: &str, scope: &FrameAssetScope) -> bool {
        self.verify_asset_cap_at(cap, None, origin, scope, Instant::now())
    }

    /// Atomically returns `Some((principal, owner_human))` when `cap` is live for `(origin, scope)`.
    #[cfg(test)]
    pub(crate) fn lookup_live_asset_cap(
        &self,
        cap: &str,
        origin: &str,
        scope: &FrameAssetScope,
    ) -> Option<(String, bool)> {
        self.lookup_asset_cap_at(cap, None, origin, scope, Instant::now())
    }

    /// Extends live `owner_human` asset caps for `(principal, plugin)` back to `FRAME_ASSET_CAP_TTL`.
    #[cfg(test)]
    pub(crate) fn extend_plugin_asset_caps(&self, principal: &str, plugin: &str) -> usize {
        let now = Instant::now();
        let next_exp = now + FRAME_ASSET_CAP_TTL;
        let mut inner = lock_or_recover(&self.inner);
        Self::purge_expired(&mut inner, now);
        let keys: Vec<(String, Instant)> = inner
            .assets
            .iter()
            .filter(|(_, e)| {
                e.expires_at > now
                    && e.owner_human
                    && e.principal == principal
                    && matches!(&e.scope, FrameAssetScope::Plugin { plugin: p, .. } if p == plugin)
            })
            .map(|(k, e)| (k.clone(), e.expires_at))
            .collect();
        let n = keys.len();
        for (k, old_exp) in keys {
            inner.asset_expiry.remove(&(old_exp, k.clone()));
            if let Some(e) = inner.assets.get_mut(&k) {
                e.expires_at = next_exp;
            }
            inner.asset_expiry.insert((next_exp, k));
        }
        n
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

pub(crate) fn normalize_origin_header(raw: &str) -> &str {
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
pub(crate) enum ParsedFrameSrcUrl {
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
pub(crate) fn parse_frame_src_url(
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
            || is_frame_excluded_ui_asset(logical)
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

/// Builds the exact HTTP-header `Content-Security-Policy` for `<imp-frame>` (`clients/web/SPEC.md` §7.2.6):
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

pub(crate) fn build_frame_csp_with_base_path(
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
        if is_frame_excluded_ui_asset(key.as_str()) {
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

pub(crate) fn escape_html(s: &str) -> String {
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

/// Decodes HTML numeric character references (with or without trailing `;`) and the named
/// character references relevant to `rel`/`href` tokenization. Returns `(decoded, had_unknown)`
/// where `had_unknown` is `true` when an unrecognized semicolon-terminated named entity appears,
/// letting callers fail closed instead of guessing.
fn decode_html_attr(raw: &str) -> (String, bool) {
    if !raw.contains('&') {
        return (raw.to_string(), false);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut had_unknown = false;
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        out.push_str(&raw[copy_from..i]);
        let rest = &bytes[i + 1..];
        if let Some(after_hash) = rest.strip_prefix(b"#") {
            let (is_hex, digits_slice) =
                if after_hash.first().is_some_and(|b| matches!(b, b'x' | b'X')) {
                    (true, &after_hash[1..])
                } else {
                    (false, after_hash)
                };
            let radix = if is_hex { 16u32 } else { 10u32 };
            let mut n = 0;
            let mut val: u32 = 0;
            let mut overflow = false;
            while n < digits_slice.len() {
                let Some(d) = (digits_slice[n] as char).to_digit(radix) else {
                    break;
                };
                if let Some(next) = val.checked_mul(radix).and_then(|v| v.checked_add(d)) {
                    val = next;
                } else {
                    overflow = true;
                }
                n += 1;
            }
            if n > 0 {
                let semi = usize::from(digits_slice.get(n) == Some(&b';'));
                let ch = if overflow || val == 0 {
                    '\u{fffd}'
                } else {
                    char::from_u32(val).unwrap_or('\u{fffd}')
                };
                out.push(ch);
                i += 2 + usize::from(is_hex) + n + semi;
                copy_from = i;
                continue;
            }
        } else if rest.first().is_some_and(u8::is_ascii_alphabetic) {
            let mut n = 1;
            while n < rest.len() && rest[n].is_ascii_alphanumeric() {
                n += 1;
            }
            let name = &raw[i + 1..i + 1 + n];
            if rest.get(n) == Some(&b';') {
                let mapped = match name {
                    "amp" | "AMP" => Some('&'),
                    "quot" | "QUOT" => Some('"'),
                    "apos" => Some('\''),
                    "lt" | "LT" => Some('<'),
                    "gt" | "GT" => Some('>'),
                    "colon" => Some(':'),
                    "sol" => Some('/'),
                    "bsol" => Some('\\'),
                    "Tab" => Some('\t'),
                    "NewLine" => Some('\n'),
                    "period" => Some('.'),
                    "commat" => Some('@'),
                    "quest" => Some('?'),
                    "num" => Some('#'),
                    "equals" => Some('='),
                    "nbsp" | "NBSP" => Some('\u{00a0}'),
                    _ => None,
                };
                if let Some(ch) = mapped {
                    out.push(ch);
                } else {
                    had_unknown = true;
                    out.push_str(&raw[i..i + 1 + n + 1]);
                }
                i += 1 + n + 1;
                copy_from = i;
                continue;
            }
        }
        out.push('&');
        i += 1;
        copy_from = i;
    }
    out.push_str(&raw[copy_from..]);
    (out, had_unknown)
}

fn has_resource_hint_rel(raw_rel: &str) -> bool {
    let (decoded, had_unknown) = decode_html_attr(raw_rel);
    if had_unknown {
        return true;
    }
    decoded
        .split(|c: char| c.is_ascii_whitespace())
        .any(|tok| RESOURCE_HINT_RELS.iter().any(|hint| tok.eq_ignore_ascii_case(hint)))
}

fn strip_default_port<'a>(auth: &'a str, scheme: &str) -> &'a str {
    if let Some(stripped) = auth.strip_suffix(':') {
        // Only strip an empty port (`example.com:`, `[::1]:`), never a second colon (`host:7700:`).
        let after_bracket = stripped.rfind(']').map_or(0, |idx| idx + 1);
        return if stripped[after_bracket..].contains(':') { auth } else { stripped };
    }
    if scheme.eq_ignore_ascii_case("http") {
        auth.strip_suffix(":80").unwrap_or(auth)
    } else if scheme.eq_ignore_ascii_case("https") {
        auth.strip_suffix(":443").unwrap_or(auth)
    } else {
        auth
    }
}

fn authority_matches_origin(auth_rest: &str, self_origin: &str, scheme: Option<&str>) -> bool {
    let Some((orig_scheme, orig_auth)) = self_origin.split_once("://") else {
        return false;
    };
    if let Some(s) = scheme {
        if !s.eq_ignore_ascii_case(orig_scheme) {
            return false;
        }
    }
    let auth_end = auth_rest.find(['/', '?', '#']).unwrap_or(auth_rest.len());
    let auth = &auth_rest[..auth_end];
    if auth.is_empty()
        || auth.bytes().any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b'@' | b'%' | b'\\'))
    {
        return false;
    }
    strip_default_port(auth, orig_scheme)
        .eq_ignore_ascii_case(strip_default_port(orig_auth, orig_scheme))
}

fn is_self_origin_href_decoded(decoded: &str, self_origin: Option<&str>) -> bool {
    // Match WHATWG URL preprocessing: trim leading/trailing C0 controls + space, then drop
    // embedded ASCII tab/LF/CR anywhere in the input.
    let trimmed = decoded.trim_matches(|c: char| c <= ' ');
    let cleaned: String =
        trimmed.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    if cleaned.is_empty() {
        return true;
    }
    // Special-scheme URL parsers fold `\` to `/` (e.g. `/\evil.example`); fail closed on `\`.
    if cleaned.contains('\\') {
        return false;
    }
    if cleaned.starts_with('#') || cleaned.starts_with('?') {
        return true;
    }
    if let Some(rest) = cleaned.strip_prefix("//") {
        let auth_rest = rest.trim_start_matches('/');
        return self_origin.is_some_and(|orig| authority_matches_origin(auth_rest, orig, None));
    }
    if cleaned.starts_with('/') || cleaned.starts_with("./") || cleaned.starts_with("../") {
        return true;
    }
    if let Some(pos) = cleaned.find([':', '/', '?', '#']) {
        if cleaned.as_bytes()[pos] == b':' {
            let scheme = &cleaned[..pos];
            let after = &cleaned[pos + 1..];
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                if let Some(rest) = after.strip_prefix("//") {
                    let auth_rest = rest.trim_start_matches('/');
                    return self_origin
                        .is_some_and(|orig| authority_matches_origin(auth_rest, orig, Some(scheme)));
                }
            }
            return false;
        }
    }
    true
}

fn is_self_origin_href(raw_href: &str, self_origin: Option<&str>) -> bool {
    let (decoded, had_unknown) = decode_html_attr(raw_href);
    !had_unknown && is_self_origin_href_decoded(&decoded, self_origin)
}

fn is_self_origin_srcset(raw_srcset: &str, self_origin: Option<&str>) -> bool {
    let (decoded, had_unknown) = decode_html_attr(raw_srcset);
    if had_unknown {
        return false;
    }
    let bytes = decoded.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let url_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut url_end = i;
        let trailing_comma = bytes[url_end - 1] == b',';
        if trailing_comma {
            while url_end > url_start && bytes[url_end - 1] == b',' {
                url_end -= 1;
            }
        }
        if url_end > url_start
            && !is_self_origin_href_decoded(&decoded[url_start..url_end], self_origin)
        {
            return false;
        }
        if !trailing_comma {
            let mut in_paren = false;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                match b {
                    b'(' => in_paren = true,
                    b')' => in_paren = false,
                    b',' if !in_paren => break,
                    _ => {}
                }
            }
        }
    }
    true
}

struct HtmlAttrSpan {
    full_start: usize,
    full_end: usize,
    name_start: usize,
    name_end: usize,
    value: Option<(usize, usize)>,
}

struct ParsedHtmlTag {
    name_start: usize,
    name_end: usize,
    attrs: Vec<HtmlAttrSpan>,
    end: usize,
    closed: bool,
}

fn parse_html_tag(html: &str, name_start: usize, collect_attrs: bool) -> ParsedHtmlTag {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = name_start;
    while i < len && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'/' | b'>') {
        i += 1;
    }
    let name_end = i;
    let mut attrs = Vec::new();
    let mut closed = false;
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        if bytes[i] == b'>' {
            i += 1;
            closed = true;
            break;
        }
        let attr_start = i;
        // HTML5 treats a leading `=` as part of the attribute name; always advance at least once.
        i += 1;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'/' | b'>' | b'=')
        {
            i += 1;
        }
        let attr_name_end = i;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
        let mut attr_end = attr_name_end;
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let ve = i;
                if i < len {
                    i += 1;
                }
                value = Some((vs, ve));
            } else {
                let vs = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = Some((vs, i));
            }
            attr_end = i;
        }
        if collect_attrs {
            attrs.push(HtmlAttrSpan {
                full_start: attr_start,
                full_end: attr_end,
                name_start: attr_start,
                name_end: attr_name_end,
                value,
            });
        }
    }
    ParsedHtmlTag { name_start, name_end, attrs, end: i, closed }
}

fn skip_html_comment(bytes: &[u8], start: usize) -> usize {
    // Handle HTML5 abrupt comment closes (`<!-->`, `<!--->`) as well as `-->` and `--!>`.
    if bytes[start..].starts_with(b"<!-->") {
        return start + 5;
    }
    if bytes[start..].starts_with(b"<!--->") {
        return start + 6;
    }
    let mut i = start + 4;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            if bytes[i..].starts_with(b"-->") {
                return i + 3;
            }
            if bytes[i..].starts_with(b"--!>") {
                return i + 4;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn is_tag_name_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'/' | b'>')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptDataState {
    Normal,
    Escaped,
    DoubleEscaped,
}

/// Finds the closing `</script>` tag honoring HTML5 script-data escaped (`<!--`) and
/// double-escaped (`<script` inside `<!-- ... -->`) states so an embedded `</script>` cannot
/// prematurely end rawtext scanning and desynchronize subsequent attribute quotes.
fn find_script_end(html: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut state = ScriptDataState::Normal;
    let mut i = from;
    while i < len {
        match state {
            ScriptDataState::Normal => {
                if bytes[i] == b'<' {
                    if bytes[i..].starts_with(b"<!--") {
                        state = ScriptDataState::Escaped;
                        // Advance only past `<!` so `<!-->` and `<!--->` immediately match `-->`
                        // and exit escaped state, matching HTML5 script-data-escaped-dash-dash.
                        i += 2;
                        continue;
                    }
                    if i + 8 < len
                        && bytes[i + 1] == b'/'
                        && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"script")
                        && is_tag_name_boundary(bytes[i + 8])
                    {
                        let end_tag = parse_html_tag(html, i + 2, false);
                        return Some((i, end_tag.end));
                    }
                }
            }
            ScriptDataState::Escaped => {
                if bytes[i] == b'-' && bytes[i..].starts_with(b"-->") {
                    state = ScriptDataState::Normal;
                    i += 3;
                    continue;
                }
                if bytes[i] == b'<' {
                    if i + 7 < len
                        && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"script")
                        && is_tag_name_boundary(bytes[i + 7])
                    {
                        state = ScriptDataState::DoubleEscaped;
                        i += 8;
                        continue;
                    }
                    if i + 8 < len
                        && bytes[i + 1] == b'/'
                        && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"script")
                        && is_tag_name_boundary(bytes[i + 8])
                    {
                        let end_tag = parse_html_tag(html, i + 2, false);
                        return Some((i, end_tag.end));
                    }
                }
            }
            ScriptDataState::DoubleEscaped => {
                if bytes[i] == b'-' && bytes[i..].starts_with(b"-->") {
                    state = ScriptDataState::Normal;
                    i += 3;
                    continue;
                }
                if bytes[i] == b'<'
                    && i + 8 < len
                    && bytes[i + 1] == b'/'
                    && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"script")
                    && is_tag_name_boundary(bytes[i + 8])
                {
                    state = ScriptDataState::Escaped;
                    i += 9;
                    continue;
                }
            }
        }
        i += 1;
    }
    None
}

fn find_rawtext_end(html: &str, from: usize, tag_name: &str) -> Option<(usize, usize)> {
    if tag_name.eq_ignore_ascii_case("script") {
        return find_script_end(html, from);
    }
    let bytes = html.as_bytes();
    let tlen = tag_name.len();
    let mut i = from;
    while i + 2 + tlen < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tlen].eq_ignore_ascii_case(tag_name.as_bytes())
            && is_tag_name_boundary(bytes[i + 2 + tlen])
        {
            let end_tag = parse_html_tag(html, i + 2, false);
            return Some((i, end_tag.end));
        }
        i += 1;
    }
    None
}

fn should_strip_link_tag(html: &str, tag: &ParsedHtmlTag, self_origin: Option<&str>) -> bool {
    let mut has_hint = false;
    let mut has_external = false;
    for attr in &tag.attrs {
        let name = &html[attr.name_start..attr.name_end];
        let val = attr.value.map_or("", |(s, e)| &html[s..e]);
        if name.eq_ignore_ascii_case("rel") {
            has_hint |= has_resource_hint_rel(val);
        } else if name.eq_ignore_ascii_case("href") {
            has_external |= !is_self_origin_href(val, self_origin);
        } else if name.eq_ignore_ascii_case("imagesrcset") {
            has_external |= !is_self_origin_srcset(val, self_origin);
        }
    }
    has_hint && (has_external || !tag.closed)
}

fn should_strip_meta_tag(html: &str, tag: &ParsedHtmlTag) -> bool {
    let mut is_dns_prefetch = false;
    let mut saw_content = false;
    let mut all_off = true;
    for attr in &tag.attrs {
        let name = &html[attr.name_start..attr.name_end];
        let val = attr.value.map_or("", |(s, e)| &html[s..e]);
        if name.eq_ignore_ascii_case("http-equiv") {
            let (dec, unknown) = decode_html_attr(val);
            if unknown || dec.trim_ascii().eq_ignore_ascii_case("x-dns-prefetch-control") {
                is_dns_prefetch = true;
            }
        } else if name.eq_ignore_ascii_case("content") {
            saw_content = true;
            let (dec, unknown) = decode_html_attr(val);
            if unknown || !dec.trim_ascii().eq_ignore_ascii_case("off") {
                all_off = false;
            }
        }
    }
    is_dns_prefetch && (!tag.closed || !saw_content || !all_off)
}

fn escape_trailing_lt(out: &mut String) {
    // Prevent `<<link ...>link ...>` from reassembling into a new `<link` tag after stripping.
    if out.ends_with('<') {
        out.pop();
        out.push_str("&lt;");
    }
}

fn push_tag_without_ping(out: &mut String, html: &str, tag_start: usize, tag: &ParsedHtmlTag) {
    let bytes = html.as_bytes();
    let mut cursor = tag_start;
    for attr in &tag.attrs {
        if !html[attr.name_start..attr.name_end].eq_ignore_ascii_case("ping") {
            continue;
        }
        let mut drop_start = attr.full_start;
        while drop_start > cursor && bytes[drop_start - 1].is_ascii_whitespace() {
            drop_start -= 1;
        }
        out.push_str(&html[cursor..drop_start]);
        if drop_start < attr.full_start
            && attr.full_end < tag.end
            && !bytes[attr.full_end].is_ascii_whitespace()
            && !matches!(bytes[attr.full_end], b'/' | b'>')
        {
            out.push(' ');
        }
        cursor = attr.full_end;
    }
    out.push_str(&html[cursor..tag.end]);
}

/// Strips external/non-self `<link>` resource hints (`preconnect`, `dns-prefetch`, `prefetch`,
/// `preload`, `modulepreload`, `prerender`), non-`off` `<meta http-equiv="x-dns-prefetch-control">`,
/// nested browsing-context tags (`iframe`, `frame`, `fencedframe`, `object`, `embed`), and
/// `<a|area ping>` attributes before the browser's speculative HTML preload scanner sees them.
fn sanitize_frame_html(html: &str, self_origin: Option<&str>) -> String {
    if !html.contains('<') {
        return html.to_string();
    }
    let out = sanitize_frame_html_inner(html, self_origin, 0, false);
    // `<![CDATA[...]]>` is a bogus comment in HTML mode (closing at `>`) but character data in
    // `<svg>`/`<math>` foreign content (closing at `]]>`). When present, run a second pass that
    // isolates CDATA through `]]>` so neither interpretation can desynchronize trailing quotes.
    if out.contains("<![CDATA[") {
        sanitize_frame_html_inner(&out, self_origin, 0, true)
    } else {
        out
    }
}

fn sanitize_frame_html_inner(
    html: &str,
    self_origin: Option<&str>,
    depth: usize,
    isolate_cdata: bool,
) -> String {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut copy_from = 0;
    let mut no_close_mask: u16 = 0;
    while i < len {
        if bytes[i] != b'<' || i + 1 >= len {
            i += 1;
            continue;
        }
        let next = bytes[i + 1];
        if bytes[i..].starts_with(b"<!--") {
            i = skip_html_comment(bytes, i);
            continue;
        }
        if isolate_cdata
            && depth < 16
            && (no_close_mask & CDATA_NO_CLOSE_BIT) == 0
            && bytes[i..].starts_with(b"<![CDATA[")
        {
            if let Some(rel) = bytes[i + 9..].windows(3).position(|w| w == b"]]>") {
                let cdata_end = i + 9 + rel;
                if let Some(gt_rel) = bytes[i + 9..cdata_end].iter().position(|&b| b == b'>') {
                    let after_gt = i + 9 + gt_rel + 1;
                    out.push_str(&html[copy_from..after_gt]);
                    out.push_str(&sanitize_frame_html_inner(
                        &html[after_gt..cdata_end],
                        self_origin,
                        depth + 1,
                        false,
                    ));
                    out.push_str("]]>");
                    copy_from = cdata_end + 3;
                }
                i = cdata_end + 3;
                continue;
            }
            no_close_mask |= CDATA_NO_CLOSE_BIT;
        }
        if matches!(next, b'!' | b'?') {
            i = bytes[i + 2..].iter().position(|&b| b == b'>').map_or(len, |p| i + 3 + p);
            continue;
        }
        if next == b'/' {
            if bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic) {
                let tag = parse_html_tag(html, i + 2, false);
                let name = &html[tag.name_start..tag.name_end];
                if BLOCKED_SUBFRAME_TAGS.iter().any(|t| name.eq_ignore_ascii_case(t)) {
                    out.push_str(&html[copy_from..i]);
                    escape_trailing_lt(&mut out);
                    copy_from = tag.end;
                }
                i = tag.end;
            } else {
                i = bytes[i + 2..].iter().position(|&b| b == b'>').map_or(len, |p| i + 3 + p);
            }
            continue;
        }
        if !next.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut ne = i + 1;
        while ne < len && !bytes[ne].is_ascii_whitespace() && !matches!(bytes[ne], b'/' | b'>') {
            ne += 1;
        }
        let name = &html[i + 1..ne];
        let needs_attrs = name.eq_ignore_ascii_case("link")
            || name.eq_ignore_ascii_case("meta")
            || name.eq_ignore_ascii_case("a")
            || name.eq_ignore_ascii_case("area");
        let tag = parse_html_tag(html, i + 1, needs_attrs);
        if name.eq_ignore_ascii_case("iframe") {
            out.push_str(&html[copy_from..i]);
            escape_trailing_lt(&mut out);
            let drop_end = if tag.closed {
                find_rawtext_end(html, tag.end, "iframe").map_or(len, |(_, e)| e)
            } else {
                tag.end
            };
            i = drop_end;
            copy_from = drop_end;
            continue;
        }
        if BLOCKED_SUBFRAME_TAGS.iter().any(|t| name.eq_ignore_ascii_case(t))
            || (name.eq_ignore_ascii_case("link") && should_strip_link_tag(html, &tag, self_origin))
            || (name.eq_ignore_ascii_case("meta") && should_strip_meta_tag(html, &tag))
        {
            out.push_str(&html[copy_from..i]);
            escape_trailing_lt(&mut out);
            i = tag.end;
            copy_from = tag.end;
            continue;
        }
        if (name.eq_ignore_ascii_case("a") || name.eq_ignore_ascii_case("area"))
            && tag.attrs.iter().any(|a| html[a.name_start..a.name_end].eq_ignore_ascii_case("ping"))
        {
            out.push_str(&html[copy_from..i]);
            push_tag_without_ping(&mut out, html, i, &tag);
            i = tag.end;
            copy_from = tag.end;
            continue;
        }
        if tag.closed && depth < 16 {
            if let Some(raw_idx) = RAWTEXT_TAGS.iter().position(|t| name.eq_ignore_ascii_case(t)) {
                let bit = 1u16 << raw_idx;
                if no_close_mask & bit == 0 {
                    // Isolate rawtext bodies so an unclosed quote inside `<script>`/`<style>`
                    // cannot hide a trailing `<link>`, while still sanitizing inside in case of
                    // `<svg>`/`<math>` foreign-content parsing where these are not rawtext.
                    if let Some((close_start, close_end)) = find_rawtext_end(html, tag.end, name) {
                        out.push_str(&html[copy_from..tag.end]);
                        out.push_str(&sanitize_frame_html_inner(
                            &html[tag.end..close_start],
                            self_origin,
                            depth + 1,
                            isolate_cdata,
                        ));
                        out.push_str(&html[close_start..close_end]);
                        i = close_end;
                        copy_from = close_end;
                        continue;
                    }
                    no_close_mask |= bit;
                }
            }
        }
        i = tag.end;
    }
    out.push_str(&html[copy_from..]);
    out
}

/// Self-contained nonced `<head>` bootstrap: scrubs all script nonces before guest evaluation,
/// neutralizes WebRTC/worker globals, nested browsing contexts, and external `<link>` resource
/// hints before guest modules execute, completes the single 128-bit `frame.hello` ->
/// `MessageChannel` `port2` handshake (keeping `port2` inside its private closure), applies
/// 44-token live theme updates via a private `CSSStyleSheet` (zero `style-src-attr` usage),
/// forwards trusted non-IME `F6`/`Shift+F6`/`Mod+Period`/platform-gated host escape chords
/// (default `Mod+Comma`, `Mod+Shift+p`, `Mod+Shift+f`, `Mod+p`, `Mod+1..9`)/unhandled `Escape`
/// via `frame.escape_focus`, and exposes the typed `impFrame` + SEP-1865 MCP Apps JSON-RPC bridge.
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
{{
  const defProp=Object.defineProperty,getDesc=Object.getOwnPropertyDescriptor,getProto=Object.getPrototypeOf,hasOwn=fnCall.bind(Object.prototype.hasOwnProperty),callFn=fnCall.bind(fnCall),applyFn=Reflect.apply;
  const bindSet=(P,k)=>{{const s=P&&getDesc(P,k)?.set;return s?fnCall.bind(s):null;}};
  const bindFn=(P,k)=>{{const f=P&&P[k];return typeof f==='function'?fnCall.bind(f):null;}};
  const defFn=(P,k,fn)=>{{if(!P)return;try{{defProp(P,k,{{value:fn,writable:false,enumerable:true,configurable:false}});}}catch{{}}}};
  const lockUndef=(obj,k)=>{{try{{delete obj[k];}}catch{{}}try{{defProp(obj,k,{{value:undefined,writable:false,enumerable:false,configurable:false}});}}catch{{try{{obj[k]=undefined;}}catch{{}}}}}};
  const gt=typeof globalThis!=='undefined'?globalThis:win;
  for(const k of ['RTCPeerConnection','webkitRTCPeerConnection','mozRTCPeerConnection','RTCIceCandidate','RTCSessionDescription','RTCIceTransport','Worker','SharedWorker']){{
    lockUndef(win,k);
    if(gt!==win)lockUndef(gt,k);
    for(let p=getProto(win);p&&p!==Object.prototype;p=getProto(p)){{if(hasOwn(p,k))lockUndef(p,k);}}
  }}
  const retNull=()=>null;
  for(const C of [win.HTMLIFrameElement,win.HTMLFrameElement,win.HTMLObjectElement,win.HTMLEmbedElement]){{
    const P=C?.prototype;if(!P)continue;
    for(const k of ['contentWindow','contentDocument']){{if(hasOwn(P,k))try{{defProp(P,k,{{get:retNull,enumerable:true,configurable:false}});}}catch{{}}}}
    if(hasOwn(P,'getSVGDocument'))defFn(P,'getSVGDocument',retNull);
  }}
  const objCreate=Object.create,NStr=String,NURL=win.URL,NSet=Set,setHas=fnCall.bind(NSet.prototype.has),NWM=WeakMap,wmGet=fnCall.bind(NWM.prototype.get),wmSet=fnCall.bind(NWM.prototype.set);
  const strLower=fnCall.bind(NStr.prototype.toLowerCase),strTrim=fnCall.bind(NStr.prototype.trim),strSlice=fnCall.bind(NStr.prototype.slice),reExec=fnCall.bind(RegExp.prototype.exec);
  const reTest=(re,s)=>reExec(re,s)!==null;
  const HINT_RELS=new NSet(['preconnect','dns-prefetch','prefetch','preload','modulepreload','prerender']);
  const FRAME_TAGS=new NSet(['iframe','frame','fencedframe','object','embed']);
  const GUARD_TAGS=new NSet(['link','meta','a','area','iframe','frame','fencedframe','object','embed']);
  const HTML_NS='http://www.w3.org/1999/xhtml',OPEN_TAG_RE=/<[^>]*$/;
  const HTML_SINK_RE=/<(?:[a-z_][\w.-]*:)?(?:link|iframe|frame|fencedframe|object|embed|meta)(?=[\t\n\f\r />]|$)|\bping[\t\n\f\r ]*=/i;
  const SCRUB_SEL='link,iframe,frame,fencedframe,object,embed,meta,a[ping],area[ping],template';
  const EP=win.Element?.prototype,NP=win.Node?.prototype,DP=win.Document?.prototype,DFP=win.DocumentFragment?.prototype,SRP=win.ShadowRoot?.prototype,LP=win.HTMLLinkElement?.prototype,AP=win.Attr?.prototype;
  const NLP=win.NodeList?.prototype,MRP=win.MutationRecord?.prototype;
  const nlLen=bindGet(NLP,'length'),nlItem=bindFn(NLP,'item');
  const mrType=bindGet(MRP,'type'),mrTarget=bindGet(MRP,'target'),mrAdded=bindGet(MRP,'addedNodes');
  const getNodeType=bindGet(NP,'nodeType'),getParent=bindGet(NP,'parentNode'),getOwnerDoc=bindGet(NP,'ownerDocument'),origRemChild=bindFn(NP,'removeChild');
  const getLocalName=bindGet(EP,'localName'),getNs=bindGet(EP,'namespaceURI'),getShadow=bindGet(EP,'shadowRoot');
  const getAttr=bindFn(EP,'getAttribute'),setAttr=bindFn(EP,'setAttribute'),remAttr=bindFn(EP,'removeAttribute'),elRemove=bindFn(EP,'remove');
  const elQsa=bindFn(EP,'querySelectorAll'),dfQsa=bindFn(DFP,'querySelectorAll'),docQsa=bindFn(DP,'querySelectorAll');
  const getTplContent=bindGet(win.HTMLTemplateElement?.prototype,'content');
  const origInnerGet=bindGet(EP,'innerHTML'),origInnerSet=bindSet(EP,'innerHTML');
  const getAttrName=bindGet(AP,'name'),getAttrVal=bindGet(AP,'value'),getAttrOwner=bindGet(AP,'ownerElement');
  const origDocImpl=doc.implementation,origCreateHtmlDoc=bindFn(win.DOMImplementation?.prototype,'createHTMLDocument'),origCreateElNs=bindFn(DP,'createElementNS');
  const urlOriginGet=bindGet(NURL?.prototype,'origin'),BASE_URL=ORIGIN+'/';
  const NORM_ORIGIN=(()=>{{try{{const u=new NURL(BASE_URL);return urlOriginGet?urlOriginGet(u):u.origin;}}catch{{return ORIGIN;}}}})();
  const isWs=(c)=>c===' '||c==='\t'||c==='\n'||c==='\r'||c==='\f';
  const isExtHref=(raw)=>{{
    if(raw===null||raw===undefined)return false;
    const s=strTrim(NStr(raw));
    if(!s)return false;
    try{{const u=new NURL(s,BASE_URL);return (urlOriginGet?urlOriginGet(u):u.origin)!==NORM_ORIGIN;}}catch{{return true;}}
  }};
  const isExtSrcset=(raw)=>{{
    if(raw===null||raw===undefined)return false;
    const s=NStr(raw),n=s.length;let i=0;
    while(i<n){{
      while(i<n&&(isWs(s[i])||s[i]===','))i++;
      if(i>=n)break;
      const us=i;while(i<n&&!isWs(s[i]))i++;
      let ue=i;const trail=s[ue-1]===',';
      if(trail){{while(ue>us&&s[ue-1]===',')ue--;}}
      if(ue>us&&isExtHref(strSlice(s,us,ue)))return true;
      if(!trail){{let p=false;while(i<n){{const c=s[i++];if(c==='(')p=true;else if(c===')')p=false;else if(c===','&&!p)break;}}}}
    }}
    return false;
  }};
  const hasHintRel=(raw)=>{{
    if(raw===null||raw===undefined)return false;
    const s=strLower(NStr(raw)),n=s.length;let i=0;
    while(i<n){{
      while(i<n&&isWs(s[i]))i++;
      const ts=i;while(i<n&&!isWs(s[i]))i++;
      if(i>ts&&setHas(HINT_RELS,strSlice(s,ts,i)))return true;
    }}
    return false;
  }};
  const isBlockedLink=(r,h,ss)=>hasHintRel(r)&&(isExtHref(h)||isExtSrcset(ss));
  const isBlockedMeta=(he,ct)=>he!==null&&strLower(strTrim(NStr(he)))==='x-dns-prefetch-control'&&(ct===null||strLower(strTrim(NStr(ct)))!=='off');
  const nodeTypeOf=(n)=>{{if(!n||typeof n!=='object'||!getNodeType)return 0;try{{return getNodeType(n);}}catch{{return 0;}}}};
  const tagOf=(el)=>{{
    if(nodeTypeOf(el)!==1)return '';
    const ns=getNs?getNs(el):null;
    if(ns!==null&&ns!==HTML_NS)return '';
    return getLocalName?strLower(getLocalName(el)):'';
  }};
  const neutralizeLink=(el)=>{{
    if(getAttr(el,'rel')!==null)remAttr(el,'rel');
    if(getAttr(el,'href')!==null)remAttr(el,'href');
    if(getAttr(el,'imagesrcset')!==null)remAttr(el,'imagesrcset');
    if(getParent(el))elRemove(el);
  }};
  const neutralizeFrame=(el)=>{{
    if(getAttr(el,'srcdoc')!==null)remAttr(el,'srcdoc');
    if(getAttr(el,'src')!==null)remAttr(el,'src');
    if(getAttr(el,'data')!==null)remAttr(el,'data');
    if(getAttr(el,'sandbox')!=='')try{{setAttr(el,'sandbox','');}}catch{{}}
    if(getParent(el))elRemove(el);
  }};
  const neutralizeMeta=(el)=>{{
    if(getAttr(el,'http-equiv')!==null)remAttr(el,'http-equiv');
    if(getAttr(el,'content')!==null)remAttr(el,'content');
    if(getParent(el))elRemove(el);
  }};
  const scrubEl=(el)=>{{
    const t=tagOf(el);if(!t)return false;
    if(setHas(FRAME_TAGS,t)){{neutralizeFrame(el);return true;}}
    if(t==='link'&&isBlockedLink(getAttr(el,'rel'),getAttr(el,'href'),getAttr(el,'imagesrcset'))){{neutralizeLink(el);return true;}}
    if(t==='meta'&&isBlockedMeta(getAttr(el,'http-equiv'),getAttr(el,'content'))){{neutralizeMeta(el);return true;}}
    if((t==='a'||t==='area')&&getAttr(el,'ping')!==null)remAttr(el,'ping');
    return false;
  }};
  const shadows=new NWM(),relOwners=new NWM(),sbOwners=new NWM(),attrMapOwners=new NWM();
  const scrubList=(list)=>{{
    if(!list||!nlLen||!nlItem)return;
    const n=nlLen(list);
    for(let i=0;i<n;i++){{
      const c=nlItem(list,i);
      if(c&&!scrubEl(c)&&tagOf(c)==='template'&&getTplContent){{const tc=getTplContent(c);if(tc)scrubTree(tc);}}
    }}
  }};
  const scrubTree=(node)=>{{
    const nt=nodeTypeOf(node);
    if(nt===1){{
      if(scrubEl(node))return true;
      if(tagOf(node)==='template'&&getTplContent){{const tc=getTplContent(node);if(tc)scrubTree(tc);}}
      const sr=(getShadow&&getShadow(node))||wmGet(shadows,node);
      if(sr)scrubTree(sr);
      if(elQsa)scrubList(elQsa(node,SCRUB_SEL));
    }}else if(nt===11&&dfQsa){{scrubList(dfQsa(node,SCRUB_SEL));}}
    else if(nt===9&&docQsa){{scrubList(docQsa(node,SCRUB_SEL));}}
    return false;
  }};
  const shouldBlockAttr=(el,sk,sv)=>{{
    const t=tagOf(el);if(!t||!setHas(GUARD_TAGS,t))return false;
    const k=strLower(sk);
    if(setHas(FRAME_TAGS,t)){{
      if(k==='srcdoc'||k==='src'||k==='data'||(k==='sandbox'&&sv!=='')){{neutralizeFrame(el);return true;}}
      return false;
    }}
    if(t==='link'&&(k==='rel'||k==='href'||k==='imagesrcset')){{
      const r=k==='rel'?sv:getAttr(el,'rel'),h=k==='href'?sv:getAttr(el,'href'),ss=k==='imagesrcset'?sv:getAttr(el,'imagesrcset');
      if(isBlockedLink(r,h,ss)){{neutralizeLink(el);return true;}}
      return false;
    }}
    if(t==='meta'&&(k==='http-equiv'||k==='content')){{
      const he=k==='http-equiv'?sv:getAttr(el,'http-equiv'),ct=k==='content'?sv:getAttr(el,'content');
      if(isBlockedMeta(he,ct)){{if(k==='content'&&getAttr(el,'content')!==null&&strLower(strTrim(getAttr(el,'content')))==='off')return true;neutralizeMeta(el);return true;}}
      return false;
    }}
    if((t==='a'||t==='area')&&k==='ping'){{remAttr(el,'ping');return true;}}
    return false;
  }};
  const wrapSet=(P,prop,attr)=>{{
    const d=P&&getDesc(P,prop);if(!d?.set)return;const orig=d.set;
    try{{defProp(P,prop,{{get:d.get,set:function(v){{const sv=NStr(v);if(shouldBlockAttr(this,attr,sv))return;return callFn(orig,this,sv);}},enumerable:d.enumerable,configurable:false}});}}catch{{}}
  }};
  const wrapTokenProp=(P,prop,attr,map)=>{{
    const d=P&&getDesc(P,prop);if(!d?.get)return;const og=d.get,os=d.set;
    try{{defProp(P,prop,{{
      get:function(){{const l=callFn(og,this);if(l)wmSet(map,l,this);return l;}},
      set:os?function(v){{const sv=NStr(v);if(shouldBlockAttr(this,attr,sv))return;return callFn(os,this,sv);}}:undefined,
      enumerable:d.enumerable,configurable:false,
    }});}}catch{{}}
  }};
  wrapSet(LP,'rel','rel');wrapSet(LP,'href','href');wrapSet(LP,'imageSrcset','imagesrcset');
  wrapTokenProp(LP,'relList','rel',relOwners);
  wrapSet(win.HTMLIFrameElement?.prototype,'srcdoc','srcdoc');
  wrapSet(win.HTMLIFrameElement?.prototype,'src','src');
  wrapTokenProp(win.HTMLIFrameElement?.prototype,'sandbox','sandbox',sbOwners);
  wrapSet(win.HTMLFrameElement?.prototype,'src','src');
  wrapSet(win.HTMLObjectElement?.prototype,'data','data');
  wrapSet(win.HTMLEmbedElement?.prototype,'src','src');
  wrapSet(win.HTMLMetaElement?.prototype,'httpEquiv','http-equiv');
  wrapSet(win.HTMLMetaElement?.prototype,'content','content');
  wrapSet(win.HTMLAnchorElement?.prototype,'ping','ping');
  wrapSet(win.HTMLAreaElement?.prototype,'ping','ping');
  const DTP=win.DOMTokenList?.prototype;
  if(DTP){{
    for(const k of ['add','toggle','replace']){{
      const orig=DTP[k];if(typeof orig!=='function')continue;
      defFn(DTP,k,function(...args){{
        const sb=wmGet(sbOwners,this);if(sb){{neutralizeFrame(sb);return k==='add'?undefined:false;}}
        const el=wmGet(relOwners,this);
        if(el){{
          const ss=objCreate(null);let cand='';
          for(let i=0;i<args.length;i++){{
            const v=k==='toggle'&&i===1?args[i]:NStr(args[i]);
            ss[i]=v;
            if(k==='add')cand+=i?' '+v:v;
          }}
          ss.length=args.length;
          if(k==='replace')cand=args.length>1?ss[1]:'';
          else if(k==='toggle')cand=args.length>0?ss[0]:'';
          if(isBlockedLink(cand,getAttr(el,'href'),getAttr(el,'imagesrcset'))){{neutralizeLink(el);return k==='add'?undefined:false;}}
          return applyFn(orig,this,ss);
        }}
        return applyFn(orig,this,args);
      }});
    }}
    const vd=getDesc(DTP,'value');
    if(vd?.set){{const os=vd.set;try{{defProp(DTP,'value',{{get:vd.get,set:function(v){{
      const sb=wmGet(sbOwners,this);if(sb){{neutralizeFrame(sb);return;}}
      const el=wmGet(relOwners,this);if(el){{const sv=NStr(v);if(shouldBlockAttr(el,'rel',sv))return;return callFn(os,this,sv);}}
      return callFn(os,this,v);
    }},enumerable:vd.enumerable,configurable:false}});}}catch{{}}}}
  }}
  if(EP){{
    const oSet=EP.setAttribute,oSetNs=EP.setAttributeNS,oRem=EP.removeAttribute,oRemNs=EP.removeAttributeNS;
    if(typeof oSet==='function')defFn(EP,'setAttribute',function(n,v){{
      if(setHas(GUARD_TAGS,tagOf(this))){{const sk=NStr(n),sv=NStr(v);if(shouldBlockAttr(this,sk,sv))return;return callFn(oSet,this,sk,sv);}}
      return callFn(oSet,this,n,v);
    }});
    if(typeof oSetNs==='function')defFn(EP,'setAttributeNS',function(ns,n,v){{
      if(setHas(GUARD_TAGS,tagOf(this))){{const sk=NStr(n),sv=NStr(v);if(shouldBlockAttr(this,sk,sv))return;return callFn(oSetNs,this,ns,sk,sv);}}
      return callFn(oSetNs,this,ns,n,v);
    }});
    if(typeof oRem==='function')defFn(EP,'removeAttribute',function(n){{
      const t=tagOf(this);
      if(setHas(FRAME_TAGS,t)){{const sk=NStr(n);if(strLower(sk)==='sandbox'){{neutralizeFrame(this);return;}}return callFn(oRem,this,sk);}}
      return callFn(oRem,this,n);
    }});
    if(typeof oRemNs==='function')defFn(EP,'removeAttributeNS',function(ns,n){{
      const t=tagOf(this);
      if(setHas(FRAME_TAGS,t)){{const sk=NStr(n);if(strLower(sk)==='sandbox'){{neutralizeFrame(this);return;}}return callFn(oRemNs,this,ns,sk);}}
      return callFn(oRemNs,this,ns,n);
    }});
    const oRemNode=EP.removeAttributeNode,oTog=EP.toggleAttribute;
    if(typeof oRemNode==='function')defFn(EP,'removeAttributeNode',function(a){{
      if(a&&getAttrName&&setHas(FRAME_TAGS,tagOf(this))&&strLower(getAttrName(a))==='sandbox'){{neutralizeFrame(this);return a;}}
      return callFn(oRemNode,this,a);
    }});
    if(typeof oTog==='function')defFn(EP,'toggleAttribute',function(n,force){{
      const t=tagOf(this);
      if(setHas(FRAME_TAGS,t)){{
        const sk=NStr(n),kl=strLower(sk);
        if(kl==='sandbox'){{neutralizeFrame(this);return true;}}
        if(kl==='srcdoc'||kl==='src'||kl==='data'){{neutralizeFrame(this);return false;}}
        return arguments.length>1?callFn(oTog,this,sk,force):callFn(oTog,this,sk);
      }}
      if(t==='a'||t==='area'){{
        const sk=NStr(n);
        if(strLower(sk)==='ping'){{remAttr(this,'ping');return false;}}
        return arguments.length>1?callFn(oTog,this,sk,force):callFn(oTog,this,sk);
      }}
      return arguments.length>1?callFn(oTog,this,n,force):callFn(oTog,this,n);
    }});
    for(const k of ['setAttributeNode','setAttributeNodeNS']){{
      const orig=EP[k];if(typeof orig!=='function')continue;
      defFn(EP,k,function(a){{
        if(a&&getAttrName&&getAttrVal&&setHas(GUARD_TAGS,tagOf(this))&&shouldBlockAttr(this,getAttrName(a),getAttrVal(a)))return null;
        return callFn(orig,this,a);
      }});
    }}
    const ad=getDesc(EP,'attributes');
    if(ad?.get){{const og=ad.get;try{{defProp(EP,'attributes',{{get:function(){{const m=callFn(og,this);if(m&&setHas(GUARD_TAGS,tagOf(this)))wmSet(attrMapOwners,m,this);return m;}},enumerable:ad.enumerable,configurable:false}});}}catch{{}}}}
  }}
  const NMP=win.NamedNodeMap?.prototype;
  if(NMP){{
    for(const k of ['setNamedItem','setNamedItemNS']){{
      const orig=NMP[k];if(typeof orig!=='function')continue;
      defFn(NMP,k,function(a){{
        const el=wmGet(attrMapOwners,this);
        if(el&&a&&getAttrName&&getAttrVal&&shouldBlockAttr(el,getAttrName(a),getAttrVal(a)))return null;
        return callFn(orig,this,a);
      }});
    }}
    const oRni=NMP.removeNamedItem,oRniNs=NMP.removeNamedItemNS;
    if(typeof oRni==='function')defFn(NMP,'removeNamedItem',function(n){{
      const el=wmGet(attrMapOwners,this);
      if(el&&setHas(FRAME_TAGS,tagOf(el))){{const sk=NStr(n);if(strLower(sk)==='sandbox'){{neutralizeFrame(el);return null;}}return callFn(oRni,this,sk);}}
      return callFn(oRni,this,n);
    }});
    if(typeof oRniNs==='function')defFn(NMP,'removeNamedItemNS',function(ns,n){{
      const el=wmGet(attrMapOwners,this);
      if(el&&setHas(FRAME_TAGS,tagOf(el))){{const sk=NStr(n);if(strLower(sk)==='sandbox'){{neutralizeFrame(el);return null;}}return callFn(oRniNs,this,ns,sk);}}
      return callFn(oRniNs,this,ns,n);
    }});
  }}
  if(AP&&getAttrOwner&&getAttrName){{
    const wrapAttrVal=(k,P)=>{{
      const d=P&&getDesc(P,k);if(!d?.set)return;const os=d.set;
      try{{defProp(P,k,{{get:d.get,set:function(v){{
        if(P===AP||nodeTypeOf(this)===2){{
          const el=getAttrOwner(this);
          if(el&&setHas(GUARD_TAGS,tagOf(el))){{const sv=v===null&&k!=='value'?'':NStr(v);if(shouldBlockAttr(el,getAttrName(this),sv))return;return callFn(os,this,sv);}}
        }}
        return callFn(os,this,v);
      }},enumerable:d.enumerable,configurable:false}});}}catch{{}}
    }};
    wrapAttrVal('value',AP);
    wrapAttrVal('nodeValue',NP);
    wrapAttrVal('textContent',NP);
  }}
  if(NP){{
    for(const k of ['appendChild','insertBefore']){{
      const orig=NP[k];if(typeof orig!=='function')continue;
      defFn(NP,k,function(ch,ref){{if(scrubTree(ch))return ch;return k==='appendChild'?callFn(orig,this,ch):callFn(orig,this,ch,ref);}});
    }}
    const oRep=NP.replaceChild;
    if(typeof oRep==='function')defFn(NP,'replaceChild',function(ch,old){{
      if(scrubTree(ch)){{if(old&&origRemChild&&getParent(old)===this)origRemChild(this,old);return old;}}
      return callFn(oRep,this,ch,old);
    }});
  }}
  const prependArg=(first,rest)=>{{
    const a=objCreate(null);a[0]=first;
    for(let i=0;i<rest.length;i++)a[i+1]=rest[i];
    a.length=rest.length+1;
    return a;
  }};
  const wrapNodeSet=(P,prop)=>{{
    const d=P&&getDesc(P,prop);if(!d?.set)return;const os=d.set;
    try{{defProp(P,prop,{{get:d.get,set:function(v){{if(v&&scrubTree(v))return;return callFn(os,this,v);}},enumerable:d.enumerable,configurable:false}});}}catch{{}}
  }};
  for(const P of [EP,DP,DFP,SRP,win.CharacterData?.prototype,win.DocumentType?.prototype]){{
    if(!P)continue;
    for(const k of ['append','prepend','before','after','replaceWith','replaceChildren']){{
      if(!hasOwn(P,k))continue;const orig=P[k];if(typeof orig!=='function')continue;
      defFn(P,k,function(...nodes){{
        const kept=objCreate(null);let kn=0;
        for(let i=0;i<nodes.length;i++){{if(!scrubTree(nodes[i]))kept[kn++]=nodes[i];}}
        kept.length=kn;
        return applyFn(orig,this,kept);
      }});
    }}
    if(hasOwn(P,'moveBefore')&&typeof P.moveBefore==='function'){{
      const orig=P.moveBefore;defFn(P,'moveBefore',function(ch,ref){{if(scrubTree(ch))return;return callFn(orig,this,ch,ref);}});
    }}
  }}
  if(EP&&typeof EP.insertAdjacentElement==='function'){{
    const orig=EP.insertAdjacentElement;defFn(EP,'insertAdjacentElement',function(pos,el){{if(scrubTree(el))return null;return callFn(orig,this,pos,el);}});
  }}
  for(const P of [win.HTMLSelectElement?.prototype,win.HTMLOptionsCollection?.prototype]){{
    if(P&&typeof P.add==='function'){{
      const orig=P.add;defFn(P,'add',function(el,before){{if(scrubTree(el))return;return arguments.length>1?callFn(orig,this,el,before):callFn(orig,this,el);}});
    }}
  }}
  for(const k of ['caption','tHead','tFoot'])wrapNodeSet(win.HTMLTableElement?.prototype,k);
  wrapNodeSet(DP,'body');
  const RP=win.Range?.prototype;
  if(RP){{
    for(const k of ['insertNode','surroundContents']){{
      const orig=RP[k];if(typeof orig==='function')defFn(RP,k,function(n){{if(scrubTree(n))return;return callFn(orig,this,n);}});
    }}
    if(typeof RP.createContextualFragment==='function'){{
      const orig=RP.createContextualFragment;defFn(RP,'createContextualFragment',function(v){{const f=callFn(orig,this,v);if(f)scrubTree(f);return f;}});
    }}
  }}
  const DPP=win.DOMParser?.prototype;
  if(DPP&&typeof DPP.parseFromString==='function'){{
    const orig=DPP.parseFromString;defFn(DPP,'parseFromString',function(s,type){{const d=callFn(orig,this,NStr(s),type);if(d)scrubTree(d);return d;}});
  }}
  const XP=win.XSLTProcessor?.prototype;
  if(XP){{
    for(const k of ['transformToDocument','transformToFragment']){{
      const orig=XP[k];if(typeof orig==='function')defFn(XP,k,function(...args){{const r=applyFn(orig,this,args);if(r)scrubTree(r);return r;}});
    }}
  }}
  let inertDoc=null;
  const cleanHtml=(ctx,raw,forceOpen)=>{{
    const s=raw===null?'':NStr(raw);
    if(!reTest(HTML_SINK_RE,s)&&!(forceOpen&&reTest(OPEN_TAG_RE,s)))return s;
    if(!origCreateHtmlDoc||!origCreateElNs||!origInnerSet||!origInnerGet||!origDocImpl)return '';
    if(!inertDoc)inertDoc=origCreateHtmlDoc(origDocImpl,'');
    const isEl=nodeTypeOf(ctx)===1,ns=(isEl&&getNs&&getNs(ctx))||HTML_NS,ln=(isEl&&getLocalName&&getLocalName(ctx))||'div';
    let cur=s;
    for(let pass=0;pass<2;pass++){{
      const host=origCreateElNs(inertDoc,ns,ln);
      origInnerSet(host,cur);
      scrubTree(host);
      const next=origInnerGet(host);
      if(next===cur||!reTest(HTML_SINK_RE,next))return next;
      cur=next;
    }}
    return cur;
  }};
  const scrubIfForeignDoc=(t)=>{{if(t&&t!==doc&&getOwnerDoc&&getOwnerDoc(t)!==doc)scrubTree(t);}};
  for(const P of [EP,SRP]){{
    if(!P)continue;
    const id=getDesc(P,'innerHTML');
    if(id?.set){{const os=id.set;try{{defProp(P,'innerHTML',{{get:id.get,set:function(v){{const r=callFn(os,this,cleanHtml(this,v,false));scrubIfForeignDoc(this);return r;}},enumerable:id.enumerable,configurable:false}});}}catch{{}}}}
    for(const k of ['setHTMLUnsafe','setHTML']){{
      if(hasOwn(P,k)&&typeof P[k]==='function'){{
        const orig=P[k];defFn(P,k,function(v,...rest){{const r=applyFn(orig,this,prependArg(cleanHtml(this,v,false),rest));scrubIfForeignDoc(this);return r;}});
      }}
    }}
  }}
  if(EP){{
    const od=getDesc(EP,'outerHTML');
    if(od?.set){{const os=od.set;try{{defProp(EP,'outerHTML',{{get:od.get,set:function(v){{const p=getParent(this),r=callFn(os,this,cleanHtml(p,v,false));scrubIfForeignDoc(p);return r;}},enumerable:od.enumerable,configurable:false}});}}catch{{}}}}
    if(typeof EP.insertAdjacentHTML==='function'){{
      const orig=EP.insertAdjacentHTML;defFn(EP,'insertAdjacentHTML',function(pos,v){{
        const ps=NStr(pos),pl=strLower(ps),ctx=(pl==='beforebegin'||pl==='afterend')?getParent(this):this;
        const r=callFn(orig,this,ps,cleanHtml(ctx,v,false));
        scrubIfForeignDoc(ctx);
        return r;
      }});
    }}
  }}
  const NMO=win.MutationObserver,MO_OPTS=objCreate(null);
  MO_OPTS.childList=true;MO_OPTS.subtree=true;MO_OPTS.attributes=true;
  Object.freeze(MO_OPTS);
  const obs=typeof NMO==='function'&&mrType&&mrTarget&&mrAdded&&nlLen&&nlItem?new NMO((recs)=>{{
    for(let i=0;i<recs.length;i++){{
      const r=recs[i];
      if(mrType(r)==='attributes')scrubEl(mrTarget(r));
      else{{const an=mrAdded(r),m=nlLen(an);for(let j=0;j<m;j++)scrubTree(nlItem(an,j));}}
    }}
  }}):null;
  const moObserve=obs?bindFn(NMO.prototype,'observe'):null;
  const observeRoot=(t)=>{{if(obs&&moObserve&&t)try{{moObserve(obs,t,MO_OPTS);}}catch{{}}}};
  if(EP&&typeof EP.attachShadow==='function'){{
    const orig=EP.attachShadow;defFn(EP,'attachShadow',function(init){{
      const sr=callFn(orig,this,init);wmSet(shadows,this,sr);observeRoot(sr);return sr;
    }});
  }}
  if(win.Document){{
    for(const k of ['parseHTMLUnsafe','parseHTML']){{
      if(typeof win.Document[k]==='function'){{
        const orig=win.Document[k];defFn(win.Document,k,function(v,...rest){{
          const d=applyFn(orig,this,prependArg(cleanHtml(null,v,false),rest));
          if(d)scrubTree(d);
          return d;
        }});
      }}
    }}
  }}
  if(DP){{
    for(const k of ['setHTMLUnsafe','setHTML']){{
      if(hasOwn(DP,k)&&typeof DP[k]==='function'){{
        const orig=DP[k];defFn(DP,k,function(v,...rest){{
          const r=applyFn(orig,this,prependArg(cleanHtml(null,v,false),rest));
          try{{scrubTree(this);observeRoot(this);}}catch{{}}
          return r;
        }});
      }}
    }}
    if(typeof DP.execCommand==='function'){{
      const orig=DP.execCommand;defFn(DP,'execCommand',function(cmd,ui,val){{
        const sc=NStr(cmd);
        if(strLower(sc)==='inserthtml')return callFn(orig,this,sc,ui,cleanHtml(null,val===undefined?'':val,false));
        return arguments.length>=3?callFn(orig,this,sc,ui,val):arguments.length===2?callFn(orig,this,sc,ui):callFn(orig,this,sc);
      }});
    }}
    if(typeof DP.open==='function'){{
      const orig=DP.open;defFn(DP,'open',function(...args){{
        const r=applyFn(orig,this,args);observeRoot(this);return r;
      }});
    }}
    for(const k of ['write','writeln']){{
      const orig=DP[k];if(typeof orig!=='function')continue;
      defFn(DP,k,function(...args){{
        let s='';for(let i=0;i<args.length;i++)s+=NStr(args[i]);
        const r=callFn(orig,this,cleanHtml(null,s,true));
        try{{scrubTree(this);observeRoot(this);}}catch{{}}
        return r;
      }});
    }}
  }}
  scrubTree(doc);
  observeRoot(doc);
  win.addEventListener('DOMContentLoaded',()=>{{scrubTree(doc);}},{{once:true}});
}}
let port=null,fid='',caps=Object.freeze({{capabilities:Object.freeze([]),tainted:true}}),curTheme=null,curParams=null,curAvail=null,rseq=0,mseq=0,readySent=false,manualReady=false,resReady;
let IS_MAC=/mac|iphone|ipad|ipod/i.test((win.navigator?.platform??'')+' '+(win.navigator?.userAgent??''));
const DEF_CHORDS='F6 Shift+F6 Escape Mod+Period Mod+Comma Mod+Shift+p Mod+Shift+f Mod+p Mod+1 Mod+2 Mod+3 Mod+4 Mod+5 Mod+6 Mod+7 Mod+8 Mod+9'.split(' ');
const SPUNCT=new Set('?!@#$%^&*()_+{{}}|:"<>~'),KEY_MAP=Object.assign(Object.create(null),{{'.':'Period',',':'Comma','/':'Slash','\\':'Backslash',';':'Semicolon',"'":'Quote','`':'Backquote','-':'Minus','=':'Equal','[':'BracketLeft',']':'BracketRight',' ':'Space',escape:'Escape',enter:'Enter',tab:'Tab',space:'Space',backspace:'Backspace',delete:'Delete',insert:'Insert',home:'Home',end:'End',pageup:'PageUp',pagedown:'PageDown',arrowup:'ArrowUp',arrowdown:'ArrowDown',arrowleft:'ArrowLeft',arrowright:'ArrowRight'}});
const MOD_KEYS=new Set('Control Shift Alt Meta AltGraph CapsLock NumLock ScrollLock Fn Hyper Super OS Compose'.split(' '));
let escChords=new Set(DEF_CHORDS);
const setChords=(list)=>{{
  if(!Array.isArray(list))return;
  const s=new Set(['F6','Shift+F6','Escape','Mod+Period']);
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

pub(crate) fn render_frame_document_with_base_path(spec: &FrameDocumentSpec<'_>, base_path: &str) -> String {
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
    let src_html = sanitize_frame_html(spec.src_html, Some(spec.origin));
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
  <meta http-equiv=\"x-dns-prefetch-control\" content=\"off\">\n\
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

fn validate_frame_mint_inner(
    headers: &HeaderMap, req: FrameMintRequest, trust_fwd: bool, require_origin: bool,
) -> Result<(ValidatedStaticFrameMint, Option<String>), (StatusCode, String)> {
    let mut sites = headers.get_all("sec-fetch-site").iter();
    if let Some(first) = sites.next() {
        let all_ok = std::iter::once(first).chain(sites)
            .all(|v| v.to_str().is_ok_and(|s| s.trim().eq_ignore_ascii_case("same-origin")));
        if !all_ok { return Err((StatusCode::FORBIDDEN, "cross-site frame mint rejected".into())); }
    } else if require_origin {
        return Err((StatusCode::FORBIDDEN, "same-origin Sec-Fetch-Site required".into()));
    }
    let origin = resolve_request_origin_with(headers, trust_fwd).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    match crate::auth::parse_single_origin_header(headers) {
        Ok(Some(h)) if !normalize_origin_header(h).eq_ignore_ascii_case(&origin) => return Err((StatusCode::FORBIDDEN, "origin mismatch".into())),
        Ok(None) if require_origin => return Err((StatusCode::FORBIDDEN, "same-origin Origin header required".into())),
        Err(_) => return Err((StatusCode::FORBIDDEN, "origin mismatch".into())),
        _ => {}
    }
    let protocol = FrameProtocol::resolve(req.protocol.as_deref(), req.src_url.as_deref()).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let title = req.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Sandboxed frame").to_string();
    if title.len() > MAX_FRAME_TITLE_BYTES || title.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err((StatusCode::BAD_REQUEST, "invalid frame title".into()));
    }
    let src_html = req.src_html.unwrap_or_default();
    let src_module = req.src_module.filter(|m| !m.is_empty());
    if src_html.len().saturating_add(src_module.as_ref().map_or(0, String::len)) > MAX_FRAME_SOURCE_BYTES {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "frame source exceeds 256 KiB".into()));
    }
    let raw_src_url = req.src_url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
    Ok((ValidatedStaticFrameMint { origin, protocol, title, src_html, src_module }, raw_src_url))
}

/// Returns `true` only when `rel_path` carries a 32-hex `<cap>` segment in
/// `/plugin-assets/<plugin>/<sha16>/<cap>/{*rest}` or `/user-assets/<sha16>/<cap>/{*rest}`,
/// leaving uncapped `/plugin-assets/<plugin>/<sha16>/*` and `/user-assets/<sha16>/*` behind
/// `auth_middleware`.
pub(crate) fn is_cap_scoped_asset_path(rel_path: &str) -> bool {
    if let Some(tail) = rel_path.strip_prefix("/plugin-assets/") {
        let mut p = tail.splitn(4, '/');
        return matches!((p.next(), p.next(), p.next(), p.next()), (Some(_), Some(_), Some(c), Some(_)) if is_hex128(c));
    }
    if let Some(tail) = rel_path.strip_prefix("/user-assets/") {
        let mut p = tail.splitn(3, '/');
        return matches!((p.next(), p.next(), p.next()), (Some(_), Some(c), Some(_)) if is_hex128(c));
    }
    false
}

pub(crate) fn parse_cap_asset_path(rel_path: &str) -> Option<(FrameAssetScope, String, Vec<String>, &'static str)> {
    let (scope, cap, rel_segs) = if rel_path.starts_with("/plugin-assets/") {
        let segs = parse_strict_prefixed_path(rel_path, "/plugin-assets/")?;
        if segs.len() < 4 || !is_hex128(&segs[2]) { return None; }
        (FrameAssetScope::Plugin { plugin: segs[0].clone(), sha16: segs[1].clone() }, segs[2].clone(), segs[3..].to_vec())
    } else if rel_path.starts_with("/user-assets/") {
        let segs = parse_strict_prefixed_path(rel_path, "/user-assets/")?;
        if segs.len() < 3 || !is_hex128(&segs[1]) { return None; }
        (FrameAssetScope::User { sha16: segs[0].clone() }, segs[1].clone(), segs[2..].to_vec())
    } else { return None; };
    scope.validate().ok()?;
    let mime = strict_asset_mime(rel_segs.last()?.as_str())?;
    Some((scope, cap, rel_segs, mime))
}

pub(crate) fn stamp_cap_asset_headers(h: &mut HeaderMap) {
    stamp_public_cors_headers(h);
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_ASSET_CSP));
}

fn verify_cap_asset_origin(headers: &HeaderMap, trust_fwd: bool) -> Result<String, ()> {
    let req_origin = resolve_request_origin_with(headers, trust_fwd).map_err(|_| ())?;
    let hdr_origin = crate::auth::parse_single_origin_header(headers).map_err(|_| ())?;
    if let Some(h) = hdr_origin {
        let t = h.trim();
        if t != "null" && !normalize_origin_header(t).eq_ignore_ascii_case(&req_origin) { return Err(()); }
    }
    Ok(req_origin)
}


pub(crate) fn frame_err(status: StatusCode, msg: &'static str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], msg).into_response()
}

pub(crate) struct ValidatedStaticFrameMint { pub origin: String, pub protocol: FrameProtocol, pub title: String, pub src_html: String, pub src_module: Option<String> }

pub(crate) fn validate_static_frame_mint(headers: &HeaderMap, req: FrameMintRequest, trust_fwd: bool) -> Result<(ValidatedStaticFrameMint, Option<String>), (StatusCode, String)> {
    validate_frame_mint_inner(headers, req, trust_fwd, true)
}

fn register_frame_inner(frames: &FrameRegistry, principal: String, mint: ValidatedStaticFrameMint, src_url: Option<String>, cap_prefix: Option<String>, base_path: &str) -> Result<Response, (StatusCode, String)> {
    let cap = mint_hex128().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let init_nonce = mint_hex128().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let now = Instant::now();
    frames.insert(cap.clone(), PendingFrame { principal, origin: mint.origin, title: mint.title, protocol: mint.protocol, init_nonce: init_nonce.clone(), src_html: mint.src_html, src_module: mint.src_module, src_url, cap_prefix, expires_at: now + FRAME_CAP_TTL }, now);
    let mut resp = (StatusCode::CREATED, Json(FrameMintResponse { url: format!("{base_path}/api/frame/{cap}"), cap, init_nonce, protocol: mint.protocol })).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(resp)
}

pub(crate) fn register_static_frame(frames: &FrameRegistry, mint: ValidatedStaticFrameMint, src_url: Option<String>, cap_prefix: Option<String>, base_path: &str) -> Result<Response, (StatusCode, String)> {
    register_frame_inner(frames, "static-ui".into(), mint, src_url, cap_prefix, base_path)
}

fn take_verified_frame_cap(frames: &FrameRegistry, method: &Method, headers: &HeaderMap, cap: &str, trust_fwd: bool) -> Result<PendingFrame, Box<Response>> {
    if *method != Method::GET { return Err(Box::new(frame_err(StatusCode::METHOD_NOT_ALLOWED, "GET required"))); }
    if headers.get_all("sec-fetch-dest").iter().any(|v| !v.to_str().is_ok_and(|s| s.trim().eq_ignore_ascii_case("iframe"))) {
        return Err(Box::new(frame_err(StatusCode::FORBIDDEN, "iframe destination required")));
    }
    if headers.get_all("sec-fetch-site").iter().any(|v| !v.to_str().is_ok_and(|s| s.trim().eq_ignore_ascii_case("same-origin"))) {
        return Err(Box::new(frame_err(StatusCode::FORBIDDEN, "same-origin parent required")));
    }
    let Ok(req_origin) = resolve_request_origin_with(headers, trust_fwd) else { return Err(Box::new(frame_err(StatusCode::BAD_REQUEST, "invalid Host header"))); };
    let Some(entry) = frames.take(cap, Instant::now()) else { return Err(Box::new(frame_err(StatusCode::NOT_FOUND, "frame capability not found or expired"))); };
    if entry.origin != req_origin { return Err(Box::new(frame_err(StatusCode::FORBIDDEN, "frame origin mismatch"))); }
    Ok(entry)
}

fn render_frame_cap_response(entry: PendingFrame, base_path: &str, manifest: &AssetManifest) -> Response {
    let Ok(nonce) = CspNonce::generate() else { return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "nonce generation failed"); };
    let ns = nonce.to_string();
    let Ok(csp) = build_frame_csp_with_base_path(entry.protocol, &ns, &entry.origin, base_path, &manifest.asset_manifest_hash, entry.cap_prefix.as_deref()) else {
        return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "invalid frame CSP");
    };
    let Ok(csp_hdr) = HeaderValue::from_str(&csp) else { return frame_err(StatusCode::INTERNAL_SERVER_ERROR, "invalid frame CSP header"); };
    let html = render_frame_document_with_base_path(&FrameDocumentSpec { origin: &entry.origin, manifest, csp_nonce: &ns, init_nonce: &entry.init_nonce, protocol: entry.protocol, title: &entry.title, src_html: &entry.src_html, src_module: entry.src_module.as_deref(), src_url: entry.src_url.as_deref() }, base_path);
    let len = html.len();
    let mut resp = Response::new(Body::from(html));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hdr);
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(
        HeaderName::from_static("x-dns-prefetch-control"),
        HeaderValue::from_static(DNS_PREFETCH_CONTROL_OFF),
    );
    h.insert(HeaderName::from_static("permissions-policy"), HeaderValue::from_static(PERMISSIONS_POLICY));
    resp
}

pub(crate) fn serve_static_frame_cap(frames: &FrameRegistry, method: &Method, headers: &HeaderMap, cap: &str, base_path: &str, manifest: &AssetManifest, trust_fwd: bool) -> Response {
    match take_verified_frame_cap(frames, method, headers, cap, trust_fwd) {
        Ok(entry) => render_frame_cap_response(entry, base_path, manifest),
        Err(resp) => *resp,
    }
}

pub(crate) struct StaticCapAsset { pub scope: FrameAssetScope, pub cap: String, pub rel_segs: Vec<String>, pub mime: &'static str, pub req_origin: String }

pub(crate) fn verify_static_cap_asset(frames: &FrameRegistry, method: &Method, headers: &HeaderMap, rel_path: &str, trust_fwd: bool) -> Result<StaticCapAsset, Box<Response>> {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) { return Err(Box::new(frame_err(StatusCode::METHOD_NOT_ALLOWED, "GET, HEAD, or OPTIONS required"))); }
    let Some((scope, cap, rel_segs, mime)) = parse_cap_asset_path(rel_path) else { return Err(Box::new(frame_err(StatusCode::NOT_FOUND, "not found"))); };
    let Ok(req_origin) = verify_cap_asset_origin(headers, trust_fwd) else { return Err(Box::new(frame_err(StatusCode::NOT_FOUND, "not found"))); };
    if !frames.verify_asset_cap(&cap, &req_origin, &scope) { return Err(Box::new(frame_err(StatusCode::NOT_FOUND, "not found"))); }
    Ok(StaticCapAsset { scope, cap, rel_segs, mime, req_origin })
}

pub(crate) fn cap_asset_options_response() -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NO_CONTENT;
    let h = resp.headers_mut();
    stamp_cap_asset_headers(h);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, HEAD, OPTIONS"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("If-None-Match"));
    h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    resp
}

pub(crate) fn render_static_frame_template(raw: &[u8]) -> Result<Response, StatusCode> {
    let tpl = std::str::from_utf8(raw).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let ns = CspNonce::generate().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?.to_string();
    let csp = HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self' 'nonce-{ns}'; style-src 'self' 'nonce-{ns}'; img-src data:; font-src data:; connect-src 'none'; worker-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors 'self'"
    )).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let body = sanitize_frame_html(&tpl.replace("__IMP_CSP_NONCE__", &ns), None);
    let mut resp = Response::new(Body::from(body));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CONTENT_SECURITY_POLICY, csp);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(
        HeaderName::from_static("x-dns-prefetch-control"),
        HeaderValue::from_static(DNS_PREFETCH_CONTROL_OFF),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(HeaderName::from_static("permissions-policy"), HeaderValue::from_static(PERMISSIONS_POLICY));
    h.insert(HeaderName::from_static("cross-origin-resource-policy"), HeaderValue::from_static("same-origin"));
    Ok(resp)
}

pub(crate) fn build_static_asset_manifest<'a>(ui_version: &str, hash: &str, candidate_jsons: [&Option<Vec<u8>>; 2], embedded_entries: impl Iterator<Item = (&'a str, &'a [u8])>) -> AssetManifest {
    use crate::asset_pack::{try_embedded_ui_assets_bundle, AssetManifestEntry};
    use sha2::{Digest, Sha256};
    for bytes in candidate_jsons.into_iter().flatten() { if let Ok(m) = serde_json::from_slice::<AssetManifest>(bytes) { return m; } }
    if !is_sha16(hash) { if let Some(b) = try_embedded_ui_assets_bundle() { if let Ok(m) = serde_json::from_str::<AssetManifest>(b.manifest_json) { return m; } } }
    let eff_hash = if is_sha16(hash) { hash } else { "0000000000000000" };
    let prefix = format!("assets/{eff_hash}/");
    let mut assets = BTreeMap::new();
    for (k, b) in embedded_entries {
        if let Some(logical) = k.strip_prefix(&prefix).filter(|l| !is_frame_excluded_ui_asset(l)) {
            let sha256 = hex::encode(Sha256::digest(b));
            assets.insert(logical.to_string(), AssetManifestEntry { sha16: sha256[..16].to_string(), sha256, bytes: b.len() as u64, gzip_bytes: b.len() as u64, mime: strict_asset_mime(logical).unwrap_or("application/octet-stream").to_string() });
        }
    }
    AssetManifest { schema_version: 1, asset_manifest_hash: eff_hash.into(), ui_version: ui_version.into(), theme_bootstrap: String::new(), assets }
}

pub(crate) fn is_static_frame_core_asset_path(raw: &str, base_path: &str, manifest_hash: &str) -> Option<(String, Vec<String>)> {
    let u = raw.trim();
    if u.is_empty() || u.len() > MAX_FRAME_URL_BYTES || u.bytes().any(|b| b <= 0x20 || b >= 0x7f) { return None; }
    let rel_u = strip_base_path(u, base_path).unwrap_or(u);
    let (sha16, logical) = rel_u.strip_prefix("/assets/")?.split_once('/')?;
    if sha16 == manifest_hash && logical.starts_with("ui/") && !logical.starts_with("ui/gallery/") && is_module_ext(logical) && is_clean_rel_path(logical) && !is_frame_excluded_ui_asset(logical) {
        return Some((logical.to_string(), std::iter::once("assets".to_string()).chain(parse_strict_prefixed_path(rel_u, "/assets/")?).collect()));
    }
    None
}

pub(crate) fn finalize_static_frame_scoped_src_url(frames: &FrameRegistry, scope: &FrameAssetScope, existing_cap: Option<String>, rel: &str, origin: &str, base_path: &str) -> Result<(Option<String>, Option<String>), (StatusCode, String)> {
    let cap = match existing_cap {
        Some(c) if frames.verify_asset_cap(&c, origin, scope) => c,
        Some(_) => return Err((StatusCode::BAD_REQUEST, "invalid or expired frame asset capability".into())),
        None => frames.mint_asset_cap("static-ui", origin, scope.clone()).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
    };
    let prefix = scope.cap_prefix(&cap);
    validate_cap_prefix(&prefix).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok((Some(format!("{origin}{base_path}{prefix}{rel}")), Some(prefix)))
}

/// Default maximum `CommitOp`s per scoped `frame.state('commit')` batch (`specs/packages.md` §4.5.2).
pub const DEFAULT_FRAME_COMMIT_OPS: usize = 32;
/// Hard ceiling on `CommitOp`s and `Precondition`s per `frame.state('commit')` batch.
pub const MAX_FRAME_COMMIT_OPS: usize = 64;
/// Maximum direct `inbox:` `EmitEvent` operations per `frame.state('commit')` batch (matches W2.8).
pub const MAX_FRAME_INBOX_EMITS: usize = 32;
const DEFAULT_FRAME_APPROVAL_TTL_MS: i64 = 300_000;
const MAX_FRAME_COMMAND_TIMEOUT_MS: u64 = 600_000;

const PROTECTED_ID_PREFIXES: &[&str] = &["policy", "ac.reclassify", "ac.protocol", "store_members"];
const APPROVAL_ID_PREFIXES: &[&str] = &["approval", "inbox"];
const FORGED_APPROVAL_KEYS: &[&str] =
    &["approval", "approval_ref", "approved_by", "approved_at_ms", "confirmed"];
const FORGED_EXEC_KEYS: &[&str] = &[
    "claimed_by",
    "fencing_token",
    "started_at_ms",
    "finished_at_ms",
    "result",
    "error",
    "status",
];
const TARGET_PARAM_KEYS: &[&str] = &[
    "target_id",
    "targetId",
    "target",
    "node_id",
    "nodeId",
    "scope_id",
    "scopeId",
    "winner_id",
    "candidate_id",
    "id",
];

/// Deterministic rejection codes for `frame.state('commit')` (`specs/packages.md` §4.5.2, `T-PKG-10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameCommitErrorCode {
    #[serde(rename = "E_CAP_DENIED")]
    CapDenied,
    #[serde(rename = "E_CONFIRM_REQUIRED")]
    ConfirmRequired,
    #[serde(rename = "E_INVALID_ARGS")]
    InvalidArgs,
    #[serde(rename = "E_OVERSIZE")]
    Oversize,
    #[serde(rename = "E_BUSY")]
    Busy,
    #[serde(rename = "E_STORE_REJECTED")]
    StoreRejected,
}

impl FrameCommitErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CapDenied => "E_CAP_DENIED",
            Self::ConfirmRequired => "E_CONFIRM_REQUIRED",
            Self::InvalidArgs => "E_INVALID_ARGS",
            Self::Oversize => "E_OVERSIZE",
            Self::Busy => "E_BUSY",
            Self::StoreRejected => "E_STORE_REJECTED",
        }
    }
}

/// Fail-closed error returned before (or on `StoreRejected`, by) `Store` commit execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCommitError {
    pub code: FrameCommitErrorCode,
    pub message: String,
}

impl FrameCommitError {
    fn new(code: FrameCommitErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    fn cap(msg: impl Into<String>) -> Self { Self::new(FrameCommitErrorCode::CapDenied, msg) }
    fn confirm(msg: impl Into<String>) -> Self { Self::new(FrameCommitErrorCode::ConfirmRequired, msg) }
    fn invalid(msg: impl Into<String>) -> Self { Self::new(FrameCommitErrorCode::InvalidArgs, msg) }
    fn oversize(msg: impl Into<String>) -> Self { Self::new(FrameCommitErrorCode::Oversize, msg) }
}

impl std::fmt::Display for FrameCommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for FrameCommitError {}

/// Server-derived capability, ring, and namespace policy enforced on `frame.state('commit')`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameCommitPolicy {
    pub ring: FrameTrustRing,
    pub namespace: String,
    #[serde(default)]
    pub package_name: Option<String>,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub emit_allow: Vec<String>,
    #[serde(default)]
    pub protocol_refs: Vec<String>,
    #[serde(default)]
    pub declared_doors: BTreeMap<String, FrameDoorClass>,
    #[serde(default)]
    pub gated_moves: BTreeSet<String>,
    #[serde(default)]
    pub max_ops: Option<usize>,
}

/// Borrowed `frame.state('commit')` input crossing the `<imp-frame>` host boundary.
#[derive(Debug, Clone, Copy)]
pub struct FrameCommitRequest<'a> {
    pub store_id: &'a str,
    pub store_uid: Option<&'a str>,
    pub client_op_id: &'a str,
    pub preconditions: &'a [Precondition],
    pub ops: &'a [CommitOp],
}

/// Kind of `one_way` action requiring a host-rendered `<imp-confirm-gate>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameConfirmKind {
    AgentCommand,
    ProtocolMove,
}

/// Host-derived metadata (never iframe-supplied display labels) for `<imp-confirm-gate>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameConfirmRequirement {
    pub kind: FrameConfirmKind,
    pub op_index: usize,
    pub node_id: String,
    pub op: String,
    pub effective_door: FrameDoorClass,
    pub params_sha256: String,
    pub canonical_params: String,
    pub namespace: String,
    pub package_name: String,
    pub ring: FrameTrustRing,
    pub store_id: String,
    pub store_uid: Option<String>,
    pub target_id: Option<String>,
    pub expires_at_ms: Option<i64>,
}

/// `ac.scope` snapshot binding verified directly against `Store` before committing an `ac.move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameMoveScopeCheck {
    pub scope_node_id: String,
    pub protocol_ref: String,
}

/// `Store`-fetched target node copy for the host `<imp-confirm-gate>` (never guest-supplied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameConfirmTarget {
    pub id: String,
    pub title: Option<String>,
    pub summary: Option<String>,
}

/// Outcome of validating a `frame.state('commit')` batch before host confirmation.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameCommitDecision {
    Allow {
        ops: Vec<CommitOp>,
        preconditions: Vec<Precondition>,
        moves: Vec<FrameMoveScopeCheck>,
    },
    RequiresConfirm {
        requirement: Box<FrameConfirmRequirement>,
        ops: Vec<CommitOp>,
        preconditions: Vec<Precondition>,
        moves: Vec<FrameMoveScopeCheck>,
    },
}

/// Explicit host-brokered `<imp-confirm-gate>` approval produced from an `isTrusted` human gesture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFrameApproval {
    pub approved_by: String,
    pub approved_at_ms: i64,
    pub node_id: String,
    pub op: String,
    pub params_sha256: String,
    pub is_trusted: bool,
}

/// Sanitized, scope-checked, and (when `one_way`) approval-attached commit batch ready for `Store`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthorizedFrameCommit {
    pub ops: Vec<CommitOp>,
    pub preconditions: Vec<Precondition>,
    pub moves: Vec<FrameMoveScopeCheck>,
    pub approval_ref: Option<String>,
    pub required_confirm: bool,
}

/// Deterministic sorted-key canonical JSON matching `impromptu_store::sha256_hex_json` and
/// `@imp/core/commands`'s `sha256HexCanonicalJson`.
pub fn canonical_frame_json(val: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Ok(ek) = serde_json::to_string(k) {
                        out.push_str(&ek);
                    }
                    out.push(':');
                    write(&map[k], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => {
                if let Ok(enc) = serde_json::to_string(other) {
                    out.push_str(&enc);
                }
            }
        }
    }
    let mut out = String::new();
    write(val, &mut out);
    out
}

fn is_clean_frame_str(s: &str) -> bool {
    !s.is_empty() && s == s.trim() && !s.chars().any(char::is_control)
}

fn is_valid_frame_id(s: &str, allow_colon: bool, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-') || (allow_colon && b == b':')
        })
        && !s.split([':', '.']).any(is_proto_segment)
}

fn has_colon_prefix(s: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| s == *p || s.strip_prefix(p).is_some_and(|r| r.starts_with(':')))
}

fn protected_node_id(id: &str) -> Option<FrameCommitErrorCode> {
    let low = id.to_ascii_lowercase();
    if has_colon_prefix(&low, APPROVAL_ID_PREFIXES) {
        Some(FrameCommitErrorCode::ConfirmRequired)
    } else if has_colon_prefix(&low, PROTECTED_ID_PREFIXES) {
        Some(FrameCommitErrorCode::CapDenied)
    } else {
        None
    }
}

fn protected_tag(tag: &str) -> Option<FrameCommitErrorCode> {
    let low = tag.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "approval" | "status:approved" | "ac.approval" | "mpa.vote" | "approval_vote"
    ) || low.starts_with("approval:")
        || low.starts_with("ac.approval:")
    {
        Some(FrameCommitErrorCode::ConfirmRequired)
    } else if has_colon_prefix(&low, PROTECTED_ID_PREFIXES) {
        Some(FrameCommitErrorCode::CapDenied)
    } else {
        None
    }
}

fn is_protected_frame_table(table: &str) -> bool {
    if is_reserved_core_table(table) {
        return true;
    }
    matches!(
        table.trim().to_ascii_lowercase().as_str(),
        "store_members" | "policy" | "ac.reclassify" | "ac_reclassify" | "ac.protocol" | "ac_protocol"
    )
}

fn is_owned_tag(tag: &str, ns: &str) -> bool {
    tag == ns || tag.strip_prefix(ns).is_some_and(|r| r.starts_with(':') || r.starts_with('.'))
}

fn is_owned_node_id(id: &str, ns: &str) -> bool {
    id.strip_prefix(ns).and_then(|r| r.strip_prefix(':')).is_some_and(|r| !r.is_empty())
}

fn has_ns_cap(caps: &[String], base: &str, scope: &str, ns: &str, first_party: bool) -> bool {
    caps.iter().any(|c| {
        if c == base {
            return true;
        }
        let Some(rest) = c.strip_prefix(base).and_then(|r| r.strip_prefix(':')) else {
            return false;
        };
        (!ns.is_empty() && rest == ns)
            || rest == scope
            || (first_party
                && rest
                    .strip_suffix(":*")
                    .is_some_and(|p| scope.strip_prefix(p).is_some_and(|r| r.starts_with(':'))))
    })
}

fn match_frame_scope(
    list: &[String],
    target: &str,
    ns: &str,
    first_party: bool,
    allow_sub: bool,
) -> bool {
    list.iter().any(|w| {
        if w == target {
            return true;
        }
        if allow_sub
            && !is_wildcard_scope(w)
            && w.contains(':')
            && target.strip_prefix(w.as_str()).is_some_and(|r| r.starts_with(':'))
        {
            return true;
        }
        if first_party {
            if w.strip_suffix(":*")
                .is_some_and(|pfx| target.strip_prefix(pfx).is_some_and(|r| r.starts_with(':')))
            {
                return true;
            }
            if allow_sub && !ns.is_empty() && w == ns && is_owned_node_id(target, ns) {
                return true;
            }
        }
        false
    })
}

fn is_valid_emit_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && !s.ends_with('.')
        && !s.contains("..")
        && s != "inbox"
        && s != "channel"
        && b.iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn is_valid_owned_inbox(target: &str, ns: &str) -> bool {
    target
        .strip_prefix("inbox:")
        .and_then(|r| r.strip_prefix(ns))
        .and_then(|r| r.strip_prefix(':'))
        .is_some_and(AgentId::is_valid_str)
}

fn is_valid_frame_emit_pattern(pat: &str, ns: &str) -> bool {
    if !is_clean_frame_str(pat) || pat == "*" || pat.starts_with("node:") {
        return false;
    }
    if let Some(prefix) = pat.strip_suffix(".*") {
        return is_valid_emit_prefix(prefix);
    }
    if pat.starts_with("inbox:") {
        return pat == format!("inbox:{ns}:*") || is_valid_owned_inbox(pat, ns);
    }
    !pat.contains('*')
}

fn emit_matches_pattern(val: &str, pat: &str, ns: &str) -> bool {
    if let Some(prefix) = pat.strip_suffix(".*") {
        return val
            .strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|r| !r.is_empty());
    }
    if pat == format!("inbox:{ns}:*") {
        return is_valid_owned_inbox(val, ns);
    }
    val == pat
}

fn is_gated_action_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    let tail = low.rsplit('.').next().unwrap_or(&low);
    let hit = |s: &str| {
        matches!(
            s,
            "endorse"
                | "declassify"
                | "approve"
                | "approval_vote"
                | "mpa_vote"
                | "mpa.vote"
                | "judge"
        )
    };
    hit(&low) || hit(tail)
}

fn door_rank(d: FrameDoorClass) -> u8 {
    match d {
        FrameDoorClass::Read => 0,
        FrameDoorClass::TwoWay => 1,
        FrameDoorClass::OneWay => 2,
    }
}

fn effective_door(
    requested: FrameDoorClass,
    declared: Option<FrameDoorClass>,
    forced_one_way: bool,
) -> FrameDoorClass {
    if forced_one_way {
        return FrameDoorClass::OneWay;
    }
    let Some(dec) = declared else {
        return FrameDoorClass::OneWay;
    };
    if door_rank(dec) >= door_rank(requested) { dec } else { requested }
}

fn extract_target_id(params: &JsonMap<String, Value>) -> Option<String> {
    for key in TARGET_PARAM_KEYS {
        let Some(raw) = params.get(*key).and_then(Value::as_str) else {
            continue;
        };
        let trimmed = raw.trim();
        let id = trimmed.strip_prefix("node:").unwrap_or(trimmed);
        if is_valid_frame_id(id, true, 128)
            && !id.starts_with("node:")
            && protected_node_id(id).is_none()
        {
            return Some(id.to_string());
        }
    }
    None
}

fn dedup_tags(tags: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(tags.len());
    for t in tags {
        if seen.insert(t.as_str()) {
            out.push(t.clone());
        }
    }
    out
}

fn op_principal(op: &CommitOp) -> &str {
    match op {
        CommitOp::PutNode { owner, .. } => owner,
        CommitOp::PatchNode { actor, .. }
        | CommitOp::DeleteNode { actor, .. }
        | CommitOp::AddTags { actor, .. }
        | CommitOp::RemoveTags { actor, .. }
        | CommitOp::PutEdge { actor, .. }
        | CommitOp::DeleteEdge { actor, .. }
        | CommitOp::EmitEvent { actor, .. }
        | CommitOp::TablePut { actor, .. }
        | CommitOp::TablePatch { actor, .. }
        | CommitOp::TableDelete { actor, .. } => actor,
    }
}

fn bind_op_principal(op: &mut CommitOp, principal: &str) {
    let slot = match op {
        CommitOp::PutNode { owner, .. } => owner,
        CommitOp::PatchNode { actor, .. }
        | CommitOp::DeleteNode { actor, .. }
        | CommitOp::AddTags { actor, .. }
        | CommitOp::RemoveTags { actor, .. }
        | CommitOp::PutEdge { actor, .. }
        | CommitOp::DeleteEdge { actor, .. }
        | CommitOp::EmitEvent { actor, .. }
        | CommitOp::TablePut { actor, .. }
        | CommitOp::TablePatch { actor, .. }
        | CommitOp::TableDelete { actor, .. } => actor,
    };
    slot.clear();
    slot.push_str(principal);
}

fn sanitize_confirm_copy(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                )
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max_chars).collect()
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct ValidatedPolicy<'a> {
    policy: &'a FrameCommitPolicy,
    ns: &'a str,
    pkg_name: String,
    first_party: bool,
    writes: Vec<String>,
    reads: Vec<String>,
}

impl ValidatedPolicy<'_> {
    fn can_write(&self, target: &str, allow_sub: bool) -> bool {
        has_ns_cap(&self.policy.capabilities, "state.write", target, self.ns, self.first_party)
            && match_frame_scope(&self.writes, target, self.ns, self.first_party, allow_sub)
    }

    fn can_read(&self, target: &str, cap_ns: &str, allow_sub: bool) -> bool {
        has_ns_cap(&self.policy.capabilities, "state.read", target, cap_ns, self.first_party)
            && match_frame_scope(&self.reads, target, self.ns, self.first_party, allow_sub)
    }

    fn make_confirm(
        &self,
        req: &FrameCommitRequest<'_>,
        spec: ConfirmSpec<'_>,
    ) -> FrameConfirmRequirement {
        FrameConfirmRequirement {
            kind: spec.kind,
            op_index: spec.op_index,
            node_id: spec.node_id.to_string(),
            op: spec.op.to_string(),
            effective_door: FrameDoorClass::OneWay,
            params_sha256: sha256_hex_json(spec.params),
            canonical_params: canonical_frame_json(spec.params),
            namespace: self.ns.to_string(),
            package_name: self.pkg_name.clone(),
            ring: self.policy.ring,
            store_id: req.store_id.to_string(),
            store_uid: req.store_uid.map(str::to_string),
            target_id: spec.target_id,
            expires_at_ms: spec.expires_at_ms,
        }
    }
}

struct ConfirmSpec<'a> {
    kind: FrameConfirmKind,
    op_index: usize,
    node_id: &'a str,
    op: &'a str,
    params: &'a Value,
    target_id: Option<String>,
    expires_at_ms: Option<i64>,
}

fn validate_command_put(
    vp: &ValidatedPolicy<'_>,
    req: &FrameCommitRequest<'_>,
    op_index: usize,
    id: &str,
    tags: &[String],
    body: &Value,
) -> Result<(CommitOp, Option<FrameConfirmRequirement>), FrameCommitError> {
    let Some(sx) = id.strip_prefix("cmd:") else {
        return Err(FrameCommitError::invalid("command node id must start with 'cmd:'"));
    };
    if !is_valid_frame_id(sx, false, 96) {
        return Err(FrameCommitError::invalid("invalid command node id"));
    }
    if !tags.iter().any(|t| t == "agent_command") || !tags.iter().any(|t| t == "status:queued") {
        return Err(FrameCommitError::invalid(
            "command requires agent_command and status:queued tags",
        ));
    }
    for t in tags {
        if t == "agent_command" || t == "status:queued" {
            continue;
        }
        if t.to_ascii_lowercase().starts_with("status:") || !is_owned_tag(t, vp.ns) {
            return Err(FrameCommitError::cap(format!("command tag denied: {t}")));
        }
    }
    let Some(map) = body.as_object() else {
        return Err(FrameCommitError::invalid("command body must be a JSON object"));
    };
    if FORGED_APPROVAL_KEYS.iter().any(|k| map.contains_key(*k)) {
        return Err(FrameCommitError::confirm("self-forged command approval rejected"));
    }
    if FORGED_EXEC_KEYS.iter().any(|k| map.contains_key(*k)) {
        return Err(FrameCommitError::cap("command execution state cannot be set by frame"));
    }
    let op = map
        .get("op")
        .and_then(Value::as_str)
        .filter(|s| is_clean_frame_str(s) && is_valid_capability_scope(s) && !s.contains('*'))
        .ok_or_else(|| FrameCommitError::invalid("invalid command op"))?;
    let requested = map
        .get("door")
        .and_then(Value::as_str)
        .and_then(|s| FrameDoorClass::from_slug(s).ok())
        .ok_or_else(|| FrameCommitError::invalid("invalid command door"))?;
    let params = map
        .get("params")
        .filter(|v| v.is_object() && !has_proto_key(v, 0))
        .ok_or_else(|| FrameCommitError::invalid("invalid command params"))?;
    let expires_at_ms = match map.get("expires_at_ms") {
        None => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| FrameCommitError::invalid("invalid expires_at_ms"))?),
    };
    let timeout_ms = match map.get("timeout_ms") {
        None => None,
        Some(v) => {
            let n = v
                .as_u64()
                .filter(|&n| (1..=MAX_FRAME_COMMAND_TIMEOUT_MS).contains(&n))
                .ok_or_else(|| FrameCommitError::invalid("invalid timeout_ms"))?;
            Some(n)
        }
    };
    let body_cid = match map.get("client_op_id") {
        None => req.client_op_id,
        Some(v) => v
            .as_str()
            .filter(|s| is_valid_frame_id(s, true, 128))
            .ok_or_else(|| FrameCommitError::invalid("invalid command client_op_id"))?,
    };
    let owned_op = op
        .strip_prefix(vp.ns)
        .and_then(|r| r.strip_prefix('.'))
        .is_some_and(|r| !r.is_empty());
    if !owned_op {
        return Err(FrameCommitError::cap(format!("command outside namespace: {op}")));
    }
    let req_scope = format!("agent_command:{op}");
    let wild_scope = format!("agent_command:{}:*", vp.ns);
    let scope_ok =
        has_ns_cap(&vp.policy.capabilities, "state.write", &req_scope, vp.ns, vp.first_party)
            && (vp.writes.iter().any(|w| w == &req_scope)
                || (vp.first_party && vp.writes.iter().any(|w| w == &wild_scope)));
    if !scope_ok {
        return Err(FrameCommitError::cap(format!("command scope denied: {req_scope}")));
    }
    let eff = effective_door(
        requested,
        vp.policy.declared_doors.get(op).copied(),
        is_gated_action_name(op),
    );
    let mut clean = JsonMap::new();
    clean.insert("op".into(), Value::String(op.to_string()));
    clean.insert("door".into(), Value::String(eff.as_str().to_string()));
    clean.insert("params".into(), params.clone());
    clean.insert("client_op_id".into(), Value::String(body_cid.to_string()));
    if let Some(exp) = expires_at_ms {
        clean.insert("expires_at_ms".into(), Value::from(exp));
    }
    if let Some(to) = timeout_ms {
        clean.insert("timeout_ms".into(), Value::from(to));
    }
    let confirm = (eff == FrameDoorClass::OneWay).then(|| {
        vp.make_confirm(
            req,
            ConfirmSpec {
                kind: FrameConfirmKind::AgentCommand,
                op_index,
                node_id: id,
                op,
                params,
                target_id: params.as_object().and_then(extract_target_id),
                expires_at_ms,
            },
        )
    });
    let sanitized = CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: dedup_tags(tags),
        owner: OMITTED_ACTOR.to_string(),
        body: Value::Object(clean),
    };
    Ok((sanitized, confirm))
}

fn validate_move_put(
    vp: &ValidatedPolicy<'_>,
    req: &FrameCommitRequest<'_>,
    op_index: usize,
    id: &str,
    tags: &[String],
    body: &Value,
) -> Result<(CommitOp, FrameMoveScopeCheck, Option<FrameConfirmRequirement>), FrameCommitError> {
    if vp.policy.protocol_refs.is_empty() {
        return Err(FrameCommitError::cap("protocol move requires declared protocol_refs"));
    }
    let Some(sx) = id.strip_prefix("ac_move:") else {
        return Err(FrameCommitError::invalid("move node id must start with 'ac_move:'"));
    };
    if !is_valid_frame_id(sx, false, 96) || !tags.iter().any(|t| t == "ac.move") {
        return Err(FrameCommitError::invalid("invalid move node"));
    }
    let Some(map) = body.as_object() else {
        return Err(FrameCommitError::invalid("move body must be a JSON object"));
    };
    if FORGED_APPROVAL_KEYS.iter().any(|k| map.contains_key(*k)) {
        return Err(FrameCommitError::confirm("self-forged move approval rejected"));
    }
    let get_str = |k: &str| {
        map.get(k)
            .and_then(Value::as_str)
            .filter(|s| is_clean_frame_str(s))
            .ok_or_else(|| FrameCommitError::invalid(format!("invalid move {k}")))
    };
    let scope_id = get_str("scope_id")?;
    let protocol_ref = get_str("protocol_ref")?;
    let move_kind = get_str("move_kind")?;
    let role = get_str("role")?;
    let payload = map
        .get("payload")
        .filter(|v| v.is_object() && !has_proto_key(v, 0))
        .ok_or_else(|| FrameCommitError::invalid("invalid move payload"))?;
    let requested = match map.get("door") {
        None => FrameDoorClass::TwoWay,
        Some(v) => v
            .as_str()
            .and_then(|s| FrameDoorClass::from_slug(s).ok())
            .ok_or_else(|| FrameCommitError::invalid("invalid move door"))?,
    };
    let body_cid = match map.get("client_op_id") {
        None => req.client_op_id,
        Some(v) => v
            .as_str()
            .filter(|s| is_valid_frame_id(s, true, 128))
            .ok_or_else(|| FrameCommitError::invalid("invalid move client_op_id"))?,
    };
    let raw_scope = scope_id
        .strip_prefix("ac_scope:")
        .or_else(|| scope_id.strip_prefix("ac_sstate:"))
        .unwrap_or(scope_id);
    if !is_valid_frame_id(raw_scope, true, 128) {
        return Err(FrameCommitError::invalid("invalid move scope_id"));
    }
    let base = protocol_ref.split('@').next().unwrap_or("");
    let owned_ref =
        base == vp.ns || base.strip_prefix(vp.ns).is_some_and(|r| r.starts_with('.'));
    if !owned_ref || !vp.policy.protocol_refs.iter().any(|r| r == protocol_ref) {
        return Err(FrameCommitError::cap(format!("protocol ref denied: {protocol_ref}")));
    }
    let move_scope = format!("ac.move:{}", vp.ns);
    if !vp.can_write(&move_scope, false) {
        return Err(FrameCommitError::cap(format!("move scope denied: {move_scope}")));
    }
    let scope_node_id = format!("ac_scope:{raw_scope}");
    let expected_scope_tag: String = scope_node_id.chars().take(73).collect();
    let expected_move_tag =
        format!("move:{}", move_kind.to_lowercase().chars().take(64).collect::<String>());
    let expected_role_tag =
        format!("role:{}", role.to_lowercase().chars().take(64).collect::<String>());
    for t in tags {
        if t != "ac.move"
            && *t != expected_scope_tag
            && *t != expected_move_tag
            && *t != expected_role_tag
            && !is_owned_tag(t, vp.ns)
        {
            return Err(FrameCommitError::cap(format!("move tag denied: {t}")));
        }
    }
    let forced = is_gated_action_name(move_kind)
        || role.eq_ignore_ascii_case("judge")
        || vp.policy.gated_moves.contains(move_kind);
    let eff = effective_door(
        requested,
        vp.policy.declared_doors.get(move_kind).copied(),
        forced,
    );
    let mut clean = JsonMap::new();
    clean.insert("scope_id".into(), Value::String(scope_id.to_string()));
    clean.insert("protocol_ref".into(), Value::String(protocol_ref.to_string()));
    clean.insert("move_kind".into(), Value::String(move_kind.to_string()));
    clean.insert("role".into(), Value::String(role.to_string()));
    clean.insert("payload".into(), payload.clone());
    clean.insert("client_op_id".into(), Value::String(body_cid.to_string()));
    let confirm = (eff == FrameDoorClass::OneWay).then(|| {
        vp.make_confirm(
            req,
            ConfirmSpec {
                kind: FrameConfirmKind::ProtocolMove,
                op_index,
                node_id: id,
                op: move_kind,
                params: payload,
                target_id: Some(scope_node_id.clone()),
                expires_at_ms: None,
            },
        )
    });
    let sanitized = CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: dedup_tags(tags),
        owner: OMITTED_ACTOR.to_string(),
        body: Value::Object(clean),
    };
    Ok((sanitized, FrameMoveScopeCheck { scope_node_id, protocol_ref: protocol_ref.to_string() }, confirm))
}

fn validate_frame_preconditions(
    vp: &ValidatedPolicy<'_>,
    preconditions: &[Precondition],
    cmd_ids: &BTreeSet<String>,
    move_scopes: &BTreeMap<String, String>,
) -> Result<(), FrameCommitError> {
    for pre in preconditions {
        match pre {
            Precondition::NodeVersion { id, expected } => {
                if !is_clean_frame_str(id) || id.starts_with("node:") {
                    return Err(FrameCommitError::invalid("invalid NodeVersion id"));
                }
                if protected_node_id(id).is_some() {
                    return Err(FrameCommitError::cap(format!("protected precondition denied: {id}")));
                }
                if *expected == 0 && (cmd_ids.contains(id) || move_scopes.contains_key(id)) {
                    continue;
                }
                let (scope, cap_ns, sub) = if id.starts_with("ac_sstate:") {
                    ("ac.scope_state", "", false)
                } else if id.starts_with("ac_scope:") {
                    ("ac.scope", "", false)
                } else if id.starts_with("ac_move:") {
                    ("ac.move", "", false)
                } else if is_owned_node_id(id, vp.ns) {
                    (id.as_str(), vp.ns, true)
                } else {
                    return Err(FrameCommitError::cap(format!("precondition read denied: {id}")));
                };
                if !vp.can_read(scope, cap_ns, sub) {
                    return Err(FrameCommitError::cap(format!("precondition read denied: {id}")));
                }
            }
            Precondition::TableVersion { table, .. } => {
                if !is_clean_frame_str(table) || is_proto_segment(table) {
                    return Err(FrameCommitError::invalid("invalid TableVersion table"));
                }
                if is_protected_frame_table(table) {
                    return Err(FrameCommitError::cap(format!("reserved precondition table: {table}")));
                }
                let own_tbl = table
                    .strip_prefix(vp.ns)
                    .is_some_and(|r| r.starts_with('_') && r.len() > 1);
                let cap_ns = if own_tbl { vp.ns } else { "" };
                let s1 = format!("{}:{table}", vp.ns);
                let s2 = format!("{}:table:{table}", vp.ns);
                let ok = vp.can_read(table, cap_ns, false)
                    || (own_tbl
                        && (vp.can_read(&s1, vp.ns, false) || vp.can_read(&s2, vp.ns, false)));
                if !ok {
                    return Err(FrameCommitError::cap(format!("precondition read denied: {table}")));
                }
            }
            Precondition::EdgeExists { src, dst, .. } => {
                if !is_clean_frame_str(src) || src.starts_with("node:") {
                    return Err(FrameCommitError::invalid("invalid EdgeExists src"));
                }
                if protected_node_id(src).is_some() {
                    return Err(FrameCommitError::cap("protected precondition edge"));
                }
                if let Handle::Node(dn) = dst {
                    if !is_clean_frame_str(dn) || dn.starts_with("node:") {
                        return Err(FrameCommitError::invalid("invalid EdgeExists dst"));
                    }
                    if protected_node_id(dn).is_some() {
                        return Err(FrameCommitError::cap("protected precondition edge"));
                    }
                }
                let es = format!("{}:edges", vp.ns);
                if !is_owned_node_id(src, vp.ns)
                    || (!vp.can_read("edges", vp.ns, false) && !vp.can_read(&es, vp.ns, false))
                {
                    return Err(FrameCommitError::cap("precondition edge denied"));
                }
            }
        }
    }
    Ok(())
}

/// Validates and sanitizes a scoped `frame.state('commit')` batch strictly before touching `Store`
/// (`specs/packages.md` §§3.6, 4.5.2, 4.6 `FB-7`, `T-PKG-10`).
pub fn validate_frame_commit(
    policy: &FrameCommitPolicy,
    req: &FrameCommitRequest<'_>,
) -> Result<FrameCommitDecision, FrameCommitError> {
    if matches!(policy.ring, FrameTrustRing::Ring0 | FrameTrustRing::Ring3b) || policy.tainted {
        return Err(FrameCommitError::cap("frame ring or taint is read-only"));
    }
    if !is_clean_frame_str(req.store_id) {
        return Err(FrameCommitError::invalid("invalid store_id"));
    }
    if let Err(e) = validate_client_op_id(req.client_op_id) {
        return Err(FrameCommitError::invalid(format!("invalid client_op_id: {e}")));
    }
    let ns = policy.namespace.as_str();
    let approval_collision = ns == "approval"
        || ns.starts_with("approval_")
        || "approval".strip_prefix(ns).is_some_and(|r| r.starts_with('_'));
    if approval_collision
        || is_protected_frame_table(ns)
        || validate_package_namespace(ns, policy.ring == FrameTrustRing::Ring1a, false, &[]).is_err()
    {
        return Err(FrameCommitError::cap(format!("invalid or reserved frame namespace: {ns}")));
    }
    let max_ops = policy
        .max_ops
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_FRAME_COMMIT_OPS)
        .min(MAX_FRAME_COMMIT_OPS);
    if req.ops.is_empty() {
        return Err(FrameCommitError::invalid("empty commit batch"));
    }
    if req.ops.len() > max_ops || req.preconditions.len() > MAX_FRAME_COMMIT_OPS {
        return Err(FrameCommitError::oversize("commit batch exceeds limit"));
    }
    let first_party = policy.ring.is_first_party_plugin();
    let mut writes = Vec::with_capacity(policy.writes.len());
    for w in &policy.writes {
        if !first_party && is_wildcard_scope(w) {
            return Err(FrameCommitError::cap(format!("wildcard write scope denied: {w}")));
        }
        if w.starts_with("local:") {
            continue;
        }
        validate_ui_write_scope(ns, w, policy.ring)
            .map_err(|e| FrameCommitError::cap(format!("write scope escapes namespace: {e}")))?;
        writes.push(w.clone());
    }
    let reads = policy
        .reads
        .iter()
        .filter(|r| is_valid_capability_scope(r) && (first_party || !is_wildcard_scope(r)))
        .cloned()
        .collect();
    let pkg_name = policy
        .package_name
        .as_deref()
        .map(|n| sanitize_confirm_copy(n, 64))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| ns.to_string());
    let vp = ValidatedPolicy { policy, ns, pkg_name, first_party, writes, reads };

    for op in req.ops {
        let p = op_principal(op);
        if !p.is_empty() && p != OMITTED_ACTOR {
            return Err(FrameCommitError::cap("frame cannot set op owner or actor"));
        }
    }

    let mut out_ops: Vec<Option<CommitOp>> = vec![None; req.ops.len()];
    let mut cmd_ids = BTreeSet::new();
    let mut move_scopes = BTreeMap::new();
    let mut moves = Vec::new();
    let mut one_way: Option<FrameConfirmRequirement> = None;
    let record_confirm = |slot: &mut Option<FrameConfirmRequirement>,
                          next: Option<FrameConfirmRequirement>|
     -> Result<(), FrameCommitError> {
        if let Some(c) = next {
            if slot.is_some() {
                return Err(FrameCommitError::confirm("at most one one_way action per commit"));
            }
            *slot = Some(c);
        }
        Ok(())
    };

    // Pass 1: validate node ops so paired command/move edges and preconditions work in any order.
    for (i, op) in req.ops.iter().enumerate() {
        let (id_opt, tags, is_put) = match op {
            CommitOp::PutNode { id, tags, .. } => (id.as_deref(), tags.as_slice(), true),
            CommitOp::PatchNode { id, patch, .. } => {
                if !patch.is_object() || has_proto_key(patch, 0) {
                    return Err(FrameCommitError::invalid("invalid patch body"));
                }
                (Some(id.as_str()), &[][..], false)
            }
            CommitOp::DeleteNode { id, .. } => (Some(id.as_str()), &[][..], false),
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                (Some(id.as_str()), tags.as_slice(), false)
            }
            _ => continue,
        };
        let Some(id) = id_opt else {
            return Err(FrameCommitError::cap("explicit node id required"));
        };
        if !is_clean_frame_str(id) || id.starts_with("node:") {
            return Err(FrameCommitError::invalid("invalid node id"));
        }
        if let Some(code) = protected_node_id(id) {
            return Err(FrameCommitError::new(code, format!("protected node denied: {id}")));
        }
        for t in tags {
            if !is_clean_frame_str(t) {
                return Err(FrameCommitError::invalid("invalid node tag"));
            }
            if let Some(code) = protected_tag(t) {
                return Err(FrameCommitError::new(code, format!("protected tag denied: {t}")));
            }
        }
        let is_cmd = id.starts_with("cmd:")
            || tags.iter().any(|t| t.eq_ignore_ascii_case("agent_command"));
        let is_mv =
            id.starts_with("ac_move:") || tags.iter().any(|t| t.eq_ignore_ascii_case("ac.move"));
        if !is_put {
            if is_cmd || is_mv {
                return Err(FrameCommitError::cap("cannot mutate command or move node"));
            }
        } else if let CommitOp::PutNode { body, .. } = op {
            if is_cmd {
                if is_mv || !cmd_ids.insert(id.to_string()) {
                    return Err(FrameCommitError::invalid("invalid or duplicate command node id"));
                }
                let (san, cfm) = validate_command_put(&vp, req, i, id, tags, body)?;
                record_confirm(&mut one_way, cfm)?;
                out_ops[i] = Some(san);
                continue;
            }
            if is_mv {
                if move_scopes.contains_key(id) {
                    return Err(FrameCommitError::invalid("duplicate move node id"));
                }
                let (san, mv, cfm) = validate_move_put(&vp, req, i, id, tags, body)?;
                move_scopes.insert(id.to_string(), mv.scope_node_id.clone());
                moves.push(mv);
                record_confirm(&mut one_way, cfm)?;
                out_ops[i] = Some(san);
                continue;
            }
            if !body.is_object() || has_proto_key(body, 0) {
                return Err(FrameCommitError::invalid("invalid node body"));
            }
        }
        if !is_owned_node_id(id, ns) || !vp.can_write(id, true) {
            return Err(FrameCommitError::cap(format!("node scope denied: {id}")));
        }
        for t in tags {
            if !is_owned_tag(t, ns) {
                return Err(FrameCommitError::cap(format!("tag outside namespace: {t}")));
            }
        }
        out_ops[i] = Some(op.clone());
    }

    // Pass 2: edges, events, and tables.
    let mut emit_checked = false;
    let mut inbox_count = 0usize;
    for (i, op) in req.ops.iter().enumerate() {
        match op {
            CommitOp::PutEdge { src, dst, kind, .. }
            | CommitOp::DeleteEdge { src, dst, kind, .. } => {
                let is_put = matches!(op, CommitOp::PutEdge { .. });
                if !is_clean_frame_str(src) || src.starts_with("node:") {
                    return Err(FrameCommitError::invalid("invalid edge src"));
                }
                if let Some(ek) = kind.as_deref() {
                    if !is_clean_frame_str(ek) {
                        return Err(FrameCommitError::invalid("invalid edge kind"));
                    }
                    if matches!(
                        ek.to_ascii_lowercase().as_str(),
                        "approves" | "endorse" | "declassify"
                    ) {
                        return Err(FrameCommitError::confirm(format!("edge kind denied: {ek}")));
                    }
                }
                if let Some(code) = protected_node_id(src) {
                    return Err(FrameCommitError::new(code, "protected edge endpoint denied"));
                }
                let dst_node = match dst {
                    Handle::Node(dn) => {
                        if !is_clean_frame_str(dn) || dn.starts_with("node:") {
                            return Err(FrameCommitError::invalid("invalid edge dst"));
                        }
                        if let Some(code) = protected_node_id(dn) {
                            return Err(FrameCommitError::new(code, "protected edge endpoint denied"));
                        }
                        Some(dn.as_str())
                    }
                    Handle::Agent(s) | Handle::Role(s) | Handle::Human(s) => {
                        if !is_clean_frame_str(s) {
                            return Err(FrameCommitError::invalid("invalid edge dst"));
                        }
                        None
                    }
                };
                if is_put
                    && cmd_ids.contains(src)
                    && kind.as_deref() == Some("assigned_to")
                    && dst_node.is_none()
                {
                    out_ops[i] = Some(op.clone());
                    continue;
                }
                if is_put
                    && kind.as_deref() == Some("child_of")
                    && move_scopes.get(src).is_some_and(|sn| dst_node == Some(sn.as_str()))
                {
                    out_ops[i] = Some(op.clone());
                    continue;
                }
                let Some(ek) = kind.as_deref() else {
                    return Err(FrameCommitError::cap("edge kind required"));
                };
                if !is_owned_node_id(src, ns) || dst_node.is_some_and(|dn| !is_owned_node_id(dn, ns))
                {
                    return Err(FrameCommitError::cap("edge outside namespace"));
                }
                let s1 = format!("{ns}:edge:{ek}");
                let s2 = format!("{ns}:{ek}");
                if !vp.can_write(&s1, false) && !vp.can_write(&s2, false) {
                    return Err(FrameCommitError::cap(format!("edge scope denied: {ek}")));
                }
                out_ops[i] = Some(op.clone());
            }
            CommitOp::EmitEvent { kind, target, payload, .. } => {
                if !is_clean_frame_str(kind)
                    || !is_clean_frame_str(target)
                    || kind.contains('*')
                    || target.contains('*')
                    || kind.starts_with("node:")
                    || target.starts_with("node:")
                {
                    return Err(FrameCommitError::cap("invalid emit kind or target"));
                }
                if has_proto_key(payload, 0) {
                    return Err(FrameCommitError::invalid("invalid emit payload"));
                }
                if !emit_checked {
                    if policy.emit_allow.is_empty()
                        || validate_emit_allow_scope(ns, &policy.emit_allow).is_err()
                        || !policy.emit_allow.iter().all(|p| is_valid_frame_emit_pattern(p, ns))
                    {
                        return Err(FrameCommitError::cap("emit scope denied"));
                    }
                    emit_checked = true;
                }
                let ok_kind = kind == ns
                    || kind
                        .strip_prefix(ns)
                        .and_then(|r| r.strip_prefix('.'))
                        .is_some_and(|r| !r.is_empty());
                let is_inbox = target.starts_with("inbox:");
                let ok_target = target == ns
                    || target
                        .strip_prefix(ns)
                        .and_then(|r| r.strip_prefix('.'))
                        .is_some_and(|r| !r.is_empty())
                    || is_valid_owned_inbox(target, ns);
                if !ok_kind
                    || !ok_target
                    || !has_ns_cap(&policy.capabilities, "state.write", kind, ns, first_party)
                    || !policy.emit_allow.iter().any(|p| emit_matches_pattern(kind, p, ns))
                    || !policy.emit_allow.iter().any(|p| emit_matches_pattern(target, p, ns))
                {
                    return Err(FrameCommitError::cap(format!("emit outside emit_allow: {kind}")));
                }
                if is_inbox {
                    inbox_count += 1;
                    if inbox_count > MAX_FRAME_INBOX_EMITS {
                        return Err(FrameCommitError::cap("inbox emit fan-out exceeds 32"));
                    }
                }
                out_ops[i] = Some(op.clone());
            }
            CommitOp::TablePut { table, .. }
            | CommitOp::TablePatch { table, .. }
            | CommitOp::TableDelete { table, .. } => {
                if !is_clean_frame_str(table) || is_proto_segment(table) {
                    return Err(FrameCommitError::invalid("invalid table"));
                }
                if is_protected_frame_table(table)
                    || validate_table_scope(ns, std::slice::from_ref(table)).is_err()
                {
                    return Err(FrameCommitError::cap(format!("table scope denied: {table}")));
                }
                let s1 = format!("{ns}:{table}");
                let s2 = format!("{ns}:table:{table}");
                if !vp.can_write(&s1, false) && !vp.can_write(&s2, false) {
                    return Err(FrameCommitError::cap(format!("table scope denied: {table}")));
                }
                out_ops[i] = Some(op.clone());
            }
            _ => {}
        }
    }

    // Pass 3: preconditions.
    validate_frame_preconditions(&vp, req.preconditions, &cmd_ids, &move_scopes)?;

    let ops: Vec<CommitOp> = out_ops.into_iter().flatten().collect();
    let preconditions = req.preconditions.to_vec();
    match one_way {
        Some(requirement) => Ok(FrameCommitDecision::RequiresConfirm {
            requirement: Box::new(requirement),
            ops,
            preconditions,
            moves,
        }),
        None => Ok(FrameCommitDecision::Allow { ops, preconditions, moves }),
    }
}

/// Validates a `frame.state('commit')` batch and, when `one_way`, verifies an explicit
/// host-brokered [`HostFrameApproval`] and attaches the canonical `approval:<sx>` node
/// (pinning `params_sha256`) plus inline [`OneWayApproval`] before returning.
pub fn authorize_frame_commit(
    policy: &FrameCommitPolicy,
    req: &FrameCommitRequest<'_>,
    host_approval: Option<&HostFrameApproval>,
) -> Result<AuthorizedFrameCommit, FrameCommitError> {
    match validate_frame_commit(policy, req)? {
        FrameCommitDecision::Allow { ops, preconditions, moves } => Ok(AuthorizedFrameCommit {
            ops,
            preconditions,
            moves,
            approval_ref: None,
            required_confirm: false,
        }),
        FrameCommitDecision::RequiresConfirm { requirement, mut ops, mut preconditions, moves } => {
            let Some(ap) = host_approval else {
                return Err(FrameCommitError::confirm("host confirmation required"));
            };
            let approved_by = ap.approved_by.trim();
            if !ap.is_trusted
                || !is_human_principal(approved_by)
                || ap.node_id != requirement.node_id
                || ap.op != requirement.op
                || !ct_eq_bytes(ap.params_sha256.as_bytes(), requirement.params_sha256.as_bytes())
            {
                return Err(FrameCommitError::confirm(
                    "host approval is untrusted, non-human, or mismatched",
                ));
            }
            if requirement.kind != FrameConfirmKind::AgentCommand {
                return Ok(AuthorizedFrameCommit {
                    ops,
                    preconditions,
                    moves,
                    approval_ref: None,
                    required_confirm: true,
                });
            }
            let sx = requirement
                .node_id
                .strip_prefix("cmd:")
                .ok_or_else(|| FrameCommitError::invalid("invalid command node id"))?;
            let approval_ref = format!("approval:{sx}");
            let expires_at_ms = requirement
                .expires_at_ms
                .unwrap_or_else(|| ap.approved_at_ms.saturating_add(DEFAULT_FRAME_APPROVAL_TTL_MS));
            let inline = OneWayApproval {
                approval_ref: approval_ref.clone(),
                approved_by: approved_by.to_string(),
                approved_at_ms: Some(ap.approved_at_ms),
            };
            let inline_val = serde_json::to_value(&inline)
                .map_err(|e| FrameCommitError::invalid(format!("approval encode failed: {e}")))?;
            if let Some(CommitOp::PutNode { body: Value::Object(map), .. }) =
                ops.get_mut(requirement.op_index)
            {
                map.insert("door".into(), Value::String(FrameDoorClass::OneWay.as_str().into()));
                map.insert("expires_at_ms".into(), Value::from(expires_at_ms));
                map.insert("approval".into(), inline_val);
            } else {
                return Err(FrameCommitError::invalid("missing command PutNode at op_index"));
            }
            let approval_node = CommitOp::PutNode {
                id: Some(approval_ref.clone()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: OMITTED_ACTOR.to_string(),
                body: serde_json::json!({
                    "command_id": requirement.node_id,
                    "op": requirement.op,
                    "params_sha256": requirement.params_sha256,
                    "approved_by": approved_by,
                    "approved_at_ms": ap.approved_at_ms,
                    "expires_at_ms": expires_at_ms,
                }),
            };
            ops.insert(requirement.op_index, approval_node);
            preconditions.push(Precondition::NodeVersion {
                id: approval_ref.clone(),
                expected: 0,
            });
            Ok(AuthorizedFrameCommit {
                ops,
                preconditions,
                moves,
                approval_ref: Some(approval_ref),
                required_confirm: true,
            })
        }
    }
}


/// Caller-authorized Store view supplied to [`resolve_frame_confirm_target`] and
/// [`commit_frame_state`] so `impromptu_ui` stays decoupled from concrete `impromptu_store`
/// while preserving fail-closed per-caller read ACL enforcement.
pub trait FrameStateStore {
    /// Reads a single active (non-deleted) node strictly through `caller`'s read ACL policy,
    /// returning `None` on empty/omitted principals, ACL denials, deleted nodes, or errors.
    fn read_node_for_caller(&self, caller: &Caller, id: &str) -> Option<Node>;
    /// Commits atomically on behalf of `caller` with `meta`.
    fn commit_with_meta(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: CommitMeta,
    ) -> Result<CommitResult, CommitError>;
}

/// Fetches sanitized target `title`/`summary` via `store` for `<imp-confirm-gate>`,
/// failing closed on empty/omitted principals, protected IDs, or unauthorized/missing/deleted nodes
/// (returning an opaque `{ id, title: None, summary: None }` preview).
pub fn resolve_frame_confirm_target(
    store: &dyn FrameStateStore,
    caller: &Caller,
    requirement: &FrameConfirmRequirement,
) -> Option<FrameConfirmTarget> {
    let id = requirement.target_id.as_deref()?;
    if !is_valid_frame_id(id, true, 128)
        || id.starts_with("node:")
        || protected_node_id(id).is_some()
    {
        return None;
    }
    let principal = caller.principal.trim();
    let node = if principal.is_empty() || principal == OMITTED_ACTOR {
        None
    } else {
        store.read_node_for_caller(caller, id).filter(|n| !n.deleted)
    };
    let body = node.as_ref().and_then(|n| n.body.as_object());
    let title = body
        .and_then(|b| b.get("title").or_else(|| b.get("name")))
        .and_then(Value::as_str)
        .map(|s| sanitize_confirm_copy(s, 120))
        .filter(|s| !s.is_empty());
    let summary = body
        .and_then(|b| b.get("summary").or_else(|| b.get("description")))
        .and_then(Value::as_str)
        .map(|s| sanitize_confirm_copy(s, 200))
        .filter(|s| !s.is_empty());
    Some(FrameConfirmTarget { id: id.to_string(), title, summary })
}

/// Authorizes a scoped `frame.state('commit')`, verifies any `ac.move` `scope.protocol_ref`
/// against `store`, binds every op's principal to `caller`, and commits atomically.
/// Rejected or unconfirmed requests never invoke [`FrameStateStore::commit_with_meta`].
pub fn commit_frame_state(
    store: &dyn FrameStateStore,
    caller: &Caller,
    policy: &FrameCommitPolicy,
    req: &FrameCommitRequest<'_>,
    host_approval: Option<&HostFrameApproval>,
) -> Result<CommitResult, FrameCommitError> {
    let mut auth = authorize_frame_commit(policy, req, host_approval)?;
    if auth.required_confirm {
        let Some(ap) = host_approval else {
            return Err(FrameCommitError::confirm("host confirmation required"));
        };
        if !is_human_principal(&caller.principal) || ap.approved_by.trim() != caller.principal {
            return Err(FrameCommitError::confirm(
                "host approval principal must match authenticated human caller",
            ));
        }
    }
    let principal = caller.principal.trim();
    for mv in &auth.moves {
        let ok = (!principal.is_empty() && principal != OMITTED_ACTOR)
            && store
                .read_node_for_caller(caller, &mv.scope_node_id)
                .filter(|n| !n.deleted)
                .and_then(|n| n.body.get("protocol_ref").and_then(Value::as_str).map(str::to_string))
                .is_some_and(|pr| pr == mv.protocol_ref);
        if !ok {
            return Err(FrameCommitError::cap(format!(
                "scope protocol_ref mismatch for {}",
                mv.scope_node_id
            )));
        }
    }
    for op in &mut auth.ops {
        bind_op_principal(op, &caller.principal);
    }
    let meta = CommitMeta {
        client_op_id: Some(req.client_op_id.to_string()),
        ..CommitMeta::default()
    };
    store
        .commit_with_meta(caller, &auth.preconditions, &auth.ops, meta)
        .map_err(|e: CommitError| FrameCommitError::new(FrameCommitErrorCode::StoreRejected, e.to_string()))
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
        assert!(!html.contains("ui/shell/"));
        assert!(!html.contains("ui/shell_boot.js"));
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
            assert!(is_static_frame_core_asset_path(&src_url, "", &m.asset_manifest_hash).is_none());
        }
        assert!(!m.assets.contains_key("ui/core/host/webmcp_server.js"));
        assert!(is_frame_excluded_core_asset("ui/core/host/webmcp_server.js"));
        assert!(is_frame_excluded_ui_asset("ui/core/host/webmcp_server.js"));
        assert!(!imap.contains("ui/core/host/webmcp_server.js"));
        let legacy_webmcp_url = format!("/assets/{}/ui/core/host/webmcp_server.js", m.asset_manifest_hash);
        assert!(parse_frame_src_url(&legacy_webmcp_url, "http://127.0.0.1:7700", "", m).is_err());
        assert!(is_static_frame_core_asset_path(&legacy_webmcp_url, "", &m.asset_manifest_hash).is_none());
        for expected_shell in [
            "ui/shell/direct_store_boot.js",
            "ui/shell/direct_store_transport.js",
            "ui/shell/store_http_client.js",
            "ui/shell/webmcp_server.js",
            "ui/shell_boot.js",
        ] {
            assert!(m.assets.contains_key(expected_shell), "manifest must pack {expected_shell}");
        }
        for excluded in m
            .assets
            .keys()
            .map(String::as_str)
            .filter(|k| k.starts_with("ui/shell/") || *k == "ui/shell_boot.js")
        {
            assert!(is_frame_excluded_ui_asset(excluded), "{excluded} must be frame-excluded");
            assert!(!imap.contains(excluded), "{excluded} leaked into frame importmap: {imap}");
            let src_url = format!("/assets/{}/{excluded}", m.asset_manifest_hash);
            assert!(
                parse_frame_src_url(&src_url, "http://127.0.0.1:7700", "", m).is_err(),
                "frame srcUrl must reject excluded shell module {excluded}"
            );
            assert!(
                is_static_frame_core_asset_path(&src_url, "", &m.asset_manifest_hash).is_none(),
                "static frame asset path must reject excluded shell module {excluded}"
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
            "@imp/core/host/webmcp_server.js",
            "@imp/shell/webmcp_server",
        ] {
            assert!(!imports.contains_key(legacy_spec), "{legacy_spec} leaked into frame importmap");
        }
        assert!(imports.contains_key("@imp/core/transport"));
        assert!(imports.contains_key("@imp/core/transports/frame"));
        assert!(imports.contains_key("@imp/core/reactive"));
        assert!(imports.contains_key("@imp/core/webmcp/registry"));
        assert!(!is_frame_excluded_ui_asset("ui/shell.css"));
        assert!(!is_frame_excluded_ui_asset("ui/components/shell.css"));
        assert!(!is_frame_excluded_ui_asset("ui/components/shell.js"));
        for allowed in [
            "ui/core/reactive.js",
            "ui/core/transports/frame.js",
            "ui/core/webmcp/registry.js",
        ] {
            assert!(!is_frame_excluded_core_asset(allowed), "{allowed} must stay frame-allowed");
            assert!(!is_frame_excluded_ui_asset(allowed), "{allowed} must stay frame-allowed");
            let src_url = format!("/assets/{}/{allowed}", m.asset_manifest_hash);
            assert!(parse_frame_src_url(&src_url, "http://127.0.0.1:7700", "", m).is_ok(), "{allowed}");
            assert!(is_static_frame_core_asset_path(&src_url, "", &m.asset_manifest_hash).is_some(), "{allowed}");
        }
        // Synthetic future host/worker/shell modules are excluded purely by path with zero denylist edits.
        let mut synth = m.clone();
        let sample_entry = m.assets["ui/core/reactive.js"].clone();
        let future_excluded_list = [
            "ui/core/host/future_secret.js",
            "ui/core/host/nested/bridge.mjs",
            "ui/core/host/webmcp_server.js",
            "ui/core/cache.sw.js",
            "ui/core/sync.worker.js",
            "ui/core/relay.host.js",
            "ui/shell/future_host.js",
        ];
        for future_excluded in future_excluded_list {
            synth.assets.insert(future_excluded.to_string(), sample_entry.clone());
        }
        synth.assets.insert("ui/core/future_safe.js".to_string(), sample_entry);
        let synth_imap = build_frame_importmap_json("http://127.0.0.1:7700", &synth);
        assert!(synth_imap.contains("ui/core/future_safe.js"));
        for future_excluded in future_excluded_list {
            assert!(is_frame_excluded_ui_asset(future_excluded), "{future_excluded} must be frame-excluded");
            assert!(
                !synth_imap.contains(future_excluded),
                "synthetic {future_excluded} leaked into frame importmap: {synth_imap}"
            );
            let src_url = format!("/assets/{}/{future_excluded}", synth.asset_manifest_hash);
            assert!(
                parse_frame_src_url(&src_url, "http://127.0.0.1:7700", "", &synth).is_err(),
                "frame srcUrl must reject synthetic {future_excluded}"
            );
            assert!(
                is_static_frame_core_asset_path(&src_url, "", &synth.asset_manifest_hash).is_none(),
                "static frame asset path must reject synthetic {future_excluded}"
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
        use crate::static_host::{StaticUiConfig, StaticUiHost};
        use agent_test_common::http::raw_http;

        let host = StaticUiHost::builder(StaticUiConfig {
            trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
            ..StaticUiConfig::default()
        })
        .build()
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                host.router().into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        let origin = format!("http://{addr}");
        let body = r#"{"title":"T","srcHtml":"<p>hi</p>"}"#;

        let bad = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[("Origin", "https://evil.example"), ("Content-Type", "application/json")],
            Some(body),
        )
        .await;
        assert_eq!(bad.status, 403, "body={}", bad.body());

        let missing_sfs = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[("Origin", &origin), ("Content-Type", "application/json")],
            Some(body),
        )
        .await;
        assert_eq!(missing_sfs.status, 403, "body={}", missing_sfs.body());

        let mint = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[
                ("Origin", &origin),
                ("Sec-Fetch-Site", "same-origin"),
                ("Content-Type", "application/json"),
            ],
            Some(body),
        )
        .await;
        assert_eq!(mint.status, 201, "body={}", mint.body());
        let mv: Value = serde_json::from_str(mint.body()).unwrap();
        let url = mv["url"].as_str().unwrap();

        let bad_dest = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "document"), ("Sec-Fetch-Site", "same-origin")],
            None,
        )
        .await;
        assert_eq!(bad_dest.status, 403);

        let ok = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")],
            None,
        )
        .await;
        assert_eq!(ok.status, 200);
        let csp = hdr_val(&ok.headers, "content-security-policy").unwrap_or("");
        assert!(csp.contains("default-src 'none'"), "csp={csp}");
        assert!(csp.contains("sandbox allow-scripts"), "csp={csp}");
        assert!(!csp.contains("blob:"), "csp={csp}");
        assert!(!csp.contains("prefetch-src"), "csp={csp}");
        assert_eq!(hdr_val(&ok.headers, "x-dns-prefetch-control"), Some("off"));
        assert_eq!(hdr_val(&ok.headers, "referrer-policy"), Some("no-referrer"));
        assert_eq!(hdr_val(&ok.headers, "permissions-policy"), Some(PERMISSIONS_POLICY));

        let replay = raw_http(
            addr,
            "GET",
            url,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")],
            None,
        )
        .await;
        assert_eq!(replay.status, 404);

        let pmint = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[
                ("Origin", "https://ui.example"),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-Forwarded-Host", "ui.example"),
                ("X-Forwarded-Proto", "https"),
                ("Content-Type", "application/json"),
            ],
            Some(body),
        )
        .await;
        assert_eq!(pmint.status, 201, "body={}", pmint.body());
        task.abort();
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
                owner_human: false,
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
                    owner_human: false,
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
                owner_human: false,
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


    #[test]
    fn owner_human_asset_cap_lookup_extend_and_def_chords_parity() {
        let reg = FrameRegistry::default();
        let origin = "http://127.0.0.1:7700";
        let cu = FrameAssetScope::Plugin { plugin: "computer".into(), sha16: "0123456789abcdef".into() };
        let other = FrameAssetScope::Plugin { plugin: "alpha".into(), sha16: "0123456789abcdef".into() };
        let now = Instant::now();
        let own = format!("{:032x}", 10u128);
        reg.insert_asset_at(
            own.clone(),
            FrameAssetCap {
                principal: "human:alice".into(),
                origin: origin.into(),
                scope: cu.clone(),
                owner_human: true,
                expires_at: now + Duration::from_secs(5),
                last_seq: 0,
            },
            now,
        );
        let non_own = reg.mint_asset_cap("human:alice", origin, cu.clone()).unwrap();
        let _other_plug = reg.mint_asset_cap_with_owner("human:alice", origin, other, true).unwrap();
        let _bob = reg.mint_asset_cap_with_owner("human:bob", origin, cu.clone(), true).unwrap();

        assert_eq!(reg.lookup_live_asset_cap(&own, origin, &cu), Some(("human:alice".into(), true)));
        assert_eq!(reg.lookup_live_asset_cap(&non_own, origin, &cu), Some(("human:alice".into(), false)));
        assert_eq!(reg.lookup_live_asset_cap(&own, "http://127.0.0.1:7701", &cu), None);
        assert_eq!(reg.extend_plugin_asset_caps("human:alice", "computer"), 1);
        assert!(reg.verify_asset_cap_at(&own, Some("human:alice"), origin, &cu, now + Duration::from_secs(60)));
        assert_eq!(reg.revoke_principal("human:alice"), 3);
        assert_eq!(reg.lookup_live_asset_cap(&own, origin, &cu), None);
        assert_eq!(reg.extend_plugin_asset_caps("human:alice", "computer"), 0);

        let js = render_bootstrap_js(origin, "0123456789abcdef0123456789abcdef", FrameProtocol::Imp);
        assert!(js.contains("Mod+Comma"));
        assert!(js.contains("Mod+Period"));
    }

    #[test]
    fn t_pkg_10_importmap_withholds_host_client_and_canonical_json_matches_store_hash() {
        let m = embedded_asset_manifest();
        let imap = build_frame_importmap_json("http://127.0.0.1:7700", m);
        assert!(!imap.contains("@imp/core/host/client"), "host client leaked into importmap");
        assert!(!imap.contains("ui/core/host/client.js"), "host client path leaked into importmap");
        assert!(is_frame_excluded_ui_asset("ui/core/host/client.js"));
        assert!(imap.contains("@imp/core/commands"), "frame-safe commands SDK must be mapped");

        let a = serde_json::json!({ "z": 1, "a": { "d": true, "b": [3, 2, null] } });
        let b = serde_json::json!({ "a": { "b": [3, 2, null], "d": true }, "z": 1 });
        assert_eq!(canonical_frame_json(&a), r#"{"a":{"b":[3,2,null],"d":true},"z":1}"#);
        assert_eq!(canonical_frame_json(&a), canonical_frame_json(&b));
        assert_eq!(sha256_hex_json(&a), sha256_hex_json(&b));
        assert_eq!(
            impromptu_core::pkg::sha256_hex_bytes(canonical_frame_json(&a).as_bytes()),
            sha256_hex_json(&a)
        );

        assert_eq!(FrameCommitErrorCode::CapDenied.as_str(), "E_CAP_DENIED");
        assert_eq!(FrameCommitErrorCode::ConfirmRequired.as_str(), "E_CONFIRM_REQUIRED");
        assert_eq!(FrameCommitErrorCode::InvalidArgs.as_str(), "E_INVALID_ARGS");
        assert_eq!(FrameCommitErrorCode::Oversize.as_str(), "E_OVERSIZE");
        assert_eq!(FrameCommitErrorCode::Busy.as_str(), "E_BUSY");
        assert_eq!(FrameCommitErrorCode::StoreRejected.as_str(), "E_STORE_REJECTED");
    }

    #[test]
    fn resolve_frame_confirm_target_enforces_caller_read_acls_fail_closed() {

        use impromptu_store::{ReadAuthorizerHandle, Store};
        use std::sync::Arc;
        struct TestFrameStore<'a>(&'a Store);
        impl FrameStateStore for TestFrameStore<'_> {
            fn read_node_for_caller(&self, caller: &Caller, id: &str) -> Option<Node> {
                let principal = caller.principal.trim();
                if principal.is_empty() || principal == OMITTED_ACTOR {
                    return None;
                }
                let backend = self.0.backend();
                let multi_user = self.0.is_multi_user().ok()?
                    || impromptu_store::backend::store_members_is_populated(backend.as_ref()).ok()?;
                let decl_authz = self
                    .0
                    .declarative_policy_read_authorizer()
                    .unwrap_or_else(|| {
                        Arc::new(impromptu_store::DeclarativePolicyEngine::new()).read_authorizer()
                    });
                let ext_authz = self
                    .0
                    .hooks_context_snapshot()
                    .and_then(|c| c.extensions.get::<impromptu_store::ReadAuthorizerHandle>())
                    .map(|h| Arc::clone(h.as_arc()));
                let policy = impromptu_store::SessionReadPolicy::Principal {
                    bound: principal.to_string(),
                    is_human: is_human_principal(principal),
                    restricted_tables: BTreeSet::new(),
                    multi_user,
                    authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(
                        impromptu_store::pipeline::compose_read_authorizers(ext_authz, decl_authz),
                    )),
                };
                match policy.execute_read(
                    backend.as_ref(),
                    impromptu_store::StoreRead::Node { id: id.to_string() },
                ) {
                    Ok(impromptu_store::StoreReadResult::Node(Some(node))) if !node.deleted => {
                        Some(node)
                    }
                    _ => None,
                }
            }
            fn commit_with_meta(
                &self,
                caller: &Caller,
                preconditions: &[Precondition],
                ops: &[CommitOp],
                meta: CommitMeta,
            ) -> Result<CommitResult, CommitError> {
                self.0.commit_with_meta(caller, preconditions, ops, meta)
            }
        }
        use impromptu_store::{
            MemoryBackend, ReadAuthContext, ReadAuthorizer, StoreReadFn,
        };

        struct DenyBobAndErr;
        impl ReadAuthorizer for DenyBobAndErr {
            fn name(&self) -> &str {
                "deny_bob_and_err"
            }
            fn can_read_node(
                &self,
                ctx: &ReadAuthContext,
                node: &Node,
                _read: Option<&StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                if node.id == "race:err" {
                    return Err("authorizer boom".into());
                }
                if node.id == "race:pub" && ctx.principal == "human:bob" {
                    return Ok(false);
                }
                Ok(true)
            }
        }

        let mk_req = |target_id: &str| FrameConfirmRequirement {
            kind: FrameConfirmKind::AgentCommand,
            op_index: 0,
            node_id: "cmd:op-1".into(),
            op: "race.pick".into(),
            effective_door: FrameDoorClass::OneWay,
            params_sha256: "0".repeat(64),
            canonical_params: "{}".into(),
            namespace: "race".into(),
            package_name: "race".into(),
            ring: FrameTrustRing::Ring2,
            store_id: "default".into(),
            store_uid: None,
            target_id: Some(target_id.into()),
            expires_at_ms: None,
        };
        let opaque = |id: &str| {
            Some(FrameConfirmTarget {
                id: id.into(),
                title: None,
                summary: None,
            })
        };

        let backend = Arc::new(MemoryBackend::new());
        let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn impromptu_store::StoreBackend>);
        let alice = Caller::from_external("human:alice").unwrap();
        let bob = Caller::from_external("human:bob").unwrap();
        let agent = Caller::from_external("agent:worker1").unwrap();
        let empty = Caller { principal: String::new() };
        let blank = Caller { principal: "   ".into() };
        let omitted = Caller { principal: OMITTED_ACTOR.into() };

        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("race:pub".into()),
                        tags: vec!["race:entry".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "title": "Public Title", "summary": "Public Summary" }),
                    },
                    CommitOp::PutNode {
                        id: Some("race:priv".into()),
                        tags: vec!["race:entry".into(), "visibility:private".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "title": "Alice\u{202e} Secret", "summary": "Top secret body" }),
                    },
                    CommitOp::PutNode {
                        id: Some("race:self".into()),
                        tags: vec!["race:entry".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "visibility": "self", "title": "Self Only", "summary": "Hidden" }),
                    },
                    CommitOp::PutNode {
                        id: Some("race:oo".into()),
                        tags: vec!["race:entry".into(), "visibility:owner_only".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "title": "Owner Only", "summary": "Owner secret" }),
                    },
                    CommitOp::PutNode {
                        id: Some("race:err".into()),
                        tags: vec!["race:entry".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "title": "Err Node", "summary": "Should hide on error" }),
                    },
                    CommitOp::PutNode {
                        id: Some("race:del".into()),
                        tags: vec!["race:entry".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "title": "Deleted", "summary": "Gone" }),
                    },
                    CommitOp::PutNode {
                        id: Some("ac_scope:priv1".into()),
                        tags: vec!["ac.scope".into(), "visibility:private".into()],
                        owner: alice.principal.clone(),
                        body: serde_json::json!({ "protocol_ref": "race@1" }),
                    },
                ],
            )
            .unwrap();
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::DeleteNode {
                    id: "race:del".into(),
                    actor: alice.principal.clone(),
                }],
            )
            .unwrap();

        // Public node readable by named principals; empty/blank/omitted fail closed to opaque.
        for c in [&alice, &bob, &agent] {
            let tgt = resolve_frame_confirm_target(&TestFrameStore(&store), c, &mk_req("race:pub")).unwrap();
            assert_eq!(tgt.title.as_deref(), Some("Public Title"));
            assert_eq!(tgt.summary.as_deref(), Some("Public Summary"));
        }
        for c in [&empty, &blank, &omitted] {
            assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), c, &mk_req("race:pub")), opaque("race:pub"));
        }

        // Cross-user private & self nodes return opaque preview indistinguishable from missing.
        let missing = resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:missing"));
        assert_eq!(missing, opaque("race:missing"));
        let alice_priv = resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:priv")).unwrap();
        assert_eq!(alice_priv.title.as_deref(), Some("Alice Secret"));
        assert_eq!(alice_priv.summary.as_deref(), Some("Top secret body"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:priv")), opaque("race:priv"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &agent, &mk_req("race:priv")), opaque("race:priv"));
        assert_eq!(
            resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:self")).unwrap().title.as_deref(),
            Some("Self Only")
        );
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:self")), opaque("race:self"));

        // owner_only: visible to human in single-user, opaque to agent; deleted is opaque; protected is None.
        assert_eq!(
            resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:oo")).unwrap().title.as_deref(),
            Some("Owner Only")
        );
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &agent, &mk_req("race:oo")), opaque("race:oo"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:del")), opaque("race:del"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("policy:rbac")), None);
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("node:race:pub")), None);

        // Private ac_scope cannot be probed via commit_frame_state by another caller.
        let mv_pol = FrameCommitPolicy {
            ring: FrameTrustRing::Ring2,
            namespace: "race".into(),
            package_name: Some("race".into()),
            capabilities: vec!["state.write".into()],
            reads: vec![],
            writes: vec!["ac.move:race".into()],
            tainted: false,
            emit_allow: vec![],
            protocol_refs: vec!["race@1".into()],
            declared_doors: BTreeMap::from([("submit".into(), FrameDoorClass::TwoWay)]),
            gated_moves: BTreeSet::new(),
            max_ops: Some(32),
        };
        let mv_ops = [CommitOp::PutNode {
            id: Some("ac_move:m1".into()),
            tags: vec!["ac.move".into(), "ac_scope:priv1".into(), "move:submit".into(), "role:runner".into()],
            owner: OMITTED_ACTOR.into(),
            body: serde_json::json!({
                "scope_id": "priv1",
                "protocol_ref": "race@1",
                "move_kind": "submit",
                "role": "runner",
                "payload": {},
                "door": "two_way"
            }),
        }];
        let mv_req = FrameCommitRequest {
            store_id: "default",
            store_uid: None,
            client_op_id: "op-mv-priv",
            preconditions: &[],
            ops: &mv_ops,
        };
        assert_eq!(
            commit_frame_state(&TestFrameStore(&store), &bob, &mv_pol, &mv_req, None).unwrap_err().code,
            FrameCommitErrorCode::CapDenied
        );
        commit_frame_state(&TestFrameStore(&store), &alice, &mv_pol, &mv_req, None).unwrap();

        // Multi-user store without active RBAC fails closed on owner_only for all humans
        // while keeping cross-user private enforcement (including on unhooked handles).
        store.set_multi_user(true).unwrap();
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:oo")), opaque("race:oo"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:oo")), opaque("race:oo"));
        assert_eq!(
            resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:priv")).unwrap().title.as_deref(),
            Some("Alice Secret")
        );
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:priv")), opaque("race:priv"));

        let unhooked = Store::from_backend_unhooked(Arc::clone(&backend) as Arc<dyn impromptu_store::StoreBackend>);
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&unhooked), &bob, &mk_req("race:priv")), opaque("race:priv"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&unhooked), &alice, &mk_req("race:oo")), opaque("race:oo"));

        // Hook-context ReadAuthorizer composes monotonically and errors fail closed to opaque.
        store
            .mutate_hook_context(|ctx| {
                ctx.extensions.insert(ReadAuthorizerHandle::new(Arc::new(DenyBobAndErr)));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:pub")).unwrap().title.as_deref(),
            Some("Public Title")
        );
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &bob, &mk_req("race:pub")), opaque("race:pub"));
        assert_eq!(resolve_frame_confirm_target(&TestFrameStore(&store), &alice, &mk_req("race:err")), opaque("race:err"));
    }

    #[tokio::test]
    async fn frame_egress_hardening_strips_external_hints_subframes_and_locks_webrtc() {
        let origin = "http://127.0.0.1:7700";
        let ext_hrefs = [
            "https://evil.example",
            "http://evil.example/a.css",
            "//evil.example",
            "///evil.example/x",
            "/\\evil.example",
            "\\\\evil.example",
            "http://127.0.0.1:7700.evil.example",
            "http://127.0.0.1:7700@evil.example",
            "http://127.0.0.1:7700\\evil.example",
            "http://127.0.0.1%2eevil.example",
            "http://127.0.0.1:7701/a.css",
            "https://127.0.0.1:7700/a.css",
            "http:evil.example",
            "http:/evil.example",
            "data:text/css,body{}",
            "&#x2f;&#x2f;evil.example",
            "&#47;&#47;evil.example",
            "https&colon;//evil.example",
            "ht&#10;tps://evil.example",
            "&#x09;https://evil.example",
            "/&bsol;evil.example",
            "https&unknown;//evil.example",
        ];
        for rel in RESOURCE_HINT_RELS {
            for href in ext_hrefs {
                let tag = format!("<link rel=\"{rel}\" href=\"{href}\">");
                assert_eq!(
                    sanitize_frame_html(&tag, Some(origin)),
                    "",
                    "expected external resource hint stripped: {tag}"
                );
            }
        }

        // Case-insensitive, multi-token, slash-separated, unquoted, entity-encoded, duplicate,
        // imagesrcset, and unclosed <link> resource hints.
        for hostile in [
            "<LINK REL=\"Stylesheet Preconnect\" HREF=\"https://evil.example\">",
            "<link/rel='dns-prefetch'/href='//evil.example'/>",
            "<link rel=modulepreload href=https://evil.example/m.js>",
            "<link rel=\"stylesheet\n\t\x0cprefetch\" href=\"https://evil.example/s.css\">",
            "<link rel=\"stylesheet\" rel=\"preconnect\" href=\"https://evil.example\">",
            "<link rel=\"preconnect\" href=\"/ok\" href=\"https://evil.example\">",
            "<link rel=\"pre&#x63;onnect\" href=\"https://evil.example\">",
            "<link rel=\"pre&#x63onnect\" href=\"https://evil.example\">",
            "<link rel=\"dns&#45;prefetch\" href=\"//evil.example\">",
            "<link rel=\"stylesheet&Tab;preconnect\" href=\"https://evil.example\">",
            "<link rel=\"stylesheet&NewLine;preload\" href=\"https://evil.example\">",
            "<link rel=\"stylesheet&unknown;\" href=\"https://evil.example\">",
            "<link rel=\"preload\" as=\"image\" imagesrcset=\"/ok.png 1x, https://evil.example/b.png 2x\">",
            "<link rel=\"preload\" as=\"image\" imagesrcset=\"//evil.example/a.png, /ok.png\">",
            "<link rel=\"preconnect\" href=\"https://evil.example",
            "<meta http-equiv=\"x-dns-prefetch-control\" content=\"on\">",
            "<META HTTP-EQUIV=\"X-DNS-Prefetch-Control\" CONTENT=\" ON \">",
            "<meta http-equiv=\"x-dns-prefetch-control\">",
            "<meta http-equiv=\"x-dns-prefetch-control\" content=\"off\" content=\"on\">",
            "<iframe srcdoc=\"<script type=module src='/x.js'></script>\">fallback</iframe>",
            "<iframe src=\"about:blank\"></iframe>",
            "<iframe srcdoc=\"x\"><link rel=\"preconnect\" href=\"https://evil.example\">",
            "<frame src=\"about:blank\">",
            "<fencedframe></fencedframe>",
            "<embed src=\"about:blank\">",
        ] {
            assert_eq!(
                sanitize_frame_html(hostile, Some(origin)),
                "",
                "expected stripped: {hostile}"
            );
        }

        // Re-assembly prevention, HTML5 abrupt comment closes, rawtext isolation, foreign content,
        // <object> fallback, and <a|area ping> stripping.
        let reasm = sanitize_frame_html(
            "<<link rel=\"preconnect\" href=\"https://evil.example\">link rel=\"preconnect\" href=\"https://evil.example\">",
            Some(origin),
        );
        assert!(reasm.starts_with("&lt;link"), "got {reasm}");
        assert!(!reasm.contains("<link"), "got {reasm}");
        assert_eq!(
            sanitize_frame_html(
                "<!--><link rel=\"preconnect\" href=\"https://evil.example\">",
                Some(origin)
            ),
            "<!-->"
        );
        assert_eq!(
            sanitize_frame_html(
                "<!---><link rel=\"dns-prefetch\" href=\"//evil.example\">",
                Some(origin)
            ),
            "<!--->"
        );
        assert_eq!(
            sanitize_frame_html(
                "<!--x--!><link rel=\"prefetch\" href=\"https://evil.example\">",
                Some(origin)
            ),
            "<!--x--!>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script>const x = \"<div title='\";</script><link rel=\"preconnect\" href=\"https://evil.example\"><p>ok</p>",
                Some(origin)
            ),
            "<script>const x = \"<div title='\";</script><p>ok</p>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<svg><style><link rel=\"preconnect\" href=\"https://evil.example\"></style></svg>",
                Some(origin)
            ),
            "<svg><style></style></svg>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<noscript><link rel=\"preconnect\" href=\"https://evil.example\"></noscript>",
                Some(origin)
            ),
            "<noscript></noscript>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<template><link rel=\"preconnect\" href=\"https://evil.example\"></template>",
                Some(origin)
            ),
            "<template></template>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<object data=\"about:blank\"><span>ok</span><link rel=\"preconnect\" href=\"https://evil.example\"></object>",
                Some(origin)
            ),
            "<span>ok</span>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<a href=\"/x\" ping=\"https://evil.example\" class=\"c\">go</a>",
                Some(origin)
            ),
            "<a href=\"/x\" class=\"c\">go</a>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<a ping=\"https://evil.example\"href=\"/x\">go</a>",
                Some(origin)
            ),
            "<a href=\"/x\">go</a>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<area href=\"/x\" PING=\"https://evil.example\">",
                Some(origin)
            ),
            "<area href=\"/x\">"
        );

        // Self-origin links, benign markup, JSON data islands, and multi-byte UTF-8 stay verbatim.
        for benign in [
            "<link rel=\"stylesheet\" href=\"/assets/0123456789abcdef/ui/theme.css\" crossorigin>",
            "<link rel=\"stylesheet\" href=\"./style.css\">",
            "<link rel=\"stylesheet\" href=\"../style.css\">",
            "<link rel=\"stylesheet\" href=\"style.css\">",
            "<link rel=\"preload\" as=\"style\" href=\"/assets/a.css?x=1&amp;y=2\">",
            "<link rel=\"preload\" as=\"style\" href=\"/assets/a.css?x=1&y=2\">",
            "<link rel=\"preload\" as=\"style\" href=\"http://127.0.0.1:7700/assets/a.css\">",
            "<link rel=\"modulepreload\" href=\"//127.0.0.1:7700/assets/m.js\">",
            "<link rel=\"preload\" as=\"image\" imagesrcset=\"/ok.png 1x, /ok2.png 2x\">",
            "<link rel=\"preconnect\" href=\"#top\">",
            "<link rel=\"prefetch\" href=\"?v=1\">",
            "<meta http-equiv=\"x-dns-prefetch-control\" content=\"off\">",
            "<meta name=\"description\" content=\"hi\">",
            "<script type=\"application/json\">{\"k\":\"v\",\"n\":1}</script>",
            "<p data-note=\"café — 日本語\">hello</p>",
            "<div title=\"<link rel='preconnect' href='https://evil.example'>\">t</div>",
        ] {
            assert_eq!(
                sanitize_frame_html(benign, Some(origin)),
                benign,
                "expected preserved: {benign}"
            );
        }

        // Default-port normalization (and malformed trailing colon rejection).
        let http80 = "<link rel=\"preconnect\" href=\"http://Example.COM:80/a.css\">";
        assert_eq!(sanitize_frame_html(http80, Some("http://example.com")), http80);
        let https443 = "<link rel=\"preconnect\" href=\"https://example.com:443/a.css\">";
        assert_eq!(sanitize_frame_html(https443, Some("https://example.com")), https443);
        let empty_port = "<link rel=\"preconnect\" href=\"http://example.com:/a.css\">";
        assert_eq!(sanitize_frame_html(empty_port, Some("http://example.com")), empty_port);
        let ipv6_empty = "<link rel=\"preconnect\" href=\"http://[::1]:/a.css\">";
        assert_eq!(sanitize_frame_html(ipv6_empty, Some("http://[::1]")), ipv6_empty);
        assert_eq!(
            sanitize_frame_html(
                "<link rel=\"preconnect\" href=\"http://example.com:80:/a.css\">",
                Some("http://example.com")
            ),
            ""
        );
        assert_eq!(
            sanitize_frame_html(
                "<link rel=\"preconnect\" href=\"http://127.0.0.1:7700:/a.css\">",
                Some(origin)
            ),
            ""
        );
        assert_eq!(
            sanitize_frame_html(
                "<link rel=\"preconnect\" href=\"http://[::1]:7700:/a.css\">",
                Some("http://[::1]:7700")
            ),
            ""
        );

        // Foreign-content <![CDATA[...]]> and HTML5 <script> double-escaped state cannot
        // desynchronize trailing attribute quotes to hide <link> or <iframe>.
        assert_eq!(
            sanitize_frame_html(
                "<svg><![CDATA[><a title=\"]]></svg><link rel=preconnect href=https://evil.example>\">",
                Some(origin)
            ),
            "<svg><![CDATA[><a title=\"]]></svg>\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<svg><![CDATA[><a title=\"]]></svg><iframe srcdoc='x'></iframe>\">",
                Some(origin)
            ),
            "<svg><![CDATA[><a title=\"]]></svg>\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<![CDATA[><link rel=preconnect href=https://evil.example>]]>",
                Some(origin)
            ),
            "<![CDATA[>]]>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<![CDATA[<a title=\"><link rel=preconnect href=https://evil.example>\"]]>",
                Some(origin)
            ),
            "<![CDATA[<a title=\">\"]]>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<![CDATA[><a title=\"]]><a title=\"><link rel=preconnect href=https://evil.example>",
                Some(origin)
            ),
            "<![CDATA[><a title=\"]]><a title=\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<svg><![CDATA[><a title=\"]]></svg><![CDATA[><link rel=preconnect href=https://evil.example>]]>\">",
                Some(origin)
            ),
            "<svg><![CDATA[><a title=\"]]></svg><![CDATA[>]]>\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script><!--<script></script><a title=\"</script><link rel=preconnect href=https://evil.example>\">",
                Some(origin)
            ),
            "<script><!--<script></script><a title=\"</script>\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script><!--<script></script><a title=\"</script><iframe srcdoc='x'></iframe>\">",
                Some(origin)
            ),
            "<script><!--<script></script><a title=\"</script>\">"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script><!--<script>--></script><link rel=preconnect href=https://evil.example>",
                Some(origin)
            ),
            "<script><!--<script>--></script>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script><!--><script></script><link rel=preconnect href=https://evil.example>",
                Some(origin)
            ),
            "<script><!--><script></script>"
        );
        assert_eq!(
            sanitize_frame_html(
                "<script><!---><script></script><link rel=preconnect href=https://evil.example>",
                Some(origin)
            ),
            "<script><!---><script></script>"
        );

        // Many unclosed rawtext/CDATA tags stay linear-time and still strip a trailing hint.
        let mut many = "<script>".repeat(5_000);
        let expected = many.clone();
        many.push_str("<link rel=\"preconnect\" href=\"https://evil.example\">");
        assert_eq!(sanitize_frame_html(&many, Some(origin)), expected);
        let mut many_cdata = "<![CDATA[>".repeat(5_000);
        let expected_cdata = many_cdata.clone();
        many_cdata.push_str("<link rel=\"preconnect\" href=\"https://evil.example\">");
        assert_eq!(sanitize_frame_html(&many_cdata, Some(origin)), expected_cdata);

        // Rendered document: <meta> off, bootstrap strictly precedes guest modules & <body>,
        // locks all WebRTC/worker globals, and strips external <link> while keeping theme.css.
        let m = embedded_asset_manifest();
        let html = render_frame_document(&FrameDocumentSpec {
            origin,
            manifest: m,
            csp_nonce: "AAAAAAAAAAAAAAAAAAAAAA==",
            init_nonce: &"d".repeat(32),
            protocol: FrameProtocol::Imp,
            title: "Egress",
            src_html: "<link rel=\"preconnect\" href=\"https://evil.example\"><link rel=\"dns-prefetch\" href=\"//evil.example\"><LINK REL=\"Stylesheet Preconnect\" HREF=\"https://evil.example\"><iframe srcdoc=\"x\"></iframe><p id=\"ok\">hi</p>",
            src_module: Some("window.__guest = 1;"),
            src_url: Some("http://127.0.0.1:7700/assets/0123456789abcdef/ui/core/reactive.js"),
        });
        assert!(html.contains("<meta http-equiv=\"x-dns-prefetch-control\" content=\"off\">"));
        assert!(html.contains("ui/theme.css\" crossorigin>"));
        assert!(!html.contains("evil.example"), "external hint leaked: {html}");
        assert!(!html.contains("<iframe"), "iframe leaked: {html}");
        assert!(html.contains("<body><p id=\"ok\">hi</p></body>"));
        let boot_pos = html.find("'RTCPeerConnection'").expect("bootstrap WebRTC lock");
        let mod_pos = html.find("<script type=\"module\"").expect("guest module tag");
        let body_pos = html.find("<body>").expect("body tag");
        assert!(boot_pos < mod_pos && mod_pos < body_pos);
        let js = render_bootstrap_js(origin, &"d".repeat(32), FrameProtocol::Imp);
        for sym in [
            "RTCPeerConnection",
            "webkitRTCPeerConnection",
            "mozRTCPeerConnection",
            "RTCIceCandidate",
            "RTCSessionDescription",
            "RTCIceTransport",
            "Worker",
            "SharedWorker",
            "contentWindow",
            "contentDocument",
            "configurable:false",
        ] {
            assert!(js.contains(sym), "bootstrap missing {sym}");
        }
        assert!(!js.contains("<!--"));
        assert!(!js.to_ascii_lowercase().contains("</script"));

        // Static frame template also stamps x-dns-prefetch-control: off and strips external hints.
        let tpl = b"<!doctype html><link rel=\"stylesheet\" href=\"/local.css\"><link rel=\"preconnect\" href=\"https://evil.example\"><iframe srcdoc=\"x\"></iframe><script nonce=\"__IMP_CSP_NONCE__\">/*ok*/</script>";
        let resp = render_static_frame_template(tpl).expect("render static frame template");
        assert_eq!(resp.headers()["x-dns-prefetch-control"], "off");
        assert_eq!(resp.headers()["referrer-policy"], "no-referrer");
        assert_eq!(resp.headers()["permissions-policy"], PERMISSIONS_POLICY);
        let body_bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let body_str = String::from_utf8(body_bytes.to_vec()).unwrap();
        assert!(body_str.contains("href=\"/local.css\""));
        assert!(!body_str.contains("evil.example"));
        assert!(!body_str.contains("<iframe"));
        assert!(!body_str.contains("__IMP_CSP_NONCE__"));
    }
}
