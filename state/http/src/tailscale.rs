//! Tailscale transport hygiene, Funnel allowlist path guard, `tailscale`
//! identity header sanitization, and opt-in read-only
//! `GET /api/auth/remote-access` status probe.

use crate::auth::{
    ct_eq, hdr, map_external_login_to_human_principal, principal_node_revoked_reason,
    validate_non_default_principal, AuthContext,
    Principal, NOT_ACTIVE_MEMBER_REASON,
};
use crate::config::{authority_host, ApiError};
use crate::device_auth::{DeviceScope, WebCookieBundle};
use crate::local_io::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use crate::scoped_tokens::{
    full_store_members_table_spec, parse_member_role, parse_member_status,
};
use crate::server::{run_blocking, AppState};
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Datelike};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitError, CommitOp, Precondition,
    SqlVal, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::policy::preserve_human_profile_fields;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::io::{ErrorKind, Read as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

/// Request header stamped by Tailscale on public Funnel ingress.
pub(crate) const TAILSCALE_FUNNEL_HEADER: &str = "tailscale-funnel-request";
pub(crate) const TAILSCALE_USER_LOGIN_HEADER: &str = "tailscale-user-login";
pub(crate) const TAILSCALE_USER_NAME_HEADER: &str = "tailscale-user-name";
pub(crate) const TAILSCALE_USER_PIC_HEADER: &str = "tailscale-user-profile-pic";
pub(crate) const TAILSCALE_HEADERS_INFO_HEADER: &str = "tailscale-headers-info";

/// Maximum byte length of a single normalized `store.http.funnel_allow_paths` entry.
pub const MAX_FUNNEL_ALLOW_PATH_BYTES: usize = 256;
/// Hard ceiling on total `tailscale {status,serve status} --json` probe runtime.
pub const MAX_REMOTE_ACCESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Singleton Store node holding the atomic first-owner `TailscaleOwnerLogin` CAS
/// pin (`INV-CLOUD-04`). Immutable to client `/api/v1/commit` writes.
pub const TAILSCALE_OWNER_PIN_NODE_ID: &str = "store:tailscale_owner_pin";

const MAX_TAILSCALE_LOGIN_BYTES: usize = 254;
const MAX_TAILSCALE_NAME_BYTES: usize = 256;
const MAX_TAILSCALE_URL_BYTES: usize = 2048;
const MAX_PROBE_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PERCENT_DECODE_ROUNDS: usize = 4;
const DEFAULT_HTTP_PORT: u16 = 7710;

/// Returns `true` when `ip` lies in Tailscale's IPv6 ULA range (`fd7a:115c:a1e0::/48`).
pub(crate) fn is_tailscale_ipv6_ula(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

fn is_forbidden_funnel_auth_path(path: &str) -> bool {
    let lc = path.to_ascii_lowercase();
    lc == "/api/auth" || lc.starts_with("/api/auth/")
}

fn segment_prefix_match(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn strip_base_path<'a>(path: &'a str, base_path: &str) -> Option<&'a str> {
    if base_path.is_empty() {
        return Some(path);
    }
    let rest = path.strip_prefix(base_path)?;
    if rest.is_empty() {
        Some("/")
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

/// Validates and normalizes one `store.http.funnel_allow_paths` prefix.
///
/// Rejects empty values, root `"/"`, missing leading `'/'`, `"//"`, `.`/`..`
/// segments, query/fragment, wildcards, backslashes, percent-encoding, control
/// characters, whitespace, and `/api/auth` or `/api/auth/*`.
pub fn validate_funnel_allow_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("store.http.funnel_allow_paths entry must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("store.http.funnel_allow_paths entry must not be empty".into());
    }
    if trimmed == "/" {
        return Err("store.http.funnel_allow_paths must not allow root '/'".into());
    }
    if !trimmed.starts_with('/') {
        return Err(format!(
            "store.http.funnel_allow_paths entry '{trimmed}' must start with '/'"
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(format!(
            "store.http.funnel_allow_paths entry '{trimmed}' must not contain a query string or fragment"
        ));
    }
    if trimmed.contains("//") {
        return Err(format!(
            "store.http.funnel_allow_paths entry '{trimmed}' must not contain '//'"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "store.http.funnel_allow_paths entry '{trimmed}' contains unsupported characters"
        ));
    }
    let stripped = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if stripped.len() > MAX_FUNNEL_ALLOW_PATH_BYTES {
        return Err(format!(
            "store.http.funnel_allow_paths entry exceeds {MAX_FUNNEL_ALLOW_PATH_BYTES} bytes"
        ));
    }
    for seg in stripped[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "store.http.funnel_allow_paths entry '{trimmed}' must not contain empty, '.', or '..' segments"
            ));
        }
    }
    if is_forbidden_funnel_auth_path(stripped) {
        return Err(
            "store.http.funnel_allow_paths must not allow /api/auth or /api/auth/*".into(),
        );
    }
    Ok(stripped.to_string())
}

pub(crate) fn normalize_funnel_allow_paths(
    paths: &[String],
    base_path: &str,
) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for (idx, raw) in paths.iter().enumerate() {
        let norm = validate_funnel_allow_path(raw)
            .map_err(|e| format!("store.http.funnel_allow_paths[{idx}]: {e}"))?;
        if !base_path.is_empty() {
            if let Some(rel) = strip_base_path(&norm, base_path) {
                if rel == "/" {
                    return Err(format!(
                        "store.http.funnel_allow_paths[{idx}]: must not allow mounted root '{base_path}'"
                    ));
                }
                if is_forbidden_funnel_auth_path(rel) {
                    return Err(format!(
                        "store.http.funnel_allow_paths[{idx}]: must not allow /api/auth or /api/auth/*"
                    ));
                }
            }
        }
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_val(*bytes.get(i + 1)?)?;
            let lo = hex_val(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn decode_funnel_segment(seg: &str) -> Option<String> {
    if seg.is_empty() || seg == "." || seg == ".." {
        return None;
    }
    let mut cur = seg.to_string();
    for _ in 0..MAX_PERCENT_DECODE_ROUNDS {
        if !cur.contains('%') {
            return Some(cur);
        }
        let next = percent_decode_strict(&cur)?;
        if next.is_empty()
            || next == "."
            || next == ".."
            || next.chars().any(|c| c == '/' || c == '\\' || c.is_control())
        {
            return None;
        }
        cur = next;
    }
    (!cur.contains('%')).then_some(cur)
}

pub(crate) fn is_funnel_path_allowed(
    raw_path: &str,
    base_path: &str,
    allow_funnel: bool,
    allow_paths: &[String],
) -> bool {
    if !allow_funnel || allow_paths.is_empty() {
        return false;
    }
    if !raw_path.starts_with('/')
        || raw_path.contains("//")
        || raw_path
            .chars()
            .any(|c| c == '\\' || c == '?' || c == '#' || c.is_control())
    {
        return false;
    }
    let raw_norm = if raw_path.len() > 1 {
        raw_path.strip_suffix('/').unwrap_or(raw_path)
    } else {
        raw_path
    };
    if raw_norm == "/" {
        return false;
    }
    let mut decoded = String::with_capacity(raw_norm.len());
    for seg in raw_norm[1..].split('/') {
        let Some(dec) = decode_funnel_segment(seg) else {
            return false;
        };
        decoded.push('/');
        decoded.push_str(&dec);
    }
    if decoded == "/" || is_forbidden_funnel_auth_path(&decoded) {
        return false;
    }
    if base_path.is_empty() {
        return allow_paths
            .iter()
            .any(|p| segment_prefix_match(raw_norm, p) && segment_prefix_match(&decoded, p));
    }
    let dec_rel = strip_base_path(&decoded, base_path);
    let raw_rel = strip_base_path(raw_norm, base_path);
    if dec_rel.is_some_and(|r| r == "/" || is_forbidden_funnel_auth_path(r))
        || raw_rel.is_some_and(|r| r == "/" || is_forbidden_funnel_auth_path(r))
    {
        return false;
    }
    if let (Some(rr), Some(dr)) = (raw_rel, dec_rel) {
        return allow_paths.iter().any(|p| {
            (segment_prefix_match(rr, p) && segment_prefix_match(dr, p))
                || (segment_prefix_match(raw_norm, p) && segment_prefix_match(&decoded, p))
        });
    }
    segment_prefix_match(raw_norm, "/.well-known")
        && allow_paths
            .iter()
            .any(|p| segment_prefix_match(raw_norm, p) && segment_prefix_match(&decoded, p))
}

pub(crate) fn sanitize_tailscale_user_login(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TAILSCALE_LOGIN_BYTES || trimmed.contains("..") {
        return None;
    }
    let valid_local = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.ends_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
    };
    if let Some((local, domain)) = trimmed.split_once('@') {
        if !valid_local(local) || domain.is_empty() || domain.contains('@') {
            return None;
        }
        let domain_ok = domain.split('.').all(|lbl| {
            !lbl.is_empty()
                && lbl.len() <= 63
                && !lbl.starts_with('-')
                && !lbl.ends_with('-')
                && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        domain_ok.then(|| trimmed.to_string())
    } else {
        valid_local(trimmed).then(|| trimmed.to_string())
    }
}

/// Returns `true` when `raw` denotes a tagged or non-human Tailscale device
/// identity (such as `tagged-devices` or `tag:<name>`).
pub(crate) fn is_non_human_tailscale_login(raw: &str) -> bool {
    let lc = raw.trim().to_ascii_lowercase();
    let local = lc.split('@').next().unwrap_or(lc.as_str());
    lc == "tagged-devices"
        || local == "tagged-devices"
        || lc.starts_with("tag:")
        || local.starts_with("tag:")
}

/// Sanitizes a Tailscale login and rejects tagged/non-human device identities.
pub(crate) fn sanitize_tailscale_human_login(raw: &str) -> Option<String> {
    sanitize_tailscale_user_login(raw).filter(|s| !is_non_human_tailscale_login(s))
}

fn is_valid_tailscale_meta_url(raw: &str) -> bool {
    if raw.chars().any(char::is_control) {
        return false;
    }
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_TAILSCALE_URL_BYTES || t.chars().any(char::is_whitespace) {
        return false;
    }
    t.parse::<Uri>().ok().is_some_and(|u| {
        matches!(u.scheme_str(), Some(s) if s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http"))
            && u.authority().is_some()
    })
}

pub(crate) fn strip_tailscale_identity_headers(headers: &mut HeaderMap) {
    for name in [
        TAILSCALE_USER_LOGIN_HEADER,
        TAILSCALE_USER_NAME_HEADER,
        TAILSCALE_USER_PIC_HEADER,
        TAILSCALE_HEADERS_INFO_HEADER,
    ] {
        headers.remove(name);
    }
}

pub(crate) fn sanitize_trusted_tailscale_headers(headers: &mut HeaderMap) {
    let clean_login = hdr(headers, TAILSCALE_USER_LOGIN_HEADER)
        .and_then(sanitize_tailscale_user_login)
        .and_then(|s| HeaderValue::from_str(&s).ok());
    match clean_login {
        Some(hv) => {
            headers.insert(HeaderName::from_static(TAILSCALE_USER_LOGIN_HEADER), hv);
        }
        None => {
            headers.remove(TAILSCALE_USER_LOGIN_HEADER);
        }
    }
    let clean_name = hdr(headers, TAILSCALE_USER_NAME_HEADER)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= MAX_TAILSCALE_NAME_BYTES && !s.chars().any(char::is_control))
        .and_then(|s| HeaderValue::from_str(s).ok());
    match clean_name {
        Some(hv) => {
            headers.insert(HeaderName::from_static(TAILSCALE_USER_NAME_HEADER), hv);
        }
        None => {
            headers.remove(TAILSCALE_USER_NAME_HEADER);
        }
    }
    let clean_pic = hdr(headers, TAILSCALE_USER_PIC_HEADER)
        .filter(|s| is_valid_tailscale_meta_url(s))
        .and_then(|s| HeaderValue::from_str(s.trim()).ok());
    match clean_pic {
        Some(hv) => {
            headers.insert(HeaderName::from_static(TAILSCALE_USER_PIC_HEADER), hv);
        }
        None => {
            headers.remove(TAILSCALE_USER_PIC_HEADER);
        }
    }
    let clean_info = hdr(headers, TAILSCALE_HEADERS_INFO_HEADER)
        .filter(|s| is_valid_tailscale_meta_url(s))
        .and_then(|s| HeaderValue::from_str(s.trim()).ok());
    match clean_info {
        Some(hv) => {
            headers.insert(HeaderName::from_static(TAILSCALE_HEADERS_INFO_HEADER), hv);
        }
        None => {
            headers.remove(TAILSCALE_HEADERS_INFO_HEADER);
        }
    }
}

pub(crate) fn extract_trusted_tailscale_login(
    headers: &HeaderMap,
    trusted_proxy: bool,
) -> Option<String> {
    if !trusted_proxy || headers.contains_key(TAILSCALE_FUNNEL_HEADER) {
        return None;
    }
    hdr(headers, TAILSCALE_USER_LOGIN_HEADER).and_then(sanitize_tailscale_user_login)
}

/// Builds `<base>/pair#code=<qr_code>` for `https://` and loopback `http://` origins.
pub fn build_web_pair_url(base_url: &str, qr_code: &str) -> Option<String> {
    let uri = base_url.parse::<Uri>().ok()?;
    let scheme = uri.scheme_str()?;
    let is_https = scheme.eq_ignore_ascii_case("https");
    let is_loopback_http = scheme.eq_ignore_ascii_case("http")
        && uri
            .authority()
            .and_then(|a| authority_host(a.as_str()))
            .is_some_and(|h| is_loopback_host(&h));
    if !is_https && !is_loopback_http {
        return None;
    }
    let clean = base_url.trim_end_matches('/');
    Some(format!("{clean}/pair#code={qr_code}"))
}

// ── Opt-in read-only Tailscale probe (`GET /api/auth/remote-access`) ────────

/// Normalized Tailscale remote-access status reported by `GET /api/auth/remote-access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAccessState {
    Off,
    NotInstalled,
    DaemonStopped,
    NeedsLogin,
    NeedsMachineAuth,
    CertPending,
    Active,
    FunnelWarning,
}

/// Secret-free payload returned by `GET /api/auth/remote-access` and [`probe_remote_access`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccessStatus {
    pub ok: bool,
    pub state: RemoteAccessState,
    pub https_url: Option<String>,
    pub public_url: Option<String>,
    pub dns_name: Option<String>,
    pub tailnet_name: Option<String>,
    pub device_auth: bool,
    pub trusted_proxies_configured: bool,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub funnel_active: bool,
    pub hints: Vec<String>,
}

/// Inputs governing a single read-only, non-mutating Tailscale status probe.
#[derive(Debug, Clone)]
pub struct RemoteAccessProbeOptions {
    pub tailscale_bin: Option<PathBuf>,
    pub listen_port: u16,
    pub base_path: String,
    pub public_url: Option<String>,
    pub device_auth: bool,
    pub auth_configured: bool,
    pub trusted_proxies_configured: bool,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub timeout: Duration,
}

#[derive(Deserialize)]
struct TsStatusJson {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    self_node: Option<TsSelfNode>,
    #[serde(rename = "CurrentTailnet")]
    current_tailnet: Option<TsTailnet>,
    #[serde(rename = "CertDomains")]
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TsSelfNode {
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "KeyExpiry")]
    key_expiry: Option<String>,
}

#[derive(Deserialize)]
struct TsTailnet {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: Option<bool>,
}

#[derive(Default, Deserialize)]
struct TsServeJson {
    #[serde(rename = "TCP", default)]
    tcp: BTreeMap<String, TsServeTcp>,
    #[serde(rename = "Web", default)]
    web: BTreeMap<String, TsServeWeb>,
    #[serde(rename = "AllowFunnel", default)]
    allow_funnel: BTreeMap<String, bool>,
    #[serde(rename = "Foreground", default)]
    foreground: BTreeMap<String, TsServeJson>,
}

#[derive(Default, Deserialize)]
struct TsServeTcp {
    #[serde(rename = "HTTPS")]
    https: Option<bool>,
}

#[derive(Default, Deserialize)]
struct TsServeWeb {
    #[serde(rename = "Handlers", default)]
    handlers: BTreeMap<String, TsServeHandler>,
}

#[derive(Default, Deserialize)]
struct TsServeHandler {
    #[serde(rename = "Proxy")]
    proxy: Option<String>,
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    host.split('.').all(|lbl| {
        !lbl.is_empty()
            && lbl.len() <= 63
            && !lbl.starts_with('-')
            && !lbl.ends_with('-')
            && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn clean_dns_name(raw: Option<&str>) -> Option<String> {
    let norm = raw?.trim().trim_end_matches('.').to_ascii_lowercase();
    is_valid_dns_hostname(&norm).then_some(norm)
}

fn clean_tailnet_name(raw: Option<&str>) -> Option<String> {
    let t = raw?.trim();
    (!t.is_empty() && t.len() <= 128 && !t.chars().any(char::is_control)).then(|| t.to_string())
}

fn is_key_expired(raw: Option<&str>, now_ms: i64) -> bool {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(s) else {
        return false;
    };
    dt.year() > 1 && dt.timestamp_millis() <= now_ms
}

fn proxy_matches_local(raw: &str, port: u16, base_path: &str) -> bool {
    let Ok(uri) = raw.trim().parse::<Uri>() else {
        return false;
    };
    if !uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("http")) {
        return false;
    }
    let Some(auth) = uri.authority() else {
        return false;
    };
    let Some(host) = authority_host(auth.as_str()) else {
        return false;
    };
    if !is_loopback_host(&host) || auth.port_u16().unwrap_or(80) != port {
        return false;
    }
    let p = uri.path().trim_end_matches('/');
    p == base_path
}

fn parse_serve_host_port(key: &str) -> Option<(String, u16)> {
    let (host_raw, port_raw) = key.rsplit_once(':')?;
    let host = clean_dns_name(Some(host_raw))?;
    let port = port_raw.parse::<u16>().ok().filter(|&p| p >= 1)?;
    Some((host, port))
}

fn scan_serve_config(
    cfg: &TsServeJson,
    listen_port: u16,
    base_path: &str,
) -> (Option<(String, u16, bool)>, Vec<u16>) {
    let mut matched: Option<(String, u16, bool)> = None;
    let mut funnel_ports = Vec::new();
    let want_mount = if base_path.is_empty() { "/" } else { base_path };
    for entry in std::iter::once(cfg).chain(cfg.foreground.values()) {
        for (hp, &enabled) in &entry.allow_funnel {
            if enabled {
                let port = hp
                    .rsplit_once(':')
                    .and_then(|(_, p)| p.parse::<u16>().ok())
                    .unwrap_or(443);
                if !funnel_ports.contains(&port) {
                    funnel_ports.push(port);
                }
            }
        }
        if matched.is_none() {
            for (hp, web) in &entry.web {
                let Some((host, https_port)) = parse_serve_host_port(hp) else {
                    continue;
                };
                let hit = web.handlers.iter().any(|(mount, handler)| {
                    let norm_mount = if mount.len() > 1 {
                        mount.trim_end_matches('/')
                    } else {
                        mount.as_str()
                    };
                    handler.proxy.as_deref().is_some_and(|p| {
                        (norm_mount == want_mount && proxy_matches_local(p, listen_port, base_path))
                            || (!base_path.is_empty()
                                && norm_mount == "/"
                                && proxy_matches_local(p, listen_port, ""))
                    })
                });
                if hit {
                    let tcp_https = entry
                        .tcp
                        .get(&https_port.to_string())
                        .is_some_and(|t| t.https == Some(true));
                    matched = Some((host, https_port, tcp_https));
                    break;
                }
            }
        }
    }
    funnel_ports.sort_unstable();
    (matched, funnel_ports)
}

fn make_status(
    opts: &RemoteAccessProbeOptions,
    state: RemoteAccessState,
    hints: Vec<String>,
) -> RemoteAccessStatus {
    RemoteAccessStatus {
        ok: true,
        state,
        https_url: None,
        public_url: opts.public_url.clone(),
        dns_name: None,
        tailnet_name: None,
        device_auth: opts.device_auth,
        trusted_proxies_configured: opts.trusted_proxies_configured,
        allow_funnel: opts.allow_funnel,
        funnel_allow_paths: opts.funnel_allow_paths.clone(),
        funnel_active: false,
        hints,
    }
}

fn tailscale_up_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Run `tailscale up` to sign in, then `imp up --tailscale`."
    } else {
        "Run `sudo tailscale up` to sign in, then `imp up --tailscale`."
    }
}

fn daemon_stopped_hint(timed_out: bool) -> Vec<String> {
    if timed_out {
        return vec![
            "Tailscale status probe timed out after 2 s. Check `tailscale status` and retry."
                .into(),
        ];
    }
    if cfg!(target_os = "macos") {
        vec!["Open Tailscale.app to start the daemon, then run `imp up --tailscale`.".into()]
    } else {
        vec![
            "Start tailscaled (`sudo systemctl enable --now tailscaled`), then run `imp up --tailscale`."
                .into(),
        ]
    }
}

fn not_installed_hints() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec![
            "Install Tailscale from https://tailscale.com/download/mac (and enable the CLI), then run `imp up --tailscale`."
                .into(),
        ]
    } else {
        vec![
            "Install Tailscale from https://tailscale.com/download/linux, then run `imp up --tailscale`."
                .into(),
        ]
    }
}

enum StatusCheck {
    Running(TsStatusJson),
    Done(RemoteAccessStatus),
}

fn classify_status_only(
    opts: &RemoteAccessProbeOptions,
    status_bytes: &[u8],
    now_ms: i64,
) -> StatusCheck {
    let Ok(parsed) = serde_json::from_slice::<TsStatusJson>(status_bytes) else {
        return StatusCheck::Done(make_status(
            opts,
            RemoteAccessState::DaemonStopped,
            vec!["Could not parse `tailscale status --json`. Check `tailscale status`.".into()],
        ));
    };
    let dns_name = clean_dns_name(parsed.self_node.as_ref().and_then(|s| s.dns_name.as_deref()));
    let tailnet_name = clean_tailnet_name(
        parsed
            .current_tailnet
            .as_ref()
            .and_then(|t| t.name.as_deref()),
    );
    let with_meta = |state, hints| {
        let mut st = make_status(opts, state, hints);
        st.dns_name = dns_name.clone();
        st.tailnet_name = tailnet_name.clone();
        StatusCheck::Done(st)
    };
    match parsed.backend_state.as_deref().map(str::trim) {
        Some("Running") => {
            let expiry = parsed
                .self_node
                .as_ref()
                .and_then(|s| s.key_expiry.as_deref());
            if is_key_expired(expiry, now_ms) {
                return with_meta(
                    RemoteAccessState::NeedsLogin,
                    vec![format!("Tailscale node key expired. {}", tailscale_up_hint())],
                );
            }
            StatusCheck::Running(parsed)
        }
        Some("NeedsMachineAuth") => with_meta(
            RemoteAccessState::NeedsMachineAuth,
            vec![
                "Approve this machine at https://login.tailscale.com/admin/machines, then run `imp up --tailscale`."
                    .into(),
            ],
        ),
        Some("Starting") => with_meta(
            RemoteAccessState::DaemonStopped,
            vec!["Tailscale is still starting. Check `tailscale status` and retry.".into()],
        ),
        _ => with_meta(
            RemoteAccessState::NeedsLogin,
            vec![tailscale_up_hint().into()],
        ),
    }
}

pub fn classify_running_with_serve(
    opts: &RemoteAccessProbeOptions,
    status_bytes: &[u8],
    serve_bytes: &[u8],
    now_ms: i64,
) -> RemoteAccessStatus {
    let status = match classify_status_only(opts, status_bytes, now_ms) {
        StatusCheck::Running(s) => s,
        StatusCheck::Done(out) => return out,
    };
    let dns_name = clean_dns_name(status.self_node.as_ref().and_then(|s| s.dns_name.as_deref()));
    let tailnet_name = clean_tailnet_name(
        status
            .current_tailnet
            .as_ref()
            .and_then(|t| t.name.as_deref()),
    );
    let trimmed = std::str::from_utf8(serve_bytes).ok().map(str::trim);
    let serve: TsServeJson = match trimmed {
        Some("") | Some("null") => TsServeJson::default(),
        Some(s) => match serde_json::from_str(s) {
            Ok(v) => v,
            Err(_) => {
                let mut st = make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    vec![
                        "Could not parse `tailscale serve status --json`. Check `tailscale serve status`."
                            .into(),
                    ],
                );
                st.dns_name = dns_name;
                st.tailnet_name = tailnet_name;
                return st;
            }
        },
        None => {
            return make_status(
                opts,
                RemoteAccessState::DaemonStopped,
                vec!["Invalid UTF-8 from `tailscale serve status --json`.".into()],
            );
        }
    };

    let (matched, funnel_ports) = scan_serve_config(&serve, opts.listen_port, &opts.base_path);
    let https_url = matched.as_ref().map(|(host, port, _)| {
        if *port == 443 {
            format!("https://{host}{}", opts.base_path)
        } else {
            format!("https://{host}:{port}{}", opts.base_path)
        }
    });
    let funnel_active = !funnel_ports.is_empty();
    let magic_dns_ok = status
        .current_tailnet
        .as_ref()
        .is_none_or(|t| t.magic_dns_enabled != Some(false));

    let (state, mut hints) = if funnel_active {
        let port = funnel_ports[0];
        let mut h = vec![format!(
            "Tailscale Funnel is enabled; disable public exposure with `tailscale funnel --https={port} off`."
        )];
        if opts.allow_funnel {
            h.push(
                "`store.http.allow_funnel = true` limits Funnel ingress to `store.http.funnel_allow_paths`."
                    .into(),
            );
        } else {
            h.push(
                "Store HTTP currently rejects all Funnel requests with HTTP 403 (`store.http.allow_funnel = false`)."
                    .into(),
            );
        }
        (RemoteAccessState::FunnelWarning, h)
    } else if let Some((ref host, _, tcp_https)) = matched {
        let cert_domain_ok = status.cert_domains.as_ref().is_some_and(|domains| {
            domains
                .iter()
                .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(host))
        });
        if !magic_dns_ok || !cert_domain_ok || !tcp_https {
            (
                RemoteAccessState::CertPending,
                vec![
                    "Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns."
                        .into(),
                    format!(
                        "Check certificate readiness with `tailscale cert {host}` or `imp status`."
                    ),
                ],
            )
        } else {
            (
                RemoteAccessState::Active,
                vec![
                    "Pair a device via POST /api/auth/pair/start, or stop serving with `imp down --tailscale-off`."
                        .into(),
                ],
            )
        }
    } else {
        let mut h = vec![format!(
            "Run `imp up --tailscale --port {}` to publish over private Tailscale HTTPS.",
            opts.listen_port
        )];
        if !magic_dns_ok || dns_name.is_none() {
            h.push(
                "Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns."
                    .into(),
            );
        }
        (RemoteAccessState::Off, h)
    };

    if matches!(
        state,
        RemoteAccessState::Active
            | RemoteAccessState::CertPending
            | RemoteAccessState::FunnelWarning
    ) {
        if !opts.auth_configured {
            hints.push(
                "Configure an AuthBackend / DeviceAuthStore before sharing on a tailnet.".into(),
            );
        }
        if !opts.trusted_proxies_configured {
            hints.push(
                "Add `127.0.0.1/32` and `::1/128` to `store.http.trusted_proxies`."
                    .into(),
            );
        }
        if let (Some(ref live), Some(ref configured)) = (&https_url, &opts.public_url) {
            if live != configured {
                hints.push(
                    "`store.http.public_url` differs from the active Tailscale HTTPS URL.".into(),
                );
            }
        }
    }

    let mut out = make_status(opts, state, hints);
    out.https_url = https_url;
    out.dns_name = dns_name;
    out.tailnet_name = tailnet_name;
    out.funnel_active = funnel_active;
    out
}

const TAILSCALE_OPERATOR_CMD: &str = "sudo tailscale set --operator=$USER";
const MAX_TAILSCALE_SOCKET_PATH_BYTES: usize = 1024;
const MAX_DISCOVERED_TAILSCALE_SOCKETS: usize = 8;
const MAX_PROC_CMDLINE_BYTES: u64 = 64 * 1024;
const MAX_ERROR_SCAN_BYTES: usize = 16 * 1024;
const MAX_PS_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// Returns `true` when `tailscale` output indicates a socket or operator permission failure.
pub fn is_tailscale_permission_error(output: &str) -> bool {
    let lc = output.to_ascii_lowercase();
    lc.contains("permission denied")
        || lc.contains("access denied")
        || lc.contains("operation not permitted")
        || lc.contains("operator")
        || lc.contains("must be run as root")
        || lc.contains("requires root")
}

/// Returns `true` when `tailscale` output indicates the local `tailscaled` daemon or socket
/// could not be reached.
pub fn is_tailscale_daemon_unreachable(output: &str) -> bool {
    let lc = output.to_ascii_lowercase();
    lc.contains("failed to connect to local tailscale")
        || lc.contains("is tailscale running")
        || lc.contains("is tailscaled running")
        || lc.contains("daemon not running")
        || lc.contains("tailscaled is not running")
        || lc.contains("tailscale is not running")
        || lc.contains("connection refused")
        || lc.contains("no such file or directory")
        || lc.contains("dial unix")
        || lc.contains("cannot connect to")
}

/// Returns `true` when a failed `tailscale status --json` call warrants trying alternate
/// binaries or discovered `tailscaled` Unix sockets.
pub fn is_tailscale_socket_retryable(output: &str) -> bool {
    is_tailscale_daemon_unreachable(output) || is_tailscale_permission_error(output)
}

fn shell_quote_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'.' | b'-'))
    {
        s.into_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Formats the actionable remediation for a root-owned `tailscaled` socket or operator
/// permission error.
pub fn tailscale_operator_hint(socket: Option<&Path>) -> String {
    match socket {
        Some(sock) => {
            let quoted = shell_quote_path(sock);
            format!(
                "Grant your user Tailscale operator access with `{TAILSCALE_OPERATOR_CMD}` \
                 (for socket {quoted}: `sudo tailscale --socket {quoted} set --operator=$USER`) and retry."
            )
        }
        None => format!(
            "Grant your user Tailscale operator access with `{TAILSCALE_OPERATOR_CMD}` and retry."
        ),
    }
}

/// Returns the standard macOS and Linux `tailscaled` Unix socket paths in probe order.
pub fn default_tailscale_socket_paths(xdg_runtime_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = vec![
        PathBuf::from("/var/run/tailscaled.socket"),
        PathBuf::from(crate::config::DEFAULT_TAILSCALED_SOCKET),
        PathBuf::from("/run/tailscale/tailscaled.sock"),
    ];
    if let Some(dir) = xdg_runtime_dir.filter(|d| !d.as_os_str().is_empty()) {
        out.push(dir.join("tailscale/tailscaled.sock"));
    }
    out
}

/// Inputs for bounded, read-only `tailscaled` Unix socket discovery.
#[derive(Debug, Clone, Default)]
pub struct TailscaleSocketDiscovery {
    pub ps_bin: Option<PathBuf>,
    pub path: Option<OsString>,
    pub proc_dir: Option<PathBuf>,
    pub known_sockets: Vec<PathBuf>,
    pub euid: u32,
}

impl TailscaleSocketDiscovery {
    fn from_process() -> Self {
        let path = std::env::var_os("PATH");
        let ps_bin = find_executable_in_path(path.as_deref(), "ps");
        let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty());
        Self {
            ps_bin,
            path,
            proc_dir: cfg!(target_os = "linux").then(|| PathBuf::from("/proc")),
            known_sockets: default_tailscale_socket_paths(xdg_runtime.as_deref().map(Path::new)),
            euid: current_euid(),
        }
    }
}

/// Verified `tailscaled` Unix sockets discovered from running processes and known paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveredTailscaleSockets {
    pub sockets: Vec<PathBuf>,
    pub permission_denied: Option<PathBuf>,
}

/// Returns the current process effective UID on Unix, or `0` on non-Unix platforms.
pub fn current_euid() -> u32 {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn find_executable_in_path(path_var: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path_var?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|cand| is_executable_file(cand))
}

fn strip_matching_quotes(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn validate_tailscale_socket_path(raw: &str) -> Option<PathBuf> {
    let clean = strip_matching_quotes(raw.trim()).trim();
    if clean.is_empty()
        || clean.len() > MAX_TAILSCALE_SOCKET_PATH_BYTES
        || !clean.starts_with('/')
        || clean.chars().any(char::is_control)
    {
        return None;
    }
    let path = PathBuf::from(clean);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    Some(path)
}

fn is_tailscaled_executable(arg0: &str) -> bool {
    let clean = strip_matching_quotes(arg0.trim());
    Path::new(clean).file_name().and_then(OsStr::to_str) == Some("tailscaled")
}

fn parse_tailscaled_socket_from_argv<'a>(
    args: impl IntoIterator<Item = &'a str>,
) -> Option<PathBuf> {
    let mut iter = args.into_iter();
    if !is_tailscaled_executable(iter.next()?) {
        return None;
    }
    let mut found = None;
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(val) = arg
            .strip_prefix("--socket=")
            .or_else(|| arg.strip_prefix("-socket="))
        {
            found = validate_tailscale_socket_path(val);
        } else if arg == "--socket" || arg == "-socket" {
            found = iter.next().and_then(validate_tailscale_socket_path);
        }
    }
    found
}

fn parse_tailscaled_sockets_from_ps_line(line: &str) -> Vec<PathBuf> {
    let tokens: Vec<&str> = line.split_ascii_whitespace().collect();
    let Some(&first_tok) = tokens.first() else {
        return Vec::new();
    };
    let flag_start = if is_tailscaled_executable(first_tok) {
        1
    } else if first_tok.starts_with('/') {
        let Some(i) = tokens.iter().position(|t| t.starts_with('-')) else {
            return Vec::new();
        };
        if i > 1
            && tokens[1..i].iter().all(|t| !t.starts_with('/'))
            && is_tailscaled_executable(&tokens[..i].join(" "))
        {
            i
        } else {
            return Vec::new();
        }
    } else {
        return Vec::new();
    };

    let mut found = Vec::new();
    let mut idx = flag_start;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "--" {
            break;
        }
        let (val, next_idx) = if let Some(v) = tok
            .strip_prefix("--socket=")
            .or_else(|| tok.strip_prefix("-socket="))
        {
            (v, idx + 1)
        } else if tok == "--socket" || tok == "-socket" {
            let Some(&v) = tokens.get(idx + 1) else {
                found.clear();
                break;
            };
            (v, idx + 2)
        } else {
            idx += 1;
            continue;
        };
        found.clear();
        if let Some(p) = validate_tailscale_socket_path(val) {
            found.push(p);
        }
        // `ps` emits unquoted spaces; also emit the span up to the next flag so
        // socket paths under directories like `Application Support` are found.
        let mut end_idx = next_idx;
        while end_idx < tokens.len() && !tokens[end_idx].starts_with('-') {
            end_idx += 1;
        }
        if end_idx > next_idx {
            let mut joined = String::from(val);
            for part in &tokens[next_idx..end_idx] {
                joined.push(' ');
                joined.push_str(part);
            }
            if let Some(p) = validate_tailscale_socket_path(&joined) {
                if !found.contains(&p) {
                    found.push(p);
                }
            }
        }
        idx = next_idx;
    }
    found
}

#[cfg(unix)]
fn is_trusted_socket_uid(uid: u32, euid: u32) -> bool {
    uid == 0 || uid == euid
}

fn scan_proc_tailscaled_sockets(proc_dir: &Path, euid: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(proc_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.is_empty() || !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !is_trusted_socket_uid(meta.uid(), euid) {
                continue;
            }
        }
        #[cfg(not(unix))]
        let _ = euid;
        let Ok(file) = std::fs::File::open(entry.path().join("cmdline")) else {
            continue;
        };
        let mut buf = Vec::new();
        if file.take(MAX_PROC_CMDLINE_BYTES).read_to_end(&mut buf).is_err() || buf.is_empty() {
            continue;
        }
        let args = buf
            .strip_suffix(b"\0")
            .unwrap_or(&buf)
            .split(|&b| b == 0)
            .map(|part| std::str::from_utf8(part).unwrap_or(""));
        if let Some(sock) = parse_tailscaled_socket_from_argv(args) {
            out.push(sock);
        }
    }
}

enum SocketCheck {
    Usable,
    PermissionDenied,
    Skip,
}

fn inspect_tailscale_socket(path: &Path, euid: u32) -> SocketCheck {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let sym_meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                return SocketCheck::PermissionDenied;
            }
            Err(_) => return SocketCheck::Skip,
        };
        let meta = if sym_meta.file_type().is_symlink() {
            if !is_trusted_socket_uid(sym_meta.uid(), euid) {
                return SocketCheck::Skip;
            }
            match std::fs::metadata(path) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    return SocketCheck::PermissionDenied;
                }
                Err(_) => return SocketCheck::Skip,
            }
        } else {
            sym_meta
        };
        if meta.file_type().is_socket() && is_trusted_socket_uid(meta.uid(), euid) {
            SocketCheck::Usable
        } else {
            SocketCheck::Skip
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, euid);
        SocketCheck::Skip
    }
}

/// Discovers deduplicated, trusted `tailscaled` Unix sockets (owned by root or `cfg.euid`)
/// from running `tailscaled` processes (`ps` and optional Linux `/proc`) and known socket paths.
pub async fn discover_tailscale_sockets(
    cfg: &TailscaleSocketDiscovery,
    ps_timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> DiscoveredTailscaleSockets {
    let mut raw = Vec::new();
    if let Some(ref ps_bin) = cfg.ps_bin {
        if !ps_timeout.is_zero() {
            let mut cmd = Command::new(ps_bin);
            scrub_std_child_env(&mut cmd);
            if let Some(ref path) = cfg.path {
                cmd.env("PATH", path);
            } else {
                cmd.env_remove("PATH");
            }
            cmd.args(["-ww", "-eo", "args="]);
            if let Ok(CommandRunOutcome::Exited { code: 0, stdout, .. }) =
                run_command_pgid(cmd, ps_timeout, cancel).await
            {
                if stdout.len() <= MAX_PROBE_OUTPUT_BYTES {
                    let text = String::from_utf8_lossy(&stdout);
                    for line in text.lines() {
                        raw.extend(parse_tailscaled_sockets_from_ps_line(line));
                    }
                }
            }
        }
    }
    if let Some(ref proc_dir) = cfg.proc_dir {
        scan_proc_tailscaled_sockets(proc_dir, cfg.euid, &mut raw);
    }
    raw.extend(cfg.known_sockets.iter().cloned());

    let mut result = DiscoveredTailscaleSockets::default();
    let mut seen_canon: Vec<PathBuf> = Vec::new();
    for cand in raw {
        if result.sockets.len() >= MAX_DISCOVERED_TAILSCALE_SOCKETS {
            break;
        }
        if result.sockets.contains(&cand) {
            continue;
        }
        match inspect_tailscale_socket(&cand, cfg.euid) {
            SocketCheck::Usable => {
                if let Ok(canon) = std::fs::canonicalize(&cand) {
                    if seen_canon.contains(&canon) {
                        continue;
                    }
                    seen_canon.push(canon);
                }
                result.sockets.push(cand);
            }
            SocketCheck::PermissionDenied => {
                if result.permission_denied.is_none() {
                    result.permission_denied = Some(cand);
                }
            }
            SocketCheck::Skip => {}
        }
    }
    result
}

enum ProbeCmdErr {
    NotInstalled,
    TimedOut,
    PermissionDenied,
    Unreachable,
    Failed,
}

fn classify_probe_failure(stdout: &[u8], stderr: &[u8]) -> ProbeCmdErr {
    let err_slice = &stderr[..stderr.len().min(MAX_ERROR_SCAN_BYTES)];
    let out_slice = &stdout[..stdout.len().min(MAX_ERROR_SCAN_BYTES)];
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(err_slice),
        String::from_utf8_lossy(out_slice)
    );
    if is_tailscale_permission_error(&combined) {
        ProbeCmdErr::PermissionDenied
    } else if is_tailscale_daemon_unreachable(&combined) {
        ProbeCmdErr::Unreachable
    } else {
        ProbeCmdErr::Failed
    }
}

async fn run_tailscale_json(
    bin: &Path,
    socket: Option<&Path>,
    args: &[&str],
    budget: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, ProbeCmdErr> {
    if budget.is_zero() {
        return Err(ProbeCmdErr::TimedOut);
    }
    let mut cmd = Command::new(bin);
    scrub_std_child_env(&mut cmd);
    if let Some(sock) = socket {
        cmd.arg("--socket").arg(sock);
    }
    cmd.args(args);
    match run_command_pgid(cmd, budget, cancel).await {
        Ok(CommandRunOutcome::Exited { code: 0, stdout, .. })
            if stdout.len() <= MAX_PROBE_OUTPUT_BYTES =>
        {
            Ok(stdout)
        }
        Ok(CommandRunOutcome::Exited { code, stdout, stderr }) if code != 0 => {
            Err(classify_probe_failure(&stdout, &stderr))
        }
        Ok(CommandRunOutcome::TimedOut) => Err(ProbeCmdErr::TimedOut),
        Ok(_) => Err(ProbeCmdErr::Failed),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(ProbeCmdErr::NotInstalled),
        Err(_) => Err(ProbeCmdErr::Failed),
    }
}

const MACOS_TAILSCALE_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn non_running_status_rank(state: &RemoteAccessState, permission_denied: bool) -> u8 {
    match state {
        RemoteAccessState::NotInstalled => 0,
        RemoteAccessState::DaemonStopped if permission_denied => 2,
        RemoteAccessState::DaemonStopped => 1,
        _ => 3,
    }
}

fn status_for_probe_err(
    opts: &RemoteAccessProbeOptions,
    err: &ProbeCmdErr,
    socket: Option<&Path>,
) -> RemoteAccessStatus {
    match err {
        ProbeCmdErr::NotInstalled => {
            make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints())
        }
        ProbeCmdErr::TimedOut => make_status(
            opts,
            RemoteAccessState::DaemonStopped,
            daemon_stopped_hint(true),
        ),
        ProbeCmdErr::PermissionDenied => make_status(
            opts,
            RemoteAccessState::DaemonStopped,
            vec![tailscale_operator_hint(socket)],
        ),
        ProbeCmdErr::Unreachable | ProbeCmdErr::Failed => make_status(
            opts,
            RemoteAccessState::DaemonStopped,
            daemon_stopped_hint(false),
        ),
    }
}

pub(crate) fn tailscale_probe_candidates<'a>(
    explicit: Option<&'a Path>,
    fallback: Option<&'a Path>,
) -> Vec<&'a Path> {
    if let Some(bin) = explicit {
        return vec![bin];
    }
    let primary = Path::new("tailscale");
    let mut out = vec![primary];
    if let Some(app_cli) = fallback {
        if app_cli != primary && is_executable_file(app_cli) {
            out.push(app_cli);
        }
    }
    out
}

/// Executes a bounded (`<= 2 s`), read-only `tailscale {status,serve status} --json`
/// probe with scrubbed child environment and zero host mutation.
pub async fn probe_remote_access(
    opts: &RemoteAccessProbeOptions,
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    let fallback = cfg!(target_os = "macos").then(|| Path::new(MACOS_TAILSCALE_APP_CLI));
    let candidates = tailscale_probe_candidates(opts.tailscale_bin.as_deref(), fallback);
    let discovery = TailscaleSocketDiscovery::from_process();
    probe_remote_access_with_discovery(opts, &candidates, &discovery, cancel).await
}

#[cfg(test)]
pub(crate) async fn probe_remote_access_with_candidates(
    opts: &RemoteAccessProbeOptions,
    candidates: &[&Path],
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    probe_remote_access_with_discovery(
        opts,
        candidates,
        &TailscaleSocketDiscovery::default(),
        cancel,
    )
    .await
}

pub(crate) async fn probe_remote_access_with_discovery(
    opts: &RemoteAccessProbeOptions,
    candidates: &[&Path],
    discovery: &TailscaleSocketDiscovery,
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    let cap = opts.timeout.min(MAX_REMOTE_ACCESS_PROBE_TIMEOUT);
    let deadline = tokio::time::Instant::now() + cap;
    let mut best_early: Option<(u8, RemoteAccessStatus)> = None;
    let mut selected: Option<(&Path, Option<PathBuf>, Vec<u8>, i64)> = None;
    let mut first_installed: Option<&Path> = None;
    let mut saw_socket_retryable = false;
    let record_early = |best: &mut Option<(u8, RemoteAccessStatus)>,
                        st: RemoteAccessStatus,
                        perm_denied: bool| {
        let rank = non_running_status_rank(&st.state, perm_denied);
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            *best = Some((rank, st));
        }
    };
    for (idx, &bin) in candidates.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        // Reserve half the remaining budget so a hung primary CLI (e.g. Homebrew tailscale
        // talking to a stopped socket) cannot starve a running macOS Tailscale.app fallback.
        let budget = if idx + 1 < candidates.len() && remaining > Duration::from_millis(2) {
            remaining / 2
        } else {
            remaining
        };
        match run_tailscale_json(bin, None, &["status", "--json"], budget, cancel).await {
            Ok(b) => {
                first_installed.get_or_insert(bin);
                let now_ms = epoch_now_ms();
                match classify_status_only(opts, &b, now_ms) {
                    StatusCheck::Running(_) => {
                        selected = Some((bin, None, b, now_ms));
                        break;
                    }
                    StatusCheck::Done(st) => record_early(&mut best_early, st, false),
                }
            }
            Err(err) => {
                if !matches!(err, ProbeCmdErr::NotInstalled) {
                    first_installed.get_or_insert(bin);
                }
                let perm_denied = matches!(err, ProbeCmdErr::PermissionDenied);
                if perm_denied || matches!(err, ProbeCmdErr::Unreachable) {
                    saw_socket_retryable = true;
                }
                record_early(&mut best_early, status_for_probe_err(opts, &err, None), perm_denied);
            }
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            break;
        }
    }

    if selected.is_none()
        && saw_socket_retryable
        && !cancel.is_some_and(CancellationToken::is_cancelled)
    {
        if let Some(bin) = first_installed {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if !remaining.is_zero() {
                let ps_budget = (remaining / 2)
                    .max(Duration::from_millis(1))
                    .min(remaining)
                    .min(MAX_PS_DISCOVERY_TIMEOUT);
                let discovered = discover_tailscale_sockets(discovery, ps_budget, cancel).await;
                let total = discovered.sockets.len();
                for (idx, sock) in discovered.sockets.into_iter().enumerate() {
                    if cancel.is_some_and(CancellationToken::is_cancelled) {
                        break;
                    }
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let budget = if idx + 1 < total && rem > Duration::from_millis(2) {
                        rem / 2
                    } else {
                        rem
                    };
                    match run_tailscale_json(
                        bin,
                        Some(&sock),
                        &["status", "--json"],
                        budget,
                        cancel,
                    )
                    .await
                    {
                        Ok(b) => {
                            let now_ms = epoch_now_ms();
                            match classify_status_only(opts, &b, now_ms) {
                                StatusCheck::Running(_) => {
                                    selected = Some((bin, Some(sock), b, now_ms));
                                    break;
                                }
                                StatusCheck::Done(st) => record_early(&mut best_early, st, false),
                            }
                        }
                        Err(err) => {
                            let perm_denied = matches!(err, ProbeCmdErr::PermissionDenied);
                            record_early(
                                &mut best_early,
                                status_for_probe_err(opts, &err, Some(&sock)),
                                perm_denied,
                            );
                        }
                    }
                }
                if selected.is_none() {
                    if let Some(ref denied) = discovered.permission_denied {
                        record_early(
                            &mut best_early,
                            status_for_probe_err(
                                opts,
                                &ProbeCmdErr::PermissionDenied,
                                Some(denied),
                            ),
                            true,
                        );
                    }
                }
            }
        }
    }

    let Some((bin, socket, status_bytes, now_ms)) = selected else {
        return best_early.map(|(_, st)| st).unwrap_or_else(|| {
            make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints())
        });
    };
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let serve_bytes = match run_tailscale_json(
        bin,
        socket.as_deref(),
        &["serve", "status", "--json"],
        remaining,
        cancel,
    )
    .await
    {
        Ok(b) => b,
        Err(err) => return status_for_probe_err(opts, &err, socket.as_deref()),
    };
    classify_running_with_serve(opts, &status_bytes, &serve_bytes, now_ms)
}

fn parse_listen_port(bind: &str) -> u16 {
    bind.trim()
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .filter(|&p| p >= 1)
        .unwrap_or(DEFAULT_HTTP_PORT)
}

/// `GET /api/auth/remote-access` — owner-only, opt-in read-only Tailscale
/// status probe (disabled with `404` unless `store.http.enable_tailscale_probe`
/// is `true`).
pub(crate) async fn handle_get_remote_access(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    if !state.config.enable_tailscale_probe {
        return Err(ApiError::not_found(
            "tailscale remote-access probe is disabled",
        ));
    }
    let trusted_proxies_configured = state.config.trusted_proxies.iter().any(|cidr| {
        cidr.contains(IpAddr::V4(Ipv4Addr::LOCALHOST))
            || cidr.contains(IpAddr::V6(Ipv6Addr::LOCALHOST))
    });
    let bound_port = state.bound_port.load(std::sync::atomic::Ordering::Acquire);
    let listen_port = if bound_port > 0 {
        bound_port
    } else {
        parse_listen_port(&state.config.bind)
    };
    let opts = RemoteAccessProbeOptions {
        tailscale_bin: state.tailscale_bin.clone(),
        listen_port,
        base_path: state.config.base_path.clone(),
        public_url: state.config.public_url_opt().map(str::to_string),
        device_auth: state.device_auth.is_some(),
        auth_configured: !state.auth_backend.auth_modes().is_empty(),
        trusted_proxies_configured,
        allow_funnel: state.config.allow_funnel,
        funnel_allow_paths: state.config.funnel_allow_paths.clone(),
        timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
    };
    let status = probe_remote_access(&opts, Some(&state.shutdown)).await;
    let mut resp = (StatusCode::OK, Json(status)).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Authorization"),
    );
    Ok(resp)
}

// ── M3.1 Unix-socket `tailscaled` LocalAPI `whois` identity auth ────────────

const MAX_WHOIS_RESPONSE_BYTES: usize = 512 * 1024;
pub const DEFAULT_WHOIS_TIMEOUT: Duration = Duration::from_secs(2);

/// Verified peer credentials attached to connections accepted on a Tailscale
/// Serve Unix domain socket (`SO_PEERCRED` / `LOCAL_PEERCRED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailscaleUnixPeerCred {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

impl axum::extract::connect_info::Connected<
    axum::serve::IncomingStream<'_, TailscaleServeUnixListener>,
> for TailscaleUnixPeerCred
{
    fn connect_info(
        stream: axum::serve::IncomingStream<'_, TailscaleServeUnixListener>,
    ) -> Self {
        *stream.remote_addr()
    }
}

/// Verified identity returned by `tailscaled` LocalAPI `/localapi/v0/whois`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleWhoisIdentity {
    pub login_name: String,
    pub display_name: Option<String>,
    pub user_id: Option<u64>,
    pub node_id: Option<u64>,
    pub node_stable_id: Option<String>,
    pub node_name: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Deserialize)]
struct LocalApiWhoisJson {
    #[serde(rename = "Node")]
    node: Option<LocalApiWhoisNode>,
    #[serde(rename = "UserProfile")]
    user_profile: Option<LocalApiWhoisUser>,
}

#[derive(Deserialize)]
struct LocalApiWhoisNode {
    #[serde(rename = "ID")]
    id: Option<u64>,
    #[serde(rename = "StableID")]
    stable_id: Option<String>,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Tags", default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct LocalApiWhoisUser {
    #[serde(rename = "ID")]
    id: Option<u64>,
    #[serde(rename = "LoginName")]
    login_name: Option<String>,
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
}

/// Verifies `stream.peer_cred()` UID matches `expected_uid`.
pub(crate) fn verify_unix_peer_uid(
    stream: &UnixStream,
    expected_uid: u32,
) -> Result<TailscaleUnixPeerCred, ApiError> {
    #[cfg(unix)]
    {
        let cred = stream
            .peer_cred()
            .map_err(|_| ApiError::forbidden_reason("failed to verify Unix peer credentials"))?;
        if cred.uid() != expected_uid {
            return Err(ApiError::forbidden_reason(
                "untrusted Unix socket peer UID",
            ));
        }
        Ok(TailscaleUnixPeerCred {
            uid: cred.uid(),
            gid: cred.gid(),
            pid: cred.pid(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (stream, expected_uid);
        Err(ApiError::forbidden_reason(
            "Unix peer credentials require a Unix host",
        ))
    }
}

/// [`axum::serve::Listener`] wrapper over [`tokio::net::UnixListener`] that
/// checks `SO_PEERCRED` (`peer_cred().uid() == expected_uid`) at accept time.
pub struct TailscaleServeUnixListener {
    inner: UnixListener,
    expected_uid: u32,
    socket_path: PathBuf,
}

impl TailscaleServeUnixListener {
    /// Binds a Unix domain socket for `tailscale serve` with strict `0600` permissions.
    pub fn bind(path: impl AsRef<Path>, expected_uid: u32) -> io::Result<Self> {
        let socket_path = path.as_ref().to_path_buf();
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileTypeExt;
                    if !meta.file_type().is_socket() {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "refusing to remove non-socket file at serve_socket path",
                        ));
                    }
                }
                std::fs::remove_file(&socket_path)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let inner = UnixListener::bind(&socket_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self {
            inner,
            expected_uid,
            socket_path,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub const fn expected_uid(&self) -> u32 {
        self.expected_uid
    }
}

impl Drop for TailscaleServeUnixListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl axum::serve::Listener for TailscaleServeUnixListener {
    type Io = UnixStream;
    type Addr = TailscaleUnixPeerCred;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => match verify_unix_peer_uid(&stream, self.expected_uid) {
                    Ok(cred) => return (stream, cred),
                    Err(_) => {
                        drop(stream);
                    }
                },
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        #[cfg(unix)]
        {
            Ok(TailscaleUnixPeerCred {
                uid: self.expected_uid,
                gid: 0,
                pid: None,
            })
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Unix sockets are unsupported on this platform",
            ))
        }
    }
}

fn percent_encode_query_val(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(
                char::from_digit((b >> 4) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit((b & 0x0f) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunked whois response".into());
        };
        let line = std::str::from_utf8(&raw[pos..pos + rel_end])
            .map_err(|_| "non-UTF-8 chunk size".to_string())?;
        let hex_len = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_len, 16)
            .map_err(|_| "invalid chunk size in whois response".to_string())?;
        pos += rel_end + 2;
        if size == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(size) > MAX_WHOIS_RESPONSE_BYTES {
            return Err("whois response exceeds maximum size".into());
        }
        let end = pos
            .checked_add(size)
            .filter(|&e| e + 2 <= raw.len())
            .ok_or_else(|| "truncated chunk payload in whois response".to_string())?;
        out.extend_from_slice(&raw[pos..end]);
        if &raw[end..end + 2] != b"\r\n" {
            return Err("malformed chunk terminator in whois response".into());
        }
        pos = end + 2;
    }
}

fn parse_http_json_response(buf: &[u8]) -> Result<Vec<u8>, ApiError> {
    let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(ApiError::unauthorized("malformed tailscaled whois response"));
    };
    let head_str = std::str::from_utf8(&buf[..hdr_end])
        .map_err(|_| ApiError::unauthorized("malformed tailscaled whois header"))?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ApiError::unauthorized("missing HTTP status from tailscaled"))?;
    if status_code != 200 {
        return Err(ApiError::unauthorized("tailscaled whois rejected peer"));
    }
    let mut is_chunked = false;
    let mut content_len: Option<usize> = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.trim().eq_ignore_ascii_case("content-length") {
                content_len = val.trim().parse::<usize>().ok();
            }
        }
    }
    let body = &buf[hdr_end + 4..];
    if is_chunked {
        decode_chunked_body(body).map_err(|_| ApiError::unauthorized("invalid whois chunked body"))
    } else if let Some(len) = content_len {
        body.get(..len)
            .map(|s| s.to_vec())
            .ok_or_else(|| ApiError::unauthorized("truncated tailscaled whois body"))
    } else {
        Ok(body.to_vec())
    }
}

pub(crate) fn parse_single_forwarded_ip(headers: &HeaderMap) -> Result<SocketAddr, ApiError> {
    let raw = hdr(headers, "x-forwarded-for")
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(','))
        .ok_or_else(|| {
            ApiError::unauthorized("single-IP X-Forwarded-For header is required on Serve Unix socket")
        })?;
    if let Ok(sa) = raw.parse::<SocketAddr>() {
        return Ok(sa);
    }
    let ip: IpAddr = raw
        .parse()
        .map_err(|_| ApiError::unauthorized("invalid X-Forwarded-For IP"))?;
    Ok(SocketAddr::new(ip, 0))
}

/// Queries `tailscaled` LocalAPI `/localapi/v0/whois?addr=<addr>` over its Unix socket.
pub(crate) async fn query_tailscaled_whois(
    socket_path: &Path,
    remote_addr: SocketAddr,
    timeout: Duration,
) -> Result<TailscaleWhoisIdentity, ApiError> {
    if socket_path.as_os_str().is_empty() {
        return Err(ApiError::unauthorized("tailscaled socket path is empty"));
    }
    let addr_param = if remote_addr.port() == 0 {
        remote_addr.ip().to_string()
    } else {
        remote_addr.to_string()
    };
    let enc = percent_encode_query_val(&addr_param);
    let req = format!(
        "GET /localapi/v0/whois?addr={enc} HTTP/1.1\r\nHost: local-tailscaled.sock\r\nSec-Tailscale: localapi\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    let path_owned = socket_path.to_path_buf();
    let raw = tokio::time::timeout(timeout, async move {
        let mut stream = UnixStream::connect(&path_owned)
            .await
            .map_err(|_| ApiError::unauthorized("failed to connect to tailscaled LocalAPI socket"))?;
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|_| ApiError::unauthorized("failed writing tailscaled whois request"))?;
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|_| ApiError::unauthorized("failed reading tailscaled whois response"))?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_WHOIS_RESPONSE_BYTES {
                return Err(ApiError::unauthorized("tailscaled whois response exceeds limit"));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok(buf)
    })
    .await
    .map_err(|_| ApiError::unauthorized("tailscaled whois request timed out"))??;

    let body = parse_http_json_response(&raw)?;
    let parsed: LocalApiWhoisJson = serde_json::from_slice(&body)
        .map_err(|_| ApiError::unauthorized("invalid tailscaled whois JSON"))?;
    let node = parsed.node;
    let tags = node
        .as_ref()
        .map(|n| {
            n.tags
                .iter()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !tags.is_empty() {
        return Err(ApiError::tailscale_human_required(
            "tagged Tailscale nodes cannot authenticate as human users",
        ));
    }
    let user = parsed.user_profile.ok_or_else(|| {
        ApiError::tailscale_human_required("Tailscale peer has no human user profile")
    })?;
    let raw_login = user
        .login_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::tailscale_human_required("Tailscale peer has no human LoginName")
        })?;
    if is_non_human_tailscale_login(raw_login) {
        return Err(ApiError::tailscale_human_required(
            "tagged Tailscale device peers cannot authenticate as human users",
        ));
    }
    let login_name = sanitize_tailscale_human_login(raw_login)
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| ApiError::unauthorized("invalid LoginName in tailscaled whois"))?;
    let display_name = user
        .display_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control));
    Ok(TailscaleWhoisIdentity {
        login_name,
        display_name,
        user_id: user.id,
        node_id: node.as_ref().and_then(|n| n.id),
        node_stable_id: node.as_ref().and_then(|n| n.stable_id.clone()),
        node_name: node.as_ref().and_then(|n| n.name.clone()),
        tags,
    })
}

/// Persisted first-owner Tailscale identity pin stored at [`TAILSCALE_OWNER_PIN_NODE_ID`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleOwnerPin {
    pub owner_login: String,
    pub principal: String,
    pub claimed_at_ms: i64,
}

enum PinLookup {
    Absent,
    Valid(TailscaleOwnerPin),
    Corrupt,
}

fn inspect_tailscale_owner_pin(backend: &dyn StoreBackend) -> Result<PinLookup, ApiError> {
    match backend.read(StoreRead::Node {
        id: TAILSCALE_OWNER_PIN_NODE_ID.to_string(),
    }) {
        Ok(StoreReadResult::Node(None)) => Ok(PinLookup::Absent),
        Ok(StoreReadResult::Node(Some(n))) if n.deleted => Ok(PinLookup::Absent),
        Ok(StoreReadResult::Node(Some(n))) => {
            let Some(raw_login) = n.body.get("owner_login").and_then(|v| v.as_str()) else {
                return Ok(PinLookup::Corrupt);
            };
            let Some(clean_login) = sanitize_tailscale_human_login(raw_login) else {
                return Ok(PinLookup::Corrupt);
            };
            let Some(raw_principal) = n.body.get("principal").and_then(|v| v.as_str()) else {
                return Ok(PinLookup::Corrupt);
            };
            if validate_non_default_principal("tailscale owner principal", raw_principal).is_err()
                || !Principal::parse(raw_principal).is_ok_and(|p| p.is_human())
            {
                return Ok(PinLookup::Corrupt);
            }
            let claimed_at_ms = n
                .body
                .get("claimed_at_ms")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            Ok(PinLookup::Valid(TailscaleOwnerPin {
                owner_login: clean_login.to_ascii_lowercase(),
                principal: raw_principal.to_string(),
                claimed_at_ms,
            }))
        }
        Ok(_) | Err(_) => Err(ApiError::internal()),
    }
}

/// Reads the persisted Mode A first-owner `TailscaleOwnerLogin` pin, if claimed.
pub fn read_tailscale_owner_pin(
    backend: &dyn StoreBackend,
) -> Result<Option<TailscaleOwnerPin>, String> {
    match inspect_tailscale_owner_pin(backend) {
        Ok(PinLookup::Absent) => Ok(None),
        Ok(PinLookup::Valid(pin)) => Ok(Some(pin)),
        Ok(PinLookup::Corrupt) => Err("corrupt store:tailscale_owner_pin record".into()),
        Err(_) => Err("failed reading store:tailscale_owner_pin".into()),
    }
}

/// Maps a verified lowercase human `Tailscale-User-Login` to a valid multi-user
/// `Principal::Human`, falling back to a collision-resistant `human:ts_<stem>_<8hex>`
/// identifier when the email local part is reserved (e.g. `owner@example.com`),
/// exceeds 24 bytes, or contains `+`.
pub(crate) fn map_tailscale_login_to_member_principal(
    canonical_login: &str,
) -> Result<Principal, ApiError> {
    if let Ok(p) = map_external_login_to_human_principal(canonical_login, &[]) {
        if crate::scoped_tokens::validate_human_member_principal(
            "principal",
            p.as_str(),
            ApiError::forbidden,
        )
        .is_ok()
        {
            return Ok(p);
        }
    }
    let local = canonical_login.split('@').next().unwrap_or(canonical_login);
    let mut stem = String::with_capacity(11);
    for b in local.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            stem.push(b as char);
            if stem.len() == 11 {
                break;
            }
        }
    }
    if stem.is_empty() {
        stem.push('u');
    }
    let digest = Sha256::digest(canonical_login.as_bytes());
    let suffix = hex::encode(&digest[..4]);
    let candidate = format!("human:ts_{stem}_{suffix}");
    crate::scoped_tokens::validate_human_member_principal(
        "principal",
        &candidate,
        ApiError::forbidden,
    )
    .map_err(|_| {
        ApiError::forbidden_reason("Tailscale login cannot map to a valid human principal")
    })?;
    Principal::parse(&candidate).map_err(|_| {
        ApiError::forbidden_reason("Tailscale login cannot map to a valid human principal")
    })
}

enum ExternalBinding {
    Unbound,
    Bound { iss: String, sub: String },
    Malformed,
}

struct FullMemberRow {
    columns: BTreeMap<String, SqlVal>,
    role: Option<&'static str>,
    status: Option<&'static str>,
    external_binding: ExternalBinding,
    version: u64,
}

pub(crate) fn role_to_device_scope(role: &str, in_ro: bool) -> Option<DeviceScope> {
    let scope = match role {
        "owner" => DeviceScope::Owner,
        "admin" => DeviceScope::Full,
        "member" => DeviceScope::Peer,
        "guest" => DeviceScope::ReadOnly,
        _ => return None,
    };
    Some(if in_ro { DeviceScope::ReadOnly } else { scope })
}

fn read_full_member_row(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<FullMemberRow>, ApiError> {
    let spec = full_store_members_table_spec();
    let req = StoreRead::TableGet {
        table: "store_members".into(),
        pk: SqlVal::Text(principal.to_string()),
    };
    match backend.try_read_table_spec(&spec, req) {
        Ok(None) | Ok(Some(StoreReadResult::TableRow(None))) => Ok(None),
        Ok(Some(StoreReadResult::TableRow(Some(row)))) => {
            let role = match row.columns.get("role") {
                Some(SqlVal::Text(s)) => parse_member_role(s),
                _ => None,
            };
            let status = match row.columns.get("status") {
                Some(SqlVal::Text(s)) => parse_member_status(s),
                _ => None,
            };
            let external_binding =
                match (row.columns.get("external_iss"), row.columns.get("external_sub")) {
                    (None | Some(SqlVal::Null), None | Some(SqlVal::Null)) => {
                        ExternalBinding::Unbound
                    }
                    (Some(SqlVal::Text(iss)), Some(SqlVal::Text(sub))) => {
                        let iss = iss.trim();
                        let sub = sub.trim();
                        if iss.is_empty() || sub.is_empty() {
                            ExternalBinding::Malformed
                        } else {
                            ExternalBinding::Bound {
                                iss: iss.to_ascii_lowercase(),
                                sub: sub.to_ascii_lowercase(),
                            }
                        }
                    }
                    _ => ExternalBinding::Malformed,
                };
            let version = row.version.unwrap_or(0);
            Ok(Some(FullMemberRow {
                columns: row.columns,
                role,
                status,
                external_binding,
                version,
            }))
        }
        Ok(_) | Err(_) => Err(ApiError::internal()),
    }
}

/// Admits an explicitly invited active `store_members` principal strictly when
/// `external_iss = "tailscale"` and `external_sub` matches `canonical_login` in
/// constant time (no cross-domain TOFU binding of unbound non-owner rows; an
/// unbound `owner` row is admitted only when it explicitly matched configured
/// `TailscaleOwnerLogin` and its binding commit succeeds on a writable Store).
fn try_admit_invited_tailscale_member(
    state: &AppState,
    principal: &Principal,
    canonical_login: &str,
    in_ro: bool,
    allow_unpinned_owner: bool,
) -> Result<Option<DeviceScope>, ApiError> {
    let backend = state.store.backend().as_ref();
    if principal_node_revoked_reason(backend, principal)?.is_some() {
        return Ok(None);
    }
    let Some(row) = read_full_member_row(backend, principal.as_str())? else {
        return Ok(None);
    };
    if row.status != Some("active") {
        return Ok(None);
    }
    let Some(role) = row.role else {
        return Ok(None);
    };
    let Some(scope) = role_to_device_scope(role, in_ro) else {
        return Ok(None);
    };
    match &row.external_binding {
        ExternalBinding::Bound { iss, sub } if iss == "tailscale" => {
            if !ct_eq(sub.as_bytes(), canonical_login.as_bytes()) {
                return Ok(None);
            }
        }
        ExternalBinding::Unbound
            if role == "owner"
                && allow_unpinned_owner
                && !state.config.read_only
                && row.version > 0 =>
        {
            let now_ms = backend.now_ms();
            let mut values = row.columns.clone();
            values.insert(
                "principal".into(),
                SqlVal::Text(principal.as_str().to_string()),
            );
            values.insert("external_iss".into(), SqlVal::Text("tailscale".into()));
            values.insert(
                "external_sub".into(),
                SqlVal::Text(canonical_login.to_string()),
            );
            values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));
            let pre = vec![Precondition::TableVersion {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.as_str().to_string()),
                expected: row.version,
            }];
            let ops = vec![CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.as_str().to_string()),
                values,
                actor: principal.as_str().to_string(),
                silent: false,
            }];
            if state.store.commit_as(&Caller::store(), &pre, &ops).is_err() {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }

    Ok(Some(scope))
}

pub(crate) struct TailscaleAuthOutcome {
    pub(crate) principal: Principal,
    pub(crate) device_scope: DeviceScope,
    pub(crate) claimed_cookies: Option<WebCookieBundle>,
}

fn verify_against_pin(
    state: &AppState,
    cfg: &crate::config::TailscaleIdentityConfig,
    identity: &TailscaleWhoisIdentity,
    pin: &TailscaleOwnerPin,
    in_ro: bool,
) -> Result<TailscaleAuthOutcome, ApiError> {
    if ct_eq(pin.owner_login.as_bytes(), identity.login_name.as_bytes()) {
        if !cfg.owner_login.is_empty()
            && !ct_eq(cfg.owner_login.as_bytes(), identity.login_name.as_bytes())
        {
            return Err(ApiError::tailscale_owner_mismatch(
                "Tailscale login does not match configured TailscaleOwnerLogin",
            ));
        }
        let principal = Principal::parse(&pin.principal).map_err(|_| ApiError::forbidden())?;
        let backend = state.store.backend().as_ref();
        if let Some(reason) = principal_node_revoked_reason(backend, &principal)? {
            return Err(ApiError::forbidden_reason(reason));
        }
        let Some(row) = read_full_member_row(backend, principal.as_str())? else {
            return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
        };
        if row.status != Some("active") {
            return Err(ApiError::forbidden_reason("member_revoked"));
        }
        let Some(device_scope) = row.role.and_then(|role| role_to_device_scope(role, in_ro)) else {
            return Err(ApiError::forbidden_reason("invalid store_members role"));
        };
        return Ok(TailscaleAuthOutcome {
            principal,
            device_scope,
            claimed_cookies: None,
        });
    }

    // Distinct tailnet login after owner is pinned: admit ONLY if explicitly
    // invited as an active distinct member in `store_members`; otherwise 403.
    let candidate = map_tailscale_login_to_member_principal(&identity.login_name)?;
    if candidate.as_str() != pin.principal {
        if let Some(scope) =
            try_admit_invited_tailscale_member(state, &candidate, &identity.login_name, in_ro, false)?
        {
            return Ok(TailscaleAuthOutcome {
                principal: candidate,
                device_scope: scope,
                claimed_cookies: None,
            });
        }
    }
    Err(ApiError::tailscale_owner_mismatch(
        "Tailscale login does not match claimed store owner and has no active invite",
    ))
}

pub(crate) fn resolve_or_claim_tailscale_owner(
    state: &AppState,
    identity: &TailscaleWhoisIdentity,
) -> Result<TailscaleAuthOutcome, ApiError> {
    let cfg = &state.config.auth.tailscale;
    let in_ro = cfg
        .read_only_users
        .iter()
        .any(|u| u.eq_ignore_ascii_case(&identity.login_name));
    let backend = state.store.backend().as_ref();

    match inspect_tailscale_owner_pin(backend)? {
        PinLookup::Corrupt => {
            return Err(ApiError::forbidden_reason(
                "corrupt Tailscale owner pin; refusing access",
            ));
        }
        PinLookup::Valid(pin) => {
            return verify_against_pin(state, cfg, identity, &pin, in_ro);
        }
        PinLookup::Absent => {}
    }

    let matches_cfg_owner = !cfg.owner_login.is_empty()
        && ct_eq(cfg.owner_login.as_bytes(), identity.login_name.as_bytes());
    let has_device_owner = match state.device_auth.as_ref() {
        Some(dev) => dev
            .has_active_owner_device()
            .map_err(|_| ApiError::internal())?,
        None => false,
    };

    let admit_unpinned = |candidate: Principal| -> Result<TailscaleAuthOutcome, ApiError> {
        if let Some(scope) = try_admit_invited_tailscale_member(
            state,
            &candidate,
            &identity.login_name,
            in_ro,
            matches_cfg_owner,
        )? {
            return Ok(TailscaleAuthOutcome {
                principal: candidate,
                device_scope: scope,
                claimed_cookies: None,
            });
        }
        Err(ApiError::tailscale_owner_mismatch(
            "store owner is already established; Tailscale login is not authorized",
        ))
    };

    let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
    if has_members || (cfg.owner_login.is_empty() && has_device_owner) {
        return admit_unpinned(map_tailscale_login_to_member_principal(&identity.login_name)?);
    }

    // Store has an empty roster and zero pin: enforce `TailscaleOwnerLogin` pin when set.
    if !cfg.owner_login.is_empty() && !matches_cfg_owner {
        return Err(ApiError::tailscale_owner_mismatch(
            "Tailscale login does not match configured TailscaleOwnerLogin",
        ));
    }
    if in_ro {
        return Err(ApiError::tailscale_owner_mismatch(
            "read-only Tailscale login cannot claim store ownership",
        ));
    }
    if state.config.read_only {
        return Err(ApiError::forbidden_reason("store is read-only"));
    }

    let principal = map_tailscale_login_to_member_principal(&identity.login_name)?;
    let principal_str = principal.as_str().to_string();
    if let Some(reason) = principal_node_revoked_reason(backend, &principal)? {
        return Err(ApiError::forbidden_reason(reason));
    }
    let Some(bare_handle) = principal_str.strip_prefix("human:") else {
        return Err(ApiError::forbidden());
    };
    let colliding_agent = format!("agent:{bare_handle}");
    let existing_node = match backend.read(StoreRead::Node {
        id: principal_str.clone(),
    }) {
        Ok(StoreReadResult::Node(None)) => None,
        Ok(StoreReadResult::Node(Some(n))) if n.deleted => None,
        Ok(StoreReadResult::Node(Some(n))) => Some(n),
        Ok(_) | Err(_) => return Err(ApiError::internal()),
    };
    let existing_node_ver = existing_node.as_ref().map_or(0, |n| n.version);

    state
        .store
        .ensure_table_spec(&full_store_members_table_spec())
        .map_err(|_| ApiError::internal())?;
    if store_members_is_populated(backend).map_err(|_| ApiError::internal())? {
        return match inspect_tailscale_owner_pin(backend)? {
            PinLookup::Valid(pin) => verify_against_pin(state, cfg, identity, &pin, in_ro),
            PinLookup::Corrupt => Err(ApiError::forbidden_reason(
                "corrupt Tailscale owner pin; refusing access",
            )),
            PinLookup::Absent => admit_unpinned(principal),
        };
    }

    let now_ms = backend.now_ms();
    let mut values = BTreeMap::new();
    values.insert("principal".into(), SqlVal::Text(principal_str.clone()));
    values.insert("external_iss".into(), SqlVal::Text("tailscale".into()));
    values.insert(
        "external_sub".into(),
        SqlVal::Text(identity.login_name.clone()),
    );
    values.insert("role".into(), SqlVal::Text("owner".into()));
    values.insert("status".into(), SqlVal::Text("active".into()));
    values.insert("invited_by".into(), SqlVal::Text(principal_str.clone()));
    values.insert("joined_at_ms".into(), SqlVal::Int(now_ms));
    values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));

    // Single-winner CAS anchored on singleton `store:tailscale_owner_pin` (expected: 0):
    // under any number of concurrent first-owner requests from distinct tailnet users,
    // strictly one transaction commits and every contender fails closed with 403.
    let pre = vec![
        Precondition::NodeVersion {
            id: TAILSCALE_OWNER_PIN_NODE_ID.to_string(),
            expected: 0,
        },
        Precondition::TableVersion {
            table: "store_members".into(),
            pk: SqlVal::Text(principal_str.clone()),
            expected: 0,
        },
        Precondition::NodeVersion {
            id: colliding_agent,
            expected: 0,
        },
        Precondition::NodeVersion {
            id: principal_str.clone(),
            expected: existing_node_ver,
        },
    ];
    let mut owner_body = serde_json::Map::with_capacity(3);
    owner_body.insert(
        "principal".into(),
        serde_json::Value::String(principal_str.clone()),
    );
    owner_body.insert("role".into(), serde_json::Value::String("owner".into()));
    owner_body.insert(
        "tailscale_login".into(),
        serde_json::Value::String(identity.login_name.clone()),
    );
    preserve_human_profile_fields(existing_node.as_ref().map(|n| &n.body), &mut owner_body);
    let ops = vec![
        CommitOp::PutNode {
            id: Some(TAILSCALE_OWNER_PIN_NODE_ID.to_string()),
            tags: vec!["system".into(), "auth:tailscale_owner_pin".into()],
            owner: principal_str.clone(),
            body: json!({
                "owner_login": identity.login_name,
                "principal": principal_str,
                "claimed_at_ms": now_ms,
            }),
        },
        CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(principal_str.clone()),
            values,
            actor: principal_str.clone(),
            silent: false,
        },
        CommitOp::PutNode {
            id: Some(principal_str.clone()),
            tags: vec!["actor".into(), "human".into(), "role:owner".into()],
            owner: principal_str.clone(),
            body: serde_json::Value::Object(owner_body),
        },
    ];

    match state.store.commit_as(&Caller::store(), &pre, &ops) {
        Ok(_) => {
            state.invalidate_and_bump_acl();
            let claimed_cookies = match state.device_auth.as_ref() {
                Some(dev) => Some(
                    dev.issue_direct_web_cookies(
                        &principal_str,
                        DeviceScope::Owner,
                        identity.display_name.as_deref(),
                        Some("tailscale-web"),
                        Some(identity.login_name.clone()),
                    )
                    .map_err(|_| ApiError::internal())?,
                ),
                None => None,
            };
            Ok(TailscaleAuthOutcome {
                principal,
                device_scope: DeviceScope::Owner,
                claimed_cookies,
            })
        }
        Err(CommitError::PreconditionFailed(_)) => match inspect_tailscale_owner_pin(backend)? {
            PinLookup::Valid(winner_pin) => {
                verify_against_pin(state, cfg, identity, &winner_pin, in_ro)
            }
            PinLookup::Absent | PinLookup::Corrupt => Err(ApiError::tailscale_owner_mismatch(
                "concurrent Tailscale first-owner claim rejected",
            )),
        },
        Err(other) => Err(ApiError::from_commit_error(other)),
    }
}

pub(crate) async fn verify_tailscale_unix_whois(
    peer_cred: TailscaleUnixPeerCred,
    cfg: &crate::config::TailscaleIdentityConfig,
    headers: &HeaderMap,
) -> Result<TailscaleWhoisIdentity, ApiError> {
    if headers.contains_key(TAILSCALE_FUNNEL_HEADER) {
        return Err(ApiError::forbidden_reason(
            "Tailscale Funnel requests are not accepted",
        ));
    }
    let expected_uid = cfg.expected_daemon_uid.unwrap_or(0);
    if peer_cred.uid != expected_uid {
        return Err(ApiError::forbidden_reason("untrusted Unix socket peer UID"));
    }
    let client_addr = parse_single_forwarded_ip(headers)?;
    let identity = query_tailscaled_whois(
        Path::new(&cfg.tailscaled_socket),
        client_addr,
        DEFAULT_WHOIS_TIMEOUT,
    )
    .await?;

    if headers.contains_key(TAILSCALE_USER_LOGIN_HEADER) {
        let Some(raw_hdr) = hdr(headers, TAILSCALE_USER_LOGIN_HEADER) else {
            return Err(ApiError::forbidden_reason(
                "invalid Tailscale-User-Login header",
            ));
        };
        if is_non_human_tailscale_login(raw_hdr) {
            return Err(ApiError::tailscale_human_required(
                "tagged Tailscale device peers cannot authenticate as human users",
            ));
        }
        let Some(hdr_login) = sanitize_tailscale_human_login(raw_hdr) else {
            return Err(ApiError::forbidden_reason(
                "invalid Tailscale-User-Login header",
            ));
        };
        if !hdr_login.eq_ignore_ascii_case(&identity.login_name) {
            return Err(ApiError::forbidden_reason(
                "Tailscale-User-Login header does not match tailscaled whois identity",
            ));
        }
    }
    Ok(identity)
}

/// Verifies a request accepted on [`TailscaleServeUnixListener`] via `SO_PEERCRED`
/// and live `query_tailscaled_whois`, enforcing either Cloud Mode A single-winner
/// first-owner CAS claim (`owner_login` / `auto_claim_owner`) or the explicit
/// `allow_users` / `read_only_users` allowlist.
pub(crate) async fn authenticate_and_claim_tailscale_unix_request(
    state: &AppState,
    peer_cred: TailscaleUnixPeerCred,
    headers: &HeaderMap,
) -> Result<TailscaleAuthOutcome, ApiError> {
    let cfg = &state.config.auth.tailscale;
    let identity = verify_tailscale_unix_whois(peer_cred, cfg, headers).await?;

    if cfg.auto_claim_owner || !cfg.owner_login.is_empty() {
        let state_owned = state.clone();
        return run_blocking(move || resolve_or_claim_tailscale_owner(&state_owned, &identity))
            .await;
    }

    let in_ro = cfg
        .read_only_users
        .iter()
        .any(|u| u.eq_ignore_ascii_case(&identity.login_name));
    let in_full = cfg
        .allow_users
        .iter()
        .any(|u| u.eq_ignore_ascii_case(&identity.login_name));

    let device_scope = if in_ro {
        DeviceScope::ReadOnly
    } else if in_full {
        DeviceScope::Full
    } else {
        return Err(ApiError::forbidden_reason(
            "Tailscale user is not in allow_users",
        ));
    };
    let principal = map_external_login_to_human_principal(&identity.login_name, &[])
    .map_err(|_| {
        ApiError::forbidden_reason("Tailscale login cannot map to a valid human principal")
    })?;

    Ok(TailscaleAuthOutcome {
        principal,
        device_scope,
        claimed_cookies: None,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn store_http_probe_remote_access_falls_back_to_running_app_cli_for_status_and_serve() {
        let tmp = tempfile::tempdir().unwrap();
        let write_exe = |path: &Path, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };

        let primary_log = tmp.path().join("primary.log");
        let primary = tmp.path().join("brew/tailscale");
        write_exe(
            &primary,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho 'failed to connect to local Tailscale service; is Tailscale running?' >&2\nexit 1\n",
                primary_log.display()
            ),
        );

        let app_log = tmp.path().join("app.log");
        let app_cli = tmp.path().join("Applications/Tailscale.app/Contents/MacOS/Tailscale");
        write_exe(
            &app_cli,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  status) printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"mac.tail1234.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1234.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"mac.tail1234.ts.net\"]}}' ;;\n  serve) printf '%s\\n' '{{\"TCP\":{{\"443\":{{\"HTTPS\":true}}}},\"Web\":{{\"mac.tail1234.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:7710\"}}}}}}}}}}' ;;\nesac\n",
                app_log.display()
            ),
        );

        assert_eq!(
            tailscale_probe_candidates(None, Some(&app_cli)),
            vec![Path::new("tailscale"), app_cli.as_path()]
        );
        assert_eq!(
            tailscale_probe_candidates(Some(&primary), Some(&app_cli)),
            vec![primary.as_path()]
        );
        assert_eq!(
            tailscale_probe_candidates(None, Some(&tmp.path().join("missing/Tailscale"))),
            vec![Path::new("tailscale")]
        );

        let opts = RemoteAccessProbeOptions {
            tailscale_bin: None,
            listen_port: 7710,
            base_path: String::new(),
            public_url: Some("https://mac.tail1234.ts.net".into()),
            device_auth: true,
            auth_configured: true,
            trusted_proxies_configured: true,
            allow_funnel: false,
            funnel_allow_paths: Vec::new(),
            timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
        };

        let res = probe_remote_access_with_candidates(&opts, &[&primary, &app_cli], None).await;
        assert_eq!(res.state, RemoteAccessState::Active);
        assert_eq!(res.https_url.as_deref(), Some("https://mac.tail1234.ts.net"));
        assert_eq!(std::fs::read_to_string(&primary_log).unwrap(), "status --json\n");
        assert_eq!(
            std::fs::read_to_string(&app_log).unwrap(),
            "status --json\nserve status --json\n"
        );

        let missing = tmp.path().join("missing/tailscale");
        let stopped = probe_remote_access_with_candidates(&opts, &[&missing, &primary], None).await;
        assert_eq!(stopped.state, RemoteAccessState::DaemonStopped);

        let _ = std::fs::remove_file(&primary_log);
        let running_first =
            probe_remote_access_with_candidates(&opts, &[&app_cli, &primary], None).await;
        assert_eq!(running_first.state, RemoteAccessState::Active);
        assert!(!primary_log.exists());
    }

    #[test]
    fn tailscaled_socket_parsing_handles_flag_forms_spaces_and_rejects_spoofs() {
        assert_eq!(
            parse_tailscaled_socket_from_argv(["/opt/homebrew/bin/tailscaled", "--socket", "/custom/ts.sock"]),
            Some(PathBuf::from("/custom/ts.sock"))
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "-socket=/custom/a.sock", "--socket=/custom/b.sock"]),
            Some(PathBuf::from("/custom/b.sock"))
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "-socket", "/custom/c.sock"]),
            Some(PathBuf::from("/custom/c.sock"))
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "--socket", "", "/custom/ignored.sock"]),
            None
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["grep", "tailscaled", "--socket", "/custom/ts.sock"]),
            None
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscale", "--socket", "/custom/ts.sock", "status"]),
            None
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "--socket", "relative/ts.sock"]),
            None
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "--socket", "/tmp/../etc/ts.sock"]),
            None
        );
        assert_eq!(
            parse_tailscaled_socket_from_argv(["tailscaled", "--", "--socket", "/custom/ts.sock"]),
            None
        );

        let spaced = parse_tailscaled_sockets_from_ps_line(
            "/opt/homebrew/bin/tailscaled --socket /tmp/Library/Application Support/ts/tailscaled.sock --state=/tmp/s",
        );
        assert!(spaced.contains(&PathBuf::from(
            "/tmp/Library/Application Support/ts/tailscaled.sock"
        )));
        assert!(parse_tailscaled_sockets_from_ps_line(
            "grep /usr/sbin/tailscaled --socket /tmp/evil.sock"
        )
        .is_empty());
        assert!(parse_tailscaled_sockets_from_ps_line(
            "/usr/bin/grep /usr/sbin/tailscaled --socket /tmp/evil.sock"
        )
        .is_empty());
        assert_eq!(
            parse_tailscaled_sockets_from_ps_line(
                "/Applications/My App/tailscaled -socket /tmp/app.sock"
            ),
            vec![PathBuf::from("/tmp/app.sock")]
        );
        let defaults = default_tailscale_socket_paths(Some(Path::new("/run/user/1000")));
        assert_eq!(
            defaults,
            vec![
                PathBuf::from("/var/run/tailscaled.socket"),
                PathBuf::from("/var/run/tailscale/tailscaled.sock"),
                PathBuf::from("/run/tailscale/tailscaled.sock"),
                PathBuf::from("/run/user/1000/tailscale/tailscaled.sock"),
            ]
        );
    }

    #[tokio::test]
    async fn store_http_probe_discovers_custom_sockets_and_reports_permission_denied() {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::net::UnixListener as StdUnixListener;

        let tmp = tempfile::tempdir().unwrap();
        let write_exe = |path: &Path, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };

        // Keep Unix socket paths short to stay under sun_path limits.
        let sock_dir = tmp.path().join("s d");
        std::fs::create_dir_all(&sock_dir).unwrap();
        let ps_sock = sock_dir.join("ps.sock");
        let _ps_listener = StdUnixListener::bind(&ps_sock).unwrap();
        let proc_sock = tmp.path().join("proc.sock");
        let _proc_listener = StdUnixListener::bind(&proc_sock).unwrap();
        let known_sock = tmp.path().join("known.sock");
        let _known_listener = StdUnixListener::bind(&known_sock).unwrap();
        let sym_sock = tmp.path().join("sym.sock");
        std::os::unix::fs::symlink(&ps_sock, &sym_sock).unwrap();
        let not_a_sock = tmp.path().join("regular.sock");
        std::fs::write(&not_a_sock, b"nope").unwrap();
        let real_uid = std::fs::metadata(&ps_sock).unwrap().uid();

        let bin_dir = tmp.path().join("bin");
        let ps_bin = bin_dir.join("ps");
        write_exe(
            &ps_bin,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' '/opt/homebrew/bin/tailscaled --tun=userspace-networking --socket {} --state=/tmp/st'\nprintf '%s\\n' 'tailscaled --socket {}'\n",
                ps_sock.display(),
                not_a_sock.display(),
            ),
        );

        let proc_dir = tmp.path().join("proc");
        let pid_dir = proc_dir.join("4242");
        std::fs::create_dir_all(&pid_dir).unwrap();
        let cmdline = format!("/usr/sbin/tailscaled\0-socket\0{}\0", proc_sock.display());
        std::fs::write(pid_dir.join("cmdline"), cmdline.as_bytes()).unwrap();

        let discovery = TailscaleSocketDiscovery {
            ps_bin: Some(ps_bin.clone()),
            path: Some(bin_dir.clone().into_os_string()),
            proc_dir: Some(proc_dir.clone()),
            known_sockets: vec![sym_sock, known_sock.clone()],
            euid: real_uid,
        };
        let found = discover_tailscale_sockets(&discovery, Duration::from_secs(1), None).await;
        assert_eq!(found.sockets, vec![ps_sock.clone(), proc_sock, known_sock]);

        if real_uid != 0 {
            let untrusted = TailscaleSocketDiscovery {
                euid: real_uid.saturating_add(1),
                ..discovery.clone()
            };
            let rejected =
                discover_tailscale_sockets(&untrusted, Duration::from_secs(1), None).await;
            assert!(rejected.sockets.is_empty(), "must reject sockets owned by another non-root UID");
        }

        let ts_log = tmp.path().join("ts.log");
        let ts_bin = bin_dir.join("tailscale");
        write_exe(
            &ts_bin,
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 if [ \"$1\" = \"--socket\" ] && [ \"$2\" = '{sock}' ]; then\n\
                   shift 2\n\
                   case \"$1\" in\n\
                     status) printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"node.tail9.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail9.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"node.tail9.ts.net\"]}}' ;;\n\
                     serve) printf '%s\\n' '{{\"TCP\":{{\"443\":{{\"HTTPS\":true}}}},\"Web\":{{\"node.tail9.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:7710\"}}}}}}}}}}' ;;\n\
                   esac\n\
                   exit 0\n\
                 fi\n\
                 echo 'failed to connect to local Tailscale service; is Tailscale running?' >&2\n\
                 exit 1\n",
                log = ts_log.display(),
                sock = ps_sock.display(),
            ),
        );

        let opts = RemoteAccessProbeOptions {
            tailscale_bin: None,
            listen_port: 7710,
            base_path: String::new(),
            public_url: Some("https://node.tail9.ts.net".into()),
            device_auth: true,
            auth_configured: true,
            trusted_proxies_configured: true,
            allow_funnel: false,
            funnel_allow_paths: Vec::new(),
            timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
        };
        let res =
            probe_remote_access_with_discovery(&opts, &[&ts_bin], &discovery, None).await;
        assert_eq!(res.state, RemoteAccessState::Active);
        assert_eq!(res.https_url.as_deref(), Some("https://node.tail9.ts.net"));
        assert_eq!(
            std::fs::read_to_string(&ts_log).unwrap(),
            format!(
                "status --json\n--socket {s} status --json\n--socket {s} serve status --json\n",
                s = ps_sock.display()
            )
        );

        let denied_bin = bin_dir.join("tailscale_denied");
        write_exe(
            &denied_bin,
            "#!/bin/sh\necho 'dial unix /var/run/tailscaled.socket: connect: permission denied' >&2\nexit 1\n",
        );
        let denied = probe_remote_access_with_candidates(&opts, &[&denied_bin], None).await;
        assert_eq!(denied.state, RemoteAccessState::DaemonStopped);
        assert!(
            denied.hints.iter().any(|h| h.contains("sudo tailscale set --operator=$USER")),
            "expected operator hint, got: {:?}",
            denied.hints
        );
    }

    fn make_mode_a_test_state(backend: std::sync::Arc<impromptu_store::MemoryBackend>) -> AppState {
        use crate::auth::DigestTokenAuthBackend;
        use crate::config::{ServerRole, StoreHttpConfig};
        use crate::invites::InviteStore;
        use crate::relay::RelayHub;
        use crate::scoped_tokens::{ScopedTokenConfig, ScopedTokenStore};
        use crate::sse::SseHub;
        use crate::traces::TraceHub;
        use impromptu_store::{Store, StoreServerAuth};
        use std::sync::atomic::AtomicU16;
        use std::sync::Arc;
        use zeroize::Zeroizing;

        let store = Store::from_backend_unhooked(backend);
        let uid = store.sync_meta().unwrap().store_uid;
        let config = StoreHttpConfig::default();
        AppState {
            store,
            server_auth: StoreServerAuth::with_secret([0x31; 32], None),
            auth_backend: Arc::new(DigestTokenAuthBackend::new("inst_ts_ut")),
            device_auth: None,
            scoped_tokens: ScopedTokenStore::in_memory(
                "inst_ts_ut",
                &uid,
                ScopedTokenConfig::default(),
            )
            .unwrap(),
            invites: InviteStore::in_memory(&uid).unwrap(),
            tailscale_bin: None,
            bound_port: Arc::new(AtomicU16::new(0)),
            op_renew_handler: None,
            exchange_secret: [0x11; 32],
            scope_token_secret: Arc::new(Zeroizing::new([0x22; 32])),
            role: ServerRole::store(),
            display_name: None,
            server_version: "test".into(),
            min_protocol_version: 1,
            extra_capabilities: Arc::new(Vec::new()),
            boot_id: "boot_test".into(),
            rev_epoch: "rev_test".into(),
            rev_state_dir: None,
            sse_hub: Arc::new(SseHub::new(16, 16)),
            trace_hub: Arc::new(TraceHub::new(&config.traces)),
            relay_hub: Arc::new(RelayHub::new()),
            push: None,
            oidc: None,
            loopback_auto_bearer: false,
            shutdown: CancellationToken::new(),
            config: Arc::new(config),
        }
    }

    fn seed_mode_a_member(
        backend: &impromptu_store::MemoryBackend,
        principal: &str,
        role: &str,
        status: &str,
        login: Option<&str>,
    ) {
        backend
            .ensure_table_spec(&full_store_members_table_spec())
            .unwrap();
        let (iss, sub) = match login {
            Some(l) => (SqlVal::Text("tailscale".into()), SqlVal::Text(l.into())),
            None => (SqlVal::Null, SqlVal::Null),
        };
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), iss),
            ("external_sub".into(), sub),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Text(principal.into())),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    #[test]
    fn mode_a_device_scope_mapping_and_pin_verification() {
        use crate::auth::{AuthTransport, AuthenticatedIdentity};
        use crate::config::TailscaleIdentityConfig;
        use std::sync::Arc;

        let backend = Arc::new(impromptu_store::MemoryBackend::new());
        let state = make_mode_a_test_state(Arc::clone(&backend));
        let alice = Principal::parse("human:alice").unwrap();
        let bob = Principal::parse("human:bob").unwrap();
        let cfg = TailscaleIdentityConfig::default();
        let pin = TailscaleOwnerPin {
            owner_login: "alice@example.com".into(),
            principal: "human:alice".into(),
            claimed_at_ms: 1,
        };
        let alice_whois = TailscaleWhoisIdentity {
            login_name: "alice@example.com".into(),
            display_name: None,
            user_id: None,
            node_id: None,
            node_stable_id: None,
            node_name: None,
            tags: Vec::new(),
        };

        // Missing pinned row fails closed with NOT_ACTIVE_MEMBER_REASON.
        let missing = match verify_against_pin(&state, &cfg, &alice_whois, &pin, false) {
            Err(e) => e,
            Ok(_) => panic!("expected missing pinned row to fail"),
        };
        assert_eq!(missing.status, StatusCode::FORBIDDEN);
        assert_eq!(missing.message, NOT_ACTIVE_MEMBER_REASON);

        // Valid roles map strictly for both invited members and pinned owners.
        for (raw_role, expected, expect_ceiling) in [
            ("owner", DeviceScope::Owner, false),
            (" OWNER ", DeviceScope::Owner, false),
            ("admin", DeviceScope::Full, false),
            ("member", DeviceScope::Peer, true),
            ("guest", DeviceScope::ReadOnly, true),
            (" GUEST ", DeviceScope::ReadOnly, true),
        ] {
            seed_mode_a_member(&backend, "human:bob", raw_role, "active", Some("bob@example.com"));
            for allow_unpinned in [false, true] {
                let got = try_admit_invited_tailscale_member(
                    &state,
                    &bob,
                    "bob@example.com",
                    false,
                    allow_unpinned,
                )
                .unwrap();
                assert_eq!(got, Some(expected), "invited {raw_role} allow={allow_unpinned}");
                let ro = try_admit_invited_tailscale_member(
                    &state,
                    &bob,
                    "bob@example.com",
                    true,
                    allow_unpinned,
                )
                .unwrap();
                assert_eq!(ro, Some(DeviceScope::ReadOnly), "invited ro {raw_role}");
            }

            let mut id =
                AuthenticatedIdentity::new(bob.clone(), expected.into_auth_scope(&bob), AuthTransport::Bearer);
            id.device_scope = Some(expected);
            assert_eq!(id.has_peer_or_ro_ceiling(), expect_ceiling, "ceiling {raw_role}");

            seed_mode_a_member(
                &backend,
                "human:alice",
                raw_role,
                " ACTIVE ",
                Some("alice@example.com"),
            );
            let pinned = verify_against_pin(&state, &cfg, &alice_whois, &pin, false).unwrap();
            assert_eq!(pinned.principal, alice);
            assert_eq!(pinned.device_scope, expected, "pinned {raw_role}");
            let pinned_ro = verify_against_pin(&state, &cfg, &alice_whois, &pin, true).unwrap();
            assert_eq!(pinned_ro.device_scope, DeviceScope::ReadOnly, "pinned ro {raw_role}");
        }

        // Invalid roles fail closed in both paths.
        for bad_role in ["viewer", "wizard", ""] {
            seed_mode_a_member(&backend, "human:bob", bad_role, "active", Some("bob@example.com"));
            assert_eq!(
                try_admit_invited_tailscale_member(&state, &bob, "bob@example.com", false, false)
                    .unwrap(),
                None,
                "invited bad role {bad_role}"
            );
            seed_mode_a_member(
                &backend,
                "human:alice",
                bad_role,
                "active",
                Some("alice@example.com"),
            );
            let err = match verify_against_pin(&state, &cfg, &alice_whois, &pin, false) {
                Err(e) => e,
                Ok(_) => panic!("expected invalid pinned role {bad_role} to fail"),
            };
            assert_eq!(err.status, StatusCode::FORBIDDEN);
            assert_eq!(err.message, "invalid store_members role");
        }

        // Non-active statuses fail closed in both paths.
        for bad_status in ["suspended", "revoked", "pending", ""] {
            seed_mode_a_member(&backend, "human:bob", "member", bad_status, Some("bob@example.com"));
            assert_eq!(
                try_admit_invited_tailscale_member(&state, &bob, "bob@example.com", false, false)
                    .unwrap(),
                None,
                "invited bad status {bad_status}"
            );
            seed_mode_a_member(
                &backend,
                "human:alice",
                "owner",
                bad_status,
                Some("alice@example.com"),
            );
            let err = match verify_against_pin(&state, &cfg, &alice_whois, &pin, false) {
                Err(e) => e,
                Ok(_) => panic!("expected inactive pinned status {bad_status} to fail"),
            };
            assert_eq!(err.status, StatusCode::FORBIDDEN);
            assert_eq!(err.message, "member_revoked");
        }
    }
}
