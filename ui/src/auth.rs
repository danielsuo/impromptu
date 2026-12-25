//! Loopback/remote authentication middleware, trusted-proxy header boundary, CSRF origin guard,
//! strict Bearer-only CORS, `auth_dir` containment + `instance_id` persistence, and `/api/auth/*`
//! handlers.

use crate::device_auth::{DeviceAuthContext, DeviceAuthStore, DeviceScope};
use crate::server::{blocking, hdr, json_ok, ApiErr, AppState};
use crate::settings::{
    normalize_base_path, validate_cors_origin, IpCidr, BUILTIN_MOBILE_CORS_ORIGINS,
};
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Extension, Request, State};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{uri::Authority, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use impromptu_core::config::{is_loopback_host, strip_brackets};
use impromptu_store::{epoch_now_ms, is_memory_target, is_remote_store_target};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

const AUTH_COOKIE_NAME: &str = "imp_ui_auth";
pub(crate) const SESSION_COOKIE_NAME: &str = "imp_ui_session";
pub(crate) const DEVICE_COOKIE_NAME: &str = "imp_ui_device";
const INSTANCE_ID_PREFIX: &str = "inst_";
const INSTANCE_ID_FILENAME: &str = "instance_id";
const MAX_SYMLINK_HOPS: usize = 40;
const SSE_REVOCATION_POLL_INTERVAL: Duration = Duration::from_secs(2);
const CORS_ALLOW_METHODS: &str = "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS";
const CORS_ALLOW_HEADERS: &str =
    "authorization, content-type, accept, cache-control, last-event-id, idempotency-key, x-impromptu-principal";
const CORS_EXPOSE_HEADERS: &str =
    "x-imp-store-uid, x-imp-store-schema-version, x-imp-store-floor-seq, x-imp-store-seq, retry-after";
const CORS_MAX_AGE: &str = "600";

/// Request extension recording whether the immediate TCP peer matched `[ui].trusted_proxies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrustedProxy(pub(crate) bool);

/// Credential transport used to authenticate an HTTP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthTransport {
    Bearer,
    Cookie,
}

/// Verified authentication identity attached to authenticated requests by [`auth_middleware`].
#[derive(Debug, Clone)]
pub(crate) enum AuthContext {
    Static { via: AuthTransport },
    Device(DeviceAuthContext),
}

impl AuthContext {
    pub(crate) fn via(&self) -> AuthTransport {
        match self {
            Self::Static { via } => *via,
            Self::Device(d) => d.via,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedAuthHeader<'a> {
    Absent,
    Bearer(&'a str),
    Malformed,
}

const LOGIN_HTML: &str = r##"<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="dark"><meta name="theme-color" content="#282c34">
<title>Impromptu Sign In</title>
<link rel="icon" href="__IMP_BASE_PATH__/favicon.svg?v=__IMP_LOGO_V__" type="image/svg+xml" sizes="any">
<link rel="apple-touch-icon" href="__IMP_BASE_PATH__/apple-touch-icon.png?v=__IMP_LOGO_V__" sizes="180x180">
<script>(function(){try{var r=document.documentElement,s='';try{s=localStorage.getItem('imp:theme')||'';}catch(e){}var t=s.trim(),d=t==='light'||t==='dark'?{theme:'default',scheme:t}:(t?JSON.parse(t):{});if(d&&typeof d==='object'){var id=typeof d.theme==='string'?d.theme:d.id;if(typeof id==='string'&&/^[a-z][a-z0-9-]{1,31}$/.test(id))r.setAttribute('data-theme',id);var sc=d.scheme||d.colorScheme;if(sc==='light'||sc==='dark'){r.setAttribute('data-scheme',sc);r.style.colorScheme=sc;}else if(t){r.removeAttribute('data-scheme');r.style.colorScheme='light dark';}else{r.style.colorScheme='dark';}}}catch(e){}})();</script>
<style id="imp-tokens-css">/*__IMP_THEME_CSS__*/</style>
<style>
  :root { color-scheme: light dark; }
  html[data-scheme="dark"] { color-scheme: dark; }
  html[data-scheme="light"] { color-scheme: light; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; font: 14px/1.45 var(--imp-font-sans, ui-monospace, monospace); background: var(--imp-bg, #21252b); color: var(--imp-fg, #f1f3f8); padding: 16px; box-sizing: border-box; }
  .card { width: min(380px, 100%); padding: 20px; border-radius: var(--imp-radius-lg, 4px); background: var(--imp-surface-1, #282c34); border: 1px solid var(--imp-border, #424854); box-sizing: border-box; }
  h1 { margin: 0 0 8px; font-size: 16px; }
  p { margin: 0 0 12px; font-size: 13px; color: var(--imp-fg-muted, #5c5c66); line-height: 1.45; }
  .hint { margin: 0 0 14px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); background: var(--imp-surface-2, rgba(0,0,0,0.04)); font-size: 12px; color: var(--imp-fg-muted, #5c5c66); line-height: 1.45; }
  code { font-family: var(--imp-font-mono, ui-monospace, monospace); font-size: 11.5px; color: var(--imp-fg, #141416); }
  input { width: 100%; box-sizing: border-box; min-height: 44px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); border: 1px solid var(--imp-border, rgba(0,0,0,0.12)); background: var(--imp-bg, #fbfbfa); color: var(--imp-fg, #141416); margin-bottom: 10px; font: inherit; }
  #pair-code { font-family: var(--imp-font-mono, ui-monospace, monospace); letter-spacing: 0.08em; }
  button { width: 100%; min-height: 44px; padding: 8px 12px; border: 0; border-radius: var(--imp-radius-sm, 6px); background: var(--imp-accent, #1e62d0); color: var(--imp-accent-fg, #ffffff); font: inherit; font-weight: 600; cursor: pointer; }
  button:disabled { opacity: 0.6; cursor: wait; }
  .tabs { display: grid; grid-template-columns: 1fr 1fr; gap: 6px; margin-block-end: 12px; }
  .tab { background: var(--imp-surface-2, rgba(0,0,0,0.04)); color: var(--imp-fg-muted, #5c5c66); border: 1px solid var(--imp-border, #424854); font-size: 13px; }
  .tab[aria-selected="true"] { background: var(--imp-accent, #1e62d0); color: var(--imp-accent-fg, #ffffff); border-color: var(--imp-accent, #1e62d0); }
  input:focus-visible, button:focus-visible { outline: 2px solid var(--imp-focus-ring, var(--imp-accent, #1e62d0)); outline-offset: 2px; }
  [hidden] { display: none; }
  #err { color: var(--imp-danger, #c62828); font-size: 12px; min-height: 16px; margin-top: 8px; }
</style></head>
<body><main class="card"><h1>Impromptu UI Sign In</h1>
__IMP_LOGIN_BODY__
<div id="err" role="alert" aria-live="polite"></div></main>
<script>
(function(){
  const err = document.getElementById('err');
  const f = document.getElementById('f');
  const pf = document.getElementById('pair-f');
  const tabs = Array.from(document.querySelectorAll('[role="tab"]'));
  function selectTab(mode, focusInput) {
    err.textContent = '';
    tabs.forEach((t) => {
      const on = t.getAttribute('data-mode') === mode;
      t.setAttribute('aria-selected', on ? 'true' : 'false');
      t.tabIndex = on ? 0 : -1;
    });
    if (pf) pf.hidden = mode !== 'pair';
    if (f) f.hidden = mode !== 'token';
    if (focusInput) {
      const el = document.getElementById(mode === 'pair' ? 'pair-code' : 'tok');
      if (el) el.focus();
    }
  }
  tabs.forEach((t, idx) => {
    t.addEventListener('click', () => selectTab(t.getAttribute('data-mode'), true));
    t.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        e.preventDefault();
        const next = tabs[(idx + 1) % tabs.length];
        selectTab(next.getAttribute('data-mode'), false);
        next.focus();
      }
    });
  });
  if (pf) {
    const ua = navigator.userAgent || '';
    const sa = !!(navigator.standalone || (window.matchMedia && window.matchMedia('(display-mode: standalone)').matches));
    const det = /iPhone/i.test(ua) ? (sa ? ['iPhone Home Screen', 'ios_pwa'] : ['iPhone Safari', 'ios_web'])
      : /iPad/i.test(ua) ? (sa ? ['iPad Home Screen', 'ios_pwa'] : ['iPad Safari', 'ios_web'])
      : /Android/i.test(ua) ? (sa ? ['Android PWA', 'android_pwa'] : ['Android Browser', 'android_web'])
      : /Macintosh|Mac OS X/i.test(ua) ? ['Mac Browser', 'macos_web']
      : /Windows/i.test(ua) ? ['Windows Browser', 'windows_web']
      : /Linux/i.test(ua) ? ['Linux Browser', 'linux_web']
      : ['Web Browser', 'web'];
    const codeEl = document.getElementById('pair-code');
    const labelEl = document.getElementById('pair-label');
    if (labelEl) labelEl.value = det[0];
    codeEl.addEventListener('input', (e) => {
      if (e && e.isComposing) return;
      const v = codeEl.value;
      if (/^[0-9A-Za-z -]*$/.test(v) && v.replace(/[-\s]/g, '').length <= 8 && v.length <= 10) {
        const c = v.replace(/[-\s]/g, '').toUpperCase();
        codeEl.value = c.length > 4 ? c.slice(0, 4) + '-' + c.slice(4) : c;
      }
    });
    pf.onsubmit = async (e) => {
      e.preventDefault();
      err.textContent = '';
      const btn = pf.querySelector('button[type="submit"]');
      if (btn) btn.disabled = true;
      try {
        const r = await fetch('__IMP_BASE_PATH__/api/auth/pair/web', {
          method: 'POST',
          credentials: 'same-origin',
          cache: 'no-store',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            code: codeEl.value.trim(),
            device_label: (labelEl && labelEl.value.trim()) || det[0],
            platform: det[1]
          })
        });
        if (r.ok) { codeEl.value = ''; location.replace('__IMP_BASE_PATH__/'); return; }
        let msg = 'Invalid or expired pairing code. Run imp pair for a fresh code.';
        try { const d = await r.json(); if (d && typeof d.error === 'string' && d.error) msg = d.error; } catch (_) {}
        err.textContent = msg;
      } catch (_) {
        err.textContent = 'Could not reach server. Check your connection and try again.';
      } finally {
        if (btn) btn.disabled = false;
      }
    };
  }
  if (f) {
    f.onsubmit = async (e) => {
      e.preventDefault();
      err.textContent = '';
      const r = await fetch('__IMP_BASE_PATH__/api/auth/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token: document.getElementById('tok').value })
      });
      if (r.ok) { location.replace('__IMP_BASE_PATH__/'); return; }
      err.textContent = 'Invalid access token. Verify [ui].auth_token in config.toml or IMP_UI_TOKEN.';
    };
  }
})();
</script></body></html>"##;

pub(crate) fn authority_host(s: &str) -> Option<String> {
    let auth = s.trim().parse::<Authority>().ok()?;
    let raw = auth.host();
    if raw.starts_with('[') || raw.ends_with(']') {
        let inner = raw.strip_prefix('[')?.strip_suffix(']')?;
        inner.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(inner.to_string());
    }
    (!raw.is_empty()).then(|| raw.to_string())
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn parse_authorization_header(headers: &HeaderMap) -> ParsedAuthHeader<'_> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = values.next() else {
        return ParsedAuthHeader::Absent;
    };
    if values.next().is_some() {
        return ParsedAuthHeader::Malformed;
    }
    let Ok(raw) = first.to_str() else {
        return ParsedAuthHeader::Malformed;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return ParsedAuthHeader::Malformed;
    }
    let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace) else {
        return ParsedAuthHeader::Malformed;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return ParsedAuthHeader::Malformed;
    }
    let token = rest.trim();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return ParsedAuthHeader::Malformed;
    }
    ParsedAuthHeader::Bearer(token)
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    match parse_authorization_header(headers) {
        ParsedAuthHeader::Bearer(tok) => Some(tok),
        ParsedAuthHeader::Absent | ParsedAuthHeader::Malformed => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedCookie<'a> {
    Absent,
    Value(&'a str),
    Malformed,
}

fn extract_named_cookie<'a>(headers: &'a HeaderMap, name: &str) -> ParsedCookie<'a> {
    let mut found: Option<&'a str> = None;
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            return ParsedCookie::Malformed;
        };
        for part in raw.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else {
                continue;
            };
            if k.trim() != name {
                continue;
            }
            let tok = v.trim();
            if tok.is_empty() {
                continue;
            }
            if let Some(prev) = found {
                if !ct_eq(prev.as_bytes(), tok.as_bytes()) {
                    return ParsedCookie::Malformed;
                }
            } else {
                found = Some(tok);
            }
        }
    }
    found.map_or(ParsedCookie::Absent, ParsedCookie::Value)
}

pub(crate) fn has_named_cookie(headers: &HeaderMap, name: &str) -> bool {
    !matches!(extract_named_cookie(headers, name), ParsedCookie::Absent)
}

pub(crate) fn has_any_cookie(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .any(|v| v.to_str().map_or(true, |s| !s.trim().is_empty()))
}

pub(crate) fn is_bearer_only_csrf_exempt(
    auth_ctx: Option<&AuthContext>,
    headers: &HeaderMap,
) -> bool {
    auth_ctx.is_some_and(|ctx| ctx.via() == AuthTransport::Bearer) && !has_any_cookie(headers)
}

fn extract_query_token(query: Option<&str>) -> Option<&str> {
    for pair in query?.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    hdr(headers, "x-forwarded-proto")
        .is_some_and(|v| v.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https")))
}

fn is_local_cleartext_host(host: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    let bare = strip_brackets(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    v4.is_loopback() || v4.is_private() || v4.is_link_local()
                } else {
                    v6.is_loopback()
                        || ((v6.segments()[0] & 0xfe00) == 0xfc00
                            && !crate::tailscale::is_tailscale_ipv6_ula(v6))
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            }
        };
    }
    if host.contains('[') || host.contains(']') {
        return false;
    }
    let lc = bare.to_ascii_lowercase();
    if lc.is_empty() || lc.contains(':') || lc.starts_with('.') {
        return false;
    }
    // Match iOS ATS NSAllowsLocalNetworking (ServerURL.swift) and mobile/src/discovery.ts:
    // .local, .localhost, and unqualified single-label LAN hostnames (e.g. http://macbook:7700).
    lc.ends_with(".local") || lc.ends_with(".localhost") || !lc.contains('.')
}

/// Returns `true` when `imp_ui_session` must carry `; Secure` — always over HTTPS (via a trusted
/// proxy's `X-Forwarded-Proto: https`) and for every non-loopback / non-local host, omitting
/// `Secure` solely on loopback or local cleartext HTTP (`specs/mobile-native.md` §4.2).
pub(crate) fn should_set_session_cookie_secure(headers: &HeaderMap, trusted_proxy: bool) -> bool {
    if trusted_proxy && is_https_request(headers) {
        return true;
    }
    let Some(host) = effective_request_host(headers, trusted_proxy) else {
        return true;
    };
    !is_local_cleartext_host(&host)
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.is_loopback(), |v4| v4.is_loopback()),
    }
}

/// Returns `true` when `imp_ui_device` must carry `; Secure` — omitted strictly on direct,
/// unproxied loopback HTTP for `imp pair --open` (`specs/tailscale.md` sec. 3.2).
pub(crate) fn should_set_device_cookie_secure(
    headers: &HeaderMap,
    trusted_proxy: bool,
    peer_ip: Option<IpAddr>,
) -> bool {
    if is_https_request(headers) {
        return true;
    }
    if trusted_proxy
        && ["x-forwarded-proto", "x-forwarded-host", "x-forwarded-for", "forwarded", "x-real-ip"]
            .iter()
            .any(|name| headers.contains_key(*name))
    {
        return true;
    }
    if !peer_ip.is_some_and(is_loopback_ip) {
        return true;
    }
    let Some(host) = effective_request_host(headers, trusted_proxy) else {
        return true;
    };
    !is_loopback_host(&host)
}

pub(crate) fn auth_cookie_header(token: &str, secure: bool, clear: bool, base_path: &str) -> String {
    let sec = if secure { "; Secure" } else { "" };
    let path = if base_path.is_empty() { "/" } else { base_path };
    if clear {
        format!("{AUTH_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path={path}; Max-Age=0{sec}")
    } else {
        format!("{AUTH_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path={path}{sec}")
    }
}

fn scoped_cookie_header(
    name: &str,
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    let sec = if secure { "; Secure" } else { "" };
    let path = if base_path.is_empty() { "/" } else { base_path };
    if clear {
        format!("{name}=; HttpOnly; SameSite=Lax; Path={path}; Max-Age=0{sec}")
    } else {
        format!("{name}={token}; HttpOnly; SameSite=Lax; Path={path}; Max-Age={max_age_secs}{sec}")
    }
}

pub(crate) fn session_cookie_header(
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    scoped_cookie_header(SESSION_COOKIE_NAME, token, max_age_secs, secure, clear, base_path)
}

pub(crate) fn device_cookie_header(
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    scoped_cookie_header(DEVICE_COOKIE_NAME, token, max_age_secs, secure, clear, base_path)
}

/// Resolves the client IP for rate limiting. When the immediate peer is in `[ui].trusted_proxies`,
/// walks the sanitized `X-Forwarded-For` chain right-to-left and returns the first untrusted hop
/// so spoofed leftmost entries cannot evade per-IP backoff.
pub(crate) fn client_ip_from_request(
    peer_ip: Option<IpAddr>,
    headers: &HeaderMap,
    trusted_proxy: bool,
    trusted_proxies: &[IpCidr],
) -> Option<IpAddr> {
    if trusted_proxy {
        if let Some(xff) = hdr(headers, "x-forwarded-for") {
            let mut leftmost = None;
            for part in xff.split(',').rev() {
                if let Ok(ip) = part.trim().parse::<IpAddr>() {
                    leftmost = Some(ip);
                    if !is_trusted_proxy_peer(Some(ip), trusted_proxies) {
                        return Some(ip);
                    }
                }
            }
            if let Some(ip) = leftmost {
                return Some(ip);
            }
        }
    }
    peer_ip
}

/// Returns `true` when `peer` matches at least one CIDR in `[ui].trusted_proxies`.
pub(crate) fn is_trusted_proxy_peer(peer: Option<IpAddr>, trusted: &[IpCidr]) -> bool {
    peer.is_some_and(|ip| trusted.iter().any(|cidr| cidr.contains(ip)))
}

/// Reverse-proxy-supplied human identity headers stripped from untrusted peers.
/// (`x-impromptu-principal` is intentionally excluded here because authenticated callers use it
/// to narrow identity in [`resolve_http_caller`], which blocks the reserved `"store"` principal.)
const PROXY_USER_HEADERS: &[&str] = &[
    "x-forwarded-user",
    "x-remote-user",
    "remote-user",
    "x-auth-request-user",
    "x-auth-request-email",
    "x-forwarded-email",
    crate::tailscale::TAILSCALE_USER_LOGIN_HEADER,
    crate::tailscale::TAILSCALE_USER_NAME_HEADER,
    crate::tailscale::TAILSCALE_USER_PIC_HEADER,
    crate::tailscale::TAILSCALE_HEADERS_INFO_HEADER,
];

fn normalize_forwarded_proto(headers: &HeaderMap) -> Option<&'static str> {
    let raw = headers.get("x-forwarded-proto")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    if first.eq_ignore_ascii_case("https") {
        Some("https")
    } else if first.eq_ignore_ascii_case("http") {
        Some("http")
    } else {
        None
    }
}

fn normalize_forwarded_host(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-forwarded-host")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    let auth: Authority = first.parse().ok()?;
    if auth.as_str() != first {
        return None;
    }
    let (host, port) = crate::settings::parse_strict_host_port(&auth)?;
    Some(match port {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

fn normalize_forwarded_for(headers: &HeaderMap) -> Option<String> {
    let mut ips = Vec::new();
    for val in headers.get_all("x-forwarded-for") {
        let raw = val.to_str().ok()?;
        for part in raw.split(',') {
            let entry = part.trim();
            if entry.is_empty() {
                return None;
            }
            let ip: IpAddr = entry.parse().ok()?;
            ips.push(ip.to_string());
        }
    }
    (!ips.is_empty()).then(|| ips.join(", "))
}

fn normalize_forwarded_prefix(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-forwarded-prefix")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    let norm = normalize_base_path(first).ok()?;
    (!norm.is_empty()).then_some(norm)
}

fn replace_or_remove_header(headers: &mut HeaderMap, name: &'static str, val: Option<String>) {
    match val.and_then(|s| HeaderValue::from_str(&s).ok()) {
        Some(hv) => {
            headers.insert(HeaderName::from_static(name), hv);
        }
        None => {
            headers.remove(name);
        }
    }
}

/// Strips all `X-Forwarded-*`, `Forwarded`, `X-Real-IP`, and proxy user headers when `!trusted`.
/// When `trusted`, validates and normalizes `X-Forwarded-{Proto,Host,For,Prefix}` and drops any
/// malformed or non-UTF-8 forwarded/proxy-user header without panicking.
pub(crate) fn sanitize_forwarded_headers(headers: &mut HeaderMap, trusted: bool) {
    if !trusted {
        let to_remove: Vec<HeaderName> = headers
            .keys()
            .filter(|k| {
                let s = k.as_str();
                s.starts_with("x-forwarded-")
                    || s == "forwarded"
                    || s == "x-real-ip"
                    || PROXY_USER_HEADERS.contains(&s)
            })
            .cloned()
            .collect();
        for name in to_remove {
            headers.remove(&name);
        }
        crate::tailscale::strip_tailscale_identity_headers(headers);
        return;
    }

    if headers.contains_key("x-forwarded-proto") {
        let proto = normalize_forwarded_proto(headers).map(str::to_string);
        replace_or_remove_header(headers, "x-forwarded-proto", proto);
    }
    if headers.contains_key("x-forwarded-host") {
        let host = normalize_forwarded_host(headers);
        replace_or_remove_header(headers, "x-forwarded-host", host);
    }
    if headers.contains_key("x-forwarded-for") {
        let xff = normalize_forwarded_for(headers);
        replace_or_remove_header(headers, "x-forwarded-for", xff);
    }
    if headers.contains_key("x-forwarded-prefix") {
        let pfx = normalize_forwarded_prefix(headers);
        replace_or_remove_header(headers, "x-forwarded-prefix", pfx);
    }
    for &name in PROXY_USER_HEADERS {
        if headers.contains_key(name) {
            let valid = headers
                .get_all(name)
                .iter()
                .all(|v| v.to_str().is_ok_and(|s| !s.chars().any(char::is_control)));
            if !valid {
                headers.remove(name);
            }
        }
    }
    crate::tailscale::sanitize_trusted_tailscale_headers(headers);
}

/// Outermost middleware enforcing the fail-closed `Tailscale-Funnel-Request` guard and
/// `[ui].trusted_proxies` against the immediate TCP peer IP.
pub(crate) async fn trusted_proxy_middleware(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let is_funnel = req
        .headers()
        .contains_key(crate::tailscale::TAILSCALE_FUNNEL_HEADER);
    if is_funnel
        && !crate::tailscale::is_funnel_path_allowed(
            req.uri().path(),
            &s.cfg.base_path,
            s.cfg.allow_funnel,
            &s.cfg.funnel_allow_paths,
        )
    {
        let mut resp = ApiErr(
            StatusCode::FORBIDDEN,
            "Tailscale Funnel requests are not accepted".into(),
        )
        .into_response();
        crate::asset_pack::stamp_hardening_headers(resp.headers_mut());
        return resp;
    }
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let trusted = is_trusted_proxy_peer(peer_ip, &s.cfg.trusted_proxies);
    sanitize_forwarded_headers(req.headers_mut(), trusted);
    if is_funnel {
        crate::tailscale::strip_tailscale_identity_headers(req.headers_mut());
    }
    req.extensions_mut().insert(TrustedProxy(trusted));
    next.run(req).await
}

/// Resolves the effective request host (without port), preferring the sanitized `X-Forwarded-Host`
/// over the backend `Host` header when the immediate peer matched `[ui].trusted_proxies`.
pub(crate) fn effective_request_host(headers: &HeaderMap, trusted_proxy: bool) -> Option<String> {
    if trusted_proxy {
        if let Some(fwd) = hdr(headers, "x-forwarded-host")
            .and_then(|h| h.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(authority_host)
        {
            return Some(fwd);
        }
    }
    hdr(headers, header::HOST.as_str()).and_then(authority_host)
}

/// Shared host check for CSRF `Origin` / `Referer` verification.
///
/// Loopback origins are permitted strictly when the effective request `Host` is also loopback
/// (closing the remote `Origin: https://localhost` gap), and trusted `X-Forwarded-Host` takes
/// precedence over the internal upstream `Host` header.
pub(crate) fn is_allowed_origin_host(
    origin_host: &str,
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
) -> bool {
    let Some(req_host) = effective_request_host(headers, trusted_proxy) else {
        return false;
    };
    if is_loopback_host(origin_host) {
        return is_loopback_host(&req_host);
    }
    (allow_remote || trusted_proxy) && origin_host.eq_ignore_ascii_case(&req_host)
}

/// Matches an incoming `Origin` header against [`BUILTIN_MOBILE_CORS_ORIGINS`] and normalized
/// `[ui].cors_origins`, returning the canonical origin string when allowed.
pub(crate) fn match_allowed_cors_origin(raw: &str, extra_origins: &[String]) -> Option<String> {
    let norm = validate_cors_origin(raw).ok()?;
    if BUILTIN_MOBILE_CORS_ORIGINS.contains(&norm.as_str())
        || extra_origins.iter().any(|o| o == &norm)
    {
        Some(norm)
    } else {
        None
    }
}

pub(crate) fn parse_single_origin_header(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut vals = headers.get_all(header::ORIGIN).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

fn append_vary_token(headers: &mut HeaderMap, token: &'static str) {
    let already = headers.get_all(header::VARY).iter().any(|v| {
        v.to_str().ok().is_some_and(|s| {
            s.split(',')
                .any(|t| t.trim() == "*" || t.trim().eq_ignore_ascii_case(token))
        })
    });
    if !already {
        headers.append(header::VARY, HeaderValue::from_static(token));
    }
}

fn is_cors_eligible_path(path: &str, base_path: &str) -> bool {
    if path == "/.well-known/impromptu" {
        return true;
    }
    let rel = if base_path.is_empty() {
        path
    } else if path == base_path {
        "/"
    } else {
        let Some(rest) = path.strip_prefix(base_path) else {
            return false;
        };
        if !rest.starts_with('/') {
            return false;
        }
        rest
    };
    rel == "/.well-known/impromptu"
        || rel == "/readyz"
        || (rel.starts_with("/api/") && rel != "/api/frame" && !rel.starts_with("/api/frame/"))
}

fn is_allowed_preflight_method(raw: &str) -> bool {
    matches!(
        raw.trim(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
    )
}

fn are_allowed_preflight_headers(headers: &HeaderMap) -> bool {
    for val in headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        for part in raw.split(',') {
            let name = part.trim();
            if name.is_empty() {
                continue;
            }
            let ok = [
                "authorization",
                "content-type",
                "accept",
                "accept-language",
                "content-language",
                "cache-control",
                "last-event-id",
                "idempotency-key",
                "x-impromptu-principal",
            ]
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed));
            if !ok {
                return false;
            }
        }
    }
    true
}

/// Strict Bearer-only CORS + `OPTIONS` preflight middleware for `/.well-known/impromptu`,
/// `/readyz`, and `/api/*` (excluding `/api/frame/*`). Never emits
/// `Access-Control-Allow-Credentials: true` and withholds `Access-Control-Allow-Origin` on
/// cookie-bearing requests.
pub(crate) async fn cors_middleware(
    State(s): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !is_cors_eligible_path(req.uri().path(), &s.cfg.base_path) {
        return next.run(req).await;
    }
    let origin_res = parse_single_origin_header(req.headers());
    let allowed_origin = origin_res
        .ok()
        .flatten()
        .and_then(|raw| match_allowed_cors_origin(raw, &s.cfg.cors_origins));
    let is_preflight = req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    if is_preflight {
        let req_method_ok = req
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_allowed_preflight_method);
        let req_headers_ok = are_allowed_preflight_headers(req.headers());
        let Some(origin) = allowed_origin.filter(|_| req_method_ok && req_headers_ok) else {
            let mut resp =
                ApiErr(StatusCode::FORBIDDEN, "forbidden CORS preflight".into()).into_response();
            append_vary_token(resp.headers_mut(), "Origin");
            return resp;
        };
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let h = resp.headers_mut();
        if let Ok(hv) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
        }
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(CORS_ALLOW_METHODS),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(CORS_ALLOW_HEADERS),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static(CORS_MAX_AGE),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        append_vary_token(h, "Origin");
        append_vary_token(h, "Access-Control-Request-Method");
        append_vary_token(h, "Access-Control-Request-Headers");
        return resp;
    }

    let had_cookie = has_any_cookie(req.headers());
    let mut resp = next.run(req).await;
    append_vary_token(resp.headers_mut(), "Origin");
    if !had_cookie {
        if let Some(origin) = allowed_origin {
            if let Ok(hv) = HeaderValue::from_str(&origin) {
                resp.headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            }
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static(CORS_EXPOSE_HEADERS),
            );
            resp.headers_mut()
                .remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
        }
    }
    resp
}

enum PathSeg {
    Parent,
    Normal(OsString),
}

fn push_path_segments(path: &Path, out: &mut Vec<PathSeg>) -> PathBuf {
    let mut root = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => root.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(PathSeg::Parent),
            Component::Normal(s) => out.push(PathSeg::Normal(s.to_os_string())),
        }
    }
    root
}

/// Resolves `path` to an absolute physical path component-by-component, following symlinks
/// (including dangling symlinks and symlinks preceding `..`) even when trailing components do not
/// yet exist. Fails closed on symlink loops or unexpected filesystem errors.
fn canonicalize_with_missing(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("path must not be empty".into());
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(path)
    };
    let mut initial = Vec::new();
    let mut cur = push_path_segments(&abs, &mut initial);
    let mut queue: VecDeque<PathSeg> = initial.into();
    let mut hops = 0usize;
    while let Some(seg) = queue.pop_front() {
        match seg {
            PathSeg::Parent => {
                cur.pop();
            }
            PathSeg::Normal(name) => {
                let candidate = cur.join(&name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(format!(
                                "too many symlink levels resolving '{}'",
                                path.display()
                            ));
                        }
                        let target = std::fs::read_link(&candidate).map_err(|e| {
                            format!("failed to read symlink '{}': {e}", candidate.display())
                        })?;
                        let mut target_segs = Vec::new();
                        let target_root = push_path_segments(&target, &mut target_segs);
                        if target.is_absolute() {
                            cur = target_root;
                        }
                        for ts in target_segs.into_iter().rev() {
                            queue.push_front(ts);
                        }
                    }
                    Ok(_) => cur = candidate,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => cur = candidate,
                    Err(e) => {
                        return Err(format!(
                            "failed to inspect path '{}': {e}",
                            candidate.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(cur)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthDirError {
    InsideStore(String),
    Invalid(String),
}

impl AuthDirError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::InsideStore(m) | Self::Invalid(m) => m,
        }
    }
}

pub(crate) fn check_auth_dir_outside_stores<'a>(
    auth_dir: &Path,
    store_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, AuthDirError> {
    let clean_auth =
        crate::settings::validate_auth_dir_path(auth_dir).map_err(AuthDirError::Invalid)?;
    let canon_auth = canonicalize_with_missing(&clean_auth)
        .map_err(|e| AuthDirError::Invalid(format!("invalid ui.auth_dir: {e}")))?;
    // Also check the final entry's physical location before following a trailing symlink so a
    // symlink placed inside a store directory pointing outside is still rejected.
    let link_entry_auth = match std::fs::symlink_metadata(&clean_auth) {
        Ok(meta) if meta.file_type().is_symlink() => clean_auth
            .file_name()
            .map(|name| {
                let parent = clean_auth
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                canonicalize_with_missing(parent).map(|cp| cp.join(name))
            })
            .transpose()
            .map_err(|e| AuthDirError::Invalid(format!("invalid ui.auth_dir: {e}")))?,
        _ => None,
    };
    for store_path in store_paths {
        let raw = store_path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_memory_target(trimmed) || is_remote_store_target(trimmed) {
            continue;
        }
        let parent = store_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = canonicalize_with_missing(parent).map_err(|e| {
            AuthDirError::Invalid(format!(
                "failed to resolve store parent directory for '{}': {e}",
                store_path.display()
            ))
        })?;
        let mut parents = vec![canon_parent];
        // Also guard the resolved target's parent if `store.db` itself is a symlink.
        if let Ok(canon_store) = canonicalize_with_missing(store_path) {
            if let Some(target_parent) = canon_store.parent() {
                if !parents.iter().any(|p| p == target_parent) {
                    parents.push(target_parent.to_path_buf());
                }
            }
        }
        for sp in parents {
            let entry_inside = link_entry_auth
                .as_ref()
                .is_some_and(|le| le == &sp || le.starts_with(&sp));
            if canon_auth == sp || canon_auth.starts_with(&sp) || entry_inside {
                return Err(AuthDirError::InsideStore(format!(
                    "ui.auth_dir ('{}') must be outside mounted store parent directory ('{}') so store/open_sibling and store/file_action cannot access auth state",
                    canon_auth.display(),
                    sp.display()
                )));
            }
        }
    }
    Ok(canon_auth)
}

/// Validates that `auth_dir` does not equal and is not nested inside the parent directory tree of
/// any mounted on-disk SQLite store (resolving relative paths, `..`, and symlinks including
/// dangling symlinks). Returns the canonicalized `auth_dir` path.
pub fn validate_auth_dir_outside_stores<'a>(
    auth_dir: &Path,
    store_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, String> {
    check_auth_dir_outside_stores(auth_dir, store_paths).map_err(AuthDirError::into_message)
}

pub(crate) fn is_valid_instance_id(s: &str) -> bool {
    s.strip_prefix(INSTANCE_ID_PREFIX)
        .is_some_and(crate::frame::is_hex128)
}

pub(crate) fn mint_instance_id() -> Result<String, String> {
    let mut buf = [0u8; 16];
    crate::asset_pack::fill_os_csprng(&mut buf)?;
    Ok(format!("{INSTANCE_ID_PREFIX}{}", hex::encode(buf)))
}

fn read_existing_instance_id(id_path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(id_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to inspect instance_id '{}': {e}",
                id_path.display()
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing non-regular or symlinked instance_id file '{}'",
            id_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            std::fs::set_permissions(id_path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| {
                    format!(
                        "failed to enforce 0600 mode on '{}': {e}",
                        id_path.display()
                    )
                },
            )?;
        }
    }
    let raw = std::fs::read_to_string(id_path)
        .map_err(|e| format!("failed to read instance_id '{}': {e}", id_path.display()))?;
    let trimmed = raw.trim();
    if !is_valid_instance_id(trimmed) {
        return Err(format!(
            "corrupt instance_id in '{}' (expected inst_<32 lowercase hex>)",
            id_path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Ensures `auth_dir` exists outside every mounted store parent tree with mode `0700` and loads or
/// atomically persists a stable `0600` `<auth_dir>/instance_id` (`inst_<32 lowercase hex>`).
pub(crate) fn ensure_auth_dir_and_instance_id(
    auth_dir: &Path,
    store_paths: &[&Path],
) -> Result<(PathBuf, String), String> {
    let canon_dir = validate_auth_dir_outside_stores(auth_dir, store_paths.iter().copied())?;
    if let Some(parent) = canon_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory for ui.auth_dir '{}': {e}",
                canon_dir.display()
            )
        })?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&canon_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(format!(
                "failed to create ui.auth_dir '{}': {e}",
                canon_dir.display()
            ));
        }
    }
    let dir_meta = std::fs::symlink_metadata(&canon_dir)
        .map_err(|e| format!("failed to inspect ui.auth_dir '{}': {e}", canon_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "ui.auth_dir '{}' must be a real directory (not a symlink or file)",
            canon_dir.display()
        ));
    }
    // Re-verify containment after directory creation.
    let verified_dir = validate_auth_dir_outside_stores(&canon_dir, store_paths.iter().copied())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if dir_meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(&verified_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| {
                    format!(
                        "failed to enforce 0700 mode on ui.auth_dir '{}': {e}",
                        verified_dir.display()
                    )
                })?;
        }
    }

    let id_path = verified_dir.join(INSTANCE_ID_FILENAME);
    if let Some(existing) = read_existing_instance_id(&id_path)? {
        return Ok((verified_dir, existing));
    }

    let candidate = mint_instance_id()?;
    let mut tmp = tempfile::NamedTempFile::new_in(&verified_dir).map_err(|e| {
        format!(
            "failed to create temp instance_id in '{}': {e}",
            verified_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 mode on temp instance_id: {e}"))?;
    }
    writeln!(tmp, "{candidate}")
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp instance_id: {e}"))?;
    match tmp.persist_noclobber(&id_path) {
        Ok(_) => Ok((verified_dir, candidate)),
        Err(pe) if pe.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_existing_instance_id(&id_path)?.ok_or_else(|| {
                format!(
                    "instance_id '{}' disappeared during concurrent initialization",
                    id_path.display()
                )
            })?;
            Ok((verified_dir, existing))
        }
        Err(pe) => Err(format!(
            "failed to persist instance_id '{}': {}",
            id_path.display(),
            pe.error
        )),
    }
}

pub(crate) fn is_auth_required(state: &AppState) -> bool {
    state.cfg.auth_token.is_some() || state.cfg.device_auth || state.device_auth.is_some()
}

enum DeviceLookup {
    Access(String),
    Session(String),
    WebDevice(String),
}

enum AuthStep {
    Resolved(Option<AuthContext>),
    NeedDevice(DeviceLookup),
}

/// Evaluates `Authorization` and auth cookies without falling back across malformed or rejected
/// credentials: any present `Authorization` header (including malformed/duplicate/unknown Bearer)
/// is authoritative and never falls back to cookies; when `device_auth` is enabled, a present
/// `imp_ui_session` cookie is authoritative and never falls back to `imp_ui_auth`.
fn classify_request_auth(state: &AppState, headers: &HeaderMap) -> AuthStep {
    match parse_authorization_header(headers) {
        ParsedAuthHeader::Malformed => return AuthStep::Resolved(None),
        ParsedAuthHeader::Bearer(tok) => {
            if let Some(expected) = state.cfg.auth_token.as_deref() {
                if ct_eq(tok.as_bytes(), expected.as_bytes()) {
                    return AuthStep::Resolved(Some(AuthContext::Static {
                        via: AuthTransport::Bearer,
                    }));
                }
            }
            if state.device_auth.is_some() && crate::device_auth::is_valid_opaque_token(tok) {
                return AuthStep::NeedDevice(DeviceLookup::Access(tok.to_string()));
            }
            return AuthStep::Resolved(None);
        }
        ParsedAuthHeader::Absent => {}
    }

    let session_cookie = extract_named_cookie(headers, SESSION_COOKIE_NAME);
    let device_cookie = extract_named_cookie(headers, DEVICE_COOKIE_NAME);
    let static_cookie = extract_named_cookie(headers, AUTH_COOKIE_NAME);
    if matches!(session_cookie, ParsedCookie::Malformed)
        || matches!(device_cookie, ParsedCookie::Malformed)
        || matches!(static_cookie, ParsedCookie::Malformed)
    {
        return AuthStep::Resolved(None);
    }
    if state.device_auth.is_some() {
        if let ParsedCookie::Value(sess) = session_cookie {
            if crate::device_auth::is_valid_opaque_token(sess) {
                return AuthStep::NeedDevice(DeviceLookup::Session(sess.to_string()));
            }
            return AuthStep::Resolved(None);
        }
        if let ParsedCookie::Value(dev) = device_cookie {
            if crate::device_auth::is_valid_opaque_token(dev) {
                return AuthStep::NeedDevice(DeviceLookup::WebDevice(dev.to_string()));
            }
            return AuthStep::Resolved(None);
        }
    }
    if let (ParsedCookie::Value(tok), Some(expected)) =
        (static_cookie, state.cfg.auth_token.as_deref())
    {
        if ct_eq(tok.as_bytes(), expected.as_bytes()) {
            return AuthStep::Resolved(Some(AuthContext::Static {
                via: AuthTransport::Cookie,
            }));
        }
    }
    AuthStep::Resolved(None)
}

fn finish_device_lookup(store: &DeviceAuthStore, lookup: DeviceLookup) -> Option<AuthContext> {
    match lookup {
        DeviceLookup::Access(tok) => store.authenticate_access_token(&tok),
        DeviceLookup::Session(sess) => store.authenticate_session_token(&sess),
        DeviceLookup::WebDevice(dev) => store.authenticate_web_device_token(&dev),
    }
    .map(AuthContext::Device)
}

pub(crate) async fn authenticate_request_async(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<AuthContext> {
    match classify_request_auth(state, headers) {
        AuthStep::Resolved(ctx) => ctx,
        AuthStep::NeedDevice(lookup) => {
            let store = Arc::clone(state.device_auth.as_ref()?);
            blocking(move || Ok(finish_device_lookup(&store, lookup)))
                .await
                .ok()
                .flatten()
        }
    }
}

fn parse_external_principal(raw: &str) -> Result<String, ApiErr> {
    if impromptu_store::is_store_principal(raw) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: reserved principal 'store' is forbidden on HTTP API".into(),
        ));
    }
    if raw == "human" {
        return Ok(impromptu_store::human_caller().principal);
    }
    impromptu_store::Caller::from_external(raw)
        .map(|c| c.principal)
        .map_err(|e| {
            if e.starts_with(impromptu_store::PERMISSION_DENIED_PREFIX) {
                ApiErr(StatusCode::FORBIDDEN, e)
            } else {
                ApiErr::bad(e)
            }
        })
}

/// Binds `x-impromptu-principal` strictly to the authenticated device record's `principal` so all
/// downstream [`resolve_http_caller`] call sites observe the device's identity and callers can
/// never escalate or spoof another principal via `x-impromptu-principal`.
fn bind_device_principal(headers: &mut HeaderMap, dev: &DeviceAuthContext) -> Result<(), ApiErr> {
    let mut vals = headers.get_all("x-impromptu-principal").iter();
    if let Some(first) = vals.next() {
        if vals.next().is_some() {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: duplicate x-impromptu-principal header".into(),
            ));
        }
        let raw = first
            .to_str()
            .map_err(|_| ApiErr::bad("invalid x-impromptu-principal header"))?
            .trim();
        if !raw.is_empty() {
            let requested = parse_external_principal(raw)?;
            if requested != dev.principal {
                return Err(ApiErr(
                    StatusCode::FORBIDDEN,
                    "permission denied: x-impromptu-principal cannot override device principal"
                        .into(),
                ));
            }
        }
    }
    let hv = HeaderValue::from_str(&dev.principal).map_err(|_| {
        ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: invalid device principal".into(),
        )
    })?;
    headers.insert(HeaderName::from_static("x-impromptu-principal"), hv);
    Ok(())
}

fn is_device_scope_allowed(dev: &DeviceAuthContext, method: &Method, path: &str) -> bool {
    if dev.has_scope(DeviceScope::Owner) {
        return true;
    }
    if !dev.has_scope(DeviceScope::ReadOnly) {
        return false;
    }
    if matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS) {
        return true;
    }
    if *method == Method::POST && matches!(path, "/api/read" | "/api/auth/session") {
        return true;
    }
    if *method == Method::DELETE {
        if let Some(target) = path.strip_prefix("/api/auth/devices/") {
            return target == dev.device_id;
        }
    }
    false
}

fn unauthorized_api_response() -> Response {
    let mut resp = ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    resp.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    resp
}

fn is_event_stream_response(resp: &Response) -> bool {
    resp.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/event-stream"))
        })
}

fn wrap_sse_with_device_revocation(
    resp: Response,
    store: Arc<DeviceAuthStore>,
    dev: DeviceAuthContext,
    server_stop: tokio_util::sync::CancellationToken,
) -> Response {
    let (mut parts, body) = resp.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let mut upstream = body.into_data_stream();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let remaining_ms = dev.expires_at_ms.saturating_sub(epoch_now_ms()).max(0) as u64;
        let expiry = tokio::time::sleep(Duration::from_millis(remaining_ms));
        tokio::pin!(expiry);
        let mut poll = tokio::time::interval(SSE_REVOCATION_POLL_INTERVAL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll.tick().await;
        let dev_cancel = dev.cancel.clone();
        let sess_cancel = dev.session_cancel.clone();
        let wait_sess = |tok: &Option<tokio_util::sync::CancellationToken>| {
            let tok = tok.clone();
            async move {
                match tok {
                    Some(t) => t.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            }
        };
        loop {
            tokio::select! {
                biased;
                _ = tx.closed() => break,
                _ = server_stop.cancelled() => break,
                _ = dev_cancel.cancelled() => break,
                _ = wait_sess(&sess_cancel) => break,
                _ = &mut expiry => break,
                _ = poll.tick() => {
                    let st = Arc::clone(&store);
                    let d = dev.clone();
                    let still_ok = tokio::task::spawn_blocking(move || st.is_auth_still_valid(&d))
                        .await
                        .unwrap_or(false);
                    if !still_ok {
                        break;
                    }
                }
                item = upstream.next() => {
                    if !store.is_auth_still_valid_fast(&dev) {
                        break;
                    }
                    let msg = match item {
                        Some(Ok(chunk)) => Ok(chunk),
                        Some(Err(err)) => Err(std::io::Error::other(err.to_string())),
                        None => break,
                    };
                    let is_err = msg.is_err();
                    let sent = tokio::select! {
                        biased;
                        _ = server_stop.cancelled() => false,
                        _ = dev_cancel.cancelled() => false,
                        _ = wait_sess(&sess_cancel) => false,
                        _ = &mut expiry => false,
                        res = tx.send(msg) => res.is_ok(),
                    };
                    if !sent || is_err {
                        break;
                    }
                }
            }
        }
    });
    Response::from_parts(parts, Body::from_stream(ReceiverStream::new(rx)))
}

pub(crate) fn is_http_untrusted(headers: &HeaderMap) -> bool {
    let untrusted_prov = hdr(headers, "x-impromptu-provenance")
        .map(str::trim)
        .is_some_and(|v| {
            v.eq_ignore_ascii_case("untrusted_data") || v.eq_ignore_ascii_case("untrusted")
        });
    let tainted = hdr(headers, "x-impromptu-tainted")
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    untrusted_prov || tainted
}

/// Standard vendor-neutral headers that reverse proxies or authenticated callers may use to pass
/// the human user's handle or email address.
const REQUEST_USER_HEADERS: &[&str] = &[
    "x-impromptu-principal",
    "x-forwarded-user",
    "x-remote-user",
    "remote-user",
    "x-auth-request-user",
    "x-auth-request-email",
    "x-forwarded-email",
];

/// Extract a sanitized, non-generic human display handle from authenticated/proxy request headers,
/// if present. Strips `human:` prefixes and `@domain` email suffixes and ignores non-human
/// principals (`agent:*`, `role:*`, `system:*`, `store:*`) as well as generic placeholders
/// (`human`, `owner`, `local`, `user`, `you`).
pub(crate) fn extract_request_human_user(headers: &HeaderMap) -> Option<String> {
    for &name in REQUEST_USER_HEADERS {
        let Some(raw) = hdr(headers, name) else { continue };
        let first = raw.split(',').next().map(str::trim).unwrap_or("");
        if let Some(clean) = crate::sanitize_human_user(first) {
            if !crate::is_generic_human_handle(&clean) {
                return Some(clean);
            }
        }
    }
    None
}

/// Resolve the caller identity for an HTTP API request.
///
/// Authenticated UI sessions without `x-impromptu-principal` default to [`impromptu_store::human_caller()`].
/// If `x-impromptu-principal` is supplied, it may narrow the caller to a non-human/agent or
/// non-owner principal (and rejects the reserved internal `"store"` principal with `403 Forbidden`).
pub(crate) fn resolve_http_caller(headers: &HeaderMap) -> Result<impromptu_store::Caller, ApiErr> {
    let Some(raw) = hdr(headers, "x-impromptu-principal").map(str::trim).filter(|s| !s.is_empty())
    else {
        return Ok(impromptu_store::human_caller());
    };
    if impromptu_store::is_store_principal(raw) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: reserved principal 'store' is forbidden on HTTP API".into(),
        ));
    }
    if raw == "human" {
        return Ok(impromptu_store::human_caller());
    }
    impromptu_store::Caller::from_external(raw).map_err(|e| {
        if e.starts_with(impromptu_store::PERMISSION_DENIED_PREFIX) {
            ApiErr(StatusCode::FORBIDDEN, e)
        } else {
            ApiErr::bad(e)
        }
    })
}

fn login_html(cfg: &crate::ServerConfig) -> String {
    let logo_v = crate::logo::resolve_server_logo_colors(cfg).cache_key();
    let overlay = crate::asset_pack::UiAssetOverlay::from_config(cfg);
    let theme_css = crate::asset_pack::read_theme_css(&overlay);
    let has_pair = cfg.device_auth;
    let has_token = cfg.auth_token.is_some() || !has_pair;
    let mut body = String::new();
    let both = has_pair && has_token;
    if both {
        body.push_str(
            r#"<div class="tabs" role="tablist" aria-label="Sign-in method"><button type="button" id="tab-pair" class="tab" role="tab" data-mode="pair" aria-selected="true" aria-controls="pair-f" tabindex="0">Pairing code</button><button type="button" id="tab-token" class="tab" role="tab" data-mode="token" aria-selected="false" aria-controls="f" tabindex="-1">Access token</button></div>"#,
        );
    }
    if has_pair {
        let role = if both { r#" role="tabpanel" aria-labelledby="tab-pair""# } else { "" };
        body.push_str(&format!(
            r#"<form id="pair-f"{role}><p>Pair this browser or Home Screen app with a one-time code.</p><div class="hint">Run <code>imp pair</code> and enter the 8-character code (single use).</div><input id="pair-code" type="text" placeholder="K7M4-P9Q2" aria-label="Pairing code" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" maxlength="64" required autofocus /><input id="pair-label" type="text" placeholder="Device label" aria-label="Device label" autocomplete="off" maxlength="128" /><button type="submit">Connect This Browser</button></form>"#
        ));
    }
    if has_token {
        let role = if both { r#" role="tabpanel" aria-labelledby="tab-token""# } else { "" };
        let (hidden, focus) = if has_pair { (" hidden", "") } else { ("", " autofocus") };
        body.push_str(&format!(
            r#"<form id="f"{role}{hidden}><p>Remote access requires your Impromptu UI access token.</p><div class="hint">Find your token in <code>[ui].auth_token</code> in <code>config.toml</code> or the <code>IMP_UI_TOKEN</code> server environment variable.</div><input id="tok" type="password" placeholder="Access token" aria-label="Access token" autocomplete="current-password" required{focus} /><button type="submit">Sign In</button></form>"#
        ));
    }
    LOGIN_HTML
        .replace("__IMP_LOGIN_BODY__", &body)
        .replace("__IMP_BASE_PATH__", &cfg.base_path)
        .replace("__IMP_LOGO_V__", &logo_v)
        .replacen("/*__IMP_THEME_CSS__*/", &theme_css.replace("</", "<\\/"), 1)
}

fn is_public_auth_exempt_path(path: &str) -> bool {
    matches!(
        path,
        "/healthz"
            | "/readyz"
            | "/.well-known/impromptu"
            | "/api/hello"
            | "/pair"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/status"
            | "/api/auth/pair/exchange"
            | "/api/auth/pair/web"
            | "/api/auth/token"
            | "/shell.html"
            | "/manifest.webmanifest"
            | "/favicon.svg"
            | "/icon.svg"
            | "/icon-192.png"
            | "/icon-512.png"
            | "/icon-512-maskable.png"
            | "/apple-touch-icon.png"
            | "/favicon.ico"
            | "/sw.js"
    )
}

pub(crate) async fn auth_middleware(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if !is_auth_required(&s) {
        return next.run(req).await;
    }
    let path = req.uri().path().to_string();
    if is_public_auth_exempt_path(&path) {
        return next.run(req).await;
    }
    if crate::api_ui_drive::is_turn_authed_drive_request(req.method(), &path) {
        return next.run(req).await;
    }
    let is_shell_page = matches!(path.as_str(), "/" | "/index.html" | "/guardrails");
    if matches!(path.as_str(), "/" | "/index.html") {
        if let Some(qtok) = extract_query_token(req.uri().query()) {
            // `/?token=` is strictly for legacy static `[ui].auth_token`; device tokens are never
            // accepted in URL query parameters.
            if let Some(expected) = s.cfg.auth_token.as_deref() {
                if ct_eq(qtok.as_bytes(), expected.as_bytes()) {
                    let cookie = auth_cookie_header(
                        expected,
                        is_https_request(req.headers()),
                        false,
                        &s.cfg.base_path,
                    );
                    let target = format!("{}/", s.cfg.base_path);
                    let mut resp =
                        (StatusCode::SEE_OTHER, [(header::LOCATION, target)]).into_response();
                    if let Ok(v) = HeaderValue::from_str(&cookie) {
                        resp.headers_mut().insert(header::SET_COOKIE, v);
                    }
                    return resp;
                }
            }
            return (
                StatusCode::UNAUTHORIZED,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                login_html(&s.cfg),
            )
                .into_response();
        }
    }

    let Some(auth_ctx) = authenticate_request_async(&s, req.headers()).await else {
        if is_shell_page {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                login_html(&s.cfg),
            )
                .into_response();
        }
        return unauthorized_api_response();
    };

    let device_ctx = match &auth_ctx {
        AuthContext::Device(dev) => {
            if let Err(err) = bind_device_principal(req.headers_mut(), dev) {
                return err.into_response();
            }
            if !is_device_scope_allowed(dev, req.method(), &path) {
                return ApiErr(
                    StatusCode::FORBIDDEN,
                    "permission denied: read_only device scope cannot mutate".into(),
                )
                .into_response();
            }
            let is_trusted = req
                .extensions()
                .get::<TrustedProxy>()
                .is_some_and(|tp| tp.0);
            if let (Some(login), Some(store)) = (
                crate::tailscale::extract_trusted_tailscale_login(req.headers(), is_trusted),
                s.device_auth.as_ref(),
            ) {
                store.record_tailscale_login(&dev.device_id, login);
            }
            Some(dev.clone())
        }
        AuthContext::Static { .. } => None,
    };

    req.extensions_mut().insert(auth_ctx);
    let resp = next.run(req).await;
    if let (Some(dev), Some(store)) = (device_ctx, s.device_auth.as_ref()) {
        if is_event_stream_response(&resp) {
            if !store.is_auth_still_valid_fast(&dev) {
                return unauthorized_api_response();
            }
            return wrap_sse_with_device_revocation(
                resp,
                Arc::clone(store),
                dev,
                s.stop.clone(),
            );
        }
    }
    resp
}

fn is_cookieless_shell_auth_post(method: &Method, path: &str) -> bool {
    *method == Method::POST && matches!(path, "/api/auth/pair/exchange" | "/api/auth/token")
}

pub(crate) async fn csrf_origin_middleware(
    State(s): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if matches!(
        req.method(),
        &Method::POST | &Method::DELETE | &Method::PUT | &Method::PATCH
    ) {
        let auth_ctx = req.extensions().get::<AuthContext>();
        if is_bearer_only_csrf_exempt(auth_ctx, req.headers()) {
            return next.run(req).await;
        }
        let origin = match parse_single_origin_header(req.headers()) {
            Ok(o) => o,
            Err(()) => {
                return ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into())
                    .into_response();
            }
        };
        if let Some(origin) = origin {
            let allow_shell_auth = !has_any_cookie(req.headers())
                && is_cookieless_shell_auth_post(req.method(), req.uri().path())
                && match_allowed_cors_origin(origin, &s.cfg.cors_origins).is_some();
            if !allow_shell_auth {
                let uri = origin.trim().parse::<Uri>().ok();
                let http = |u: &Uri| {
                    matches!(u.scheme_str(), Some(x) if x.eq_ignore_ascii_case("http") || x.eq_ignore_ascii_case("https"))
                };
                let oh = uri
                    .filter(http)
                    .and_then(|u| authority_host(u.authority()?.as_str()));
                let trusted_proxy = req
                    .extensions()
                    .get::<TrustedProxy>()
                    .is_some_and(|tp| tp.0);
                let ok = oh.as_deref().is_some_and(|oh| {
                    is_allowed_origin_host(oh, req.headers(), s.cfg.allow_remote, trusted_proxy)
                });
                if !ok {
                    return ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into())
                        .into_response();
                }
            }
        }
    }
    next.run(req).await
}

#[derive(Deserialize)]
struct AuthLoginReq {
    #[serde(default)]
    token: String,
}

pub(crate) async fn handle_get_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    if !is_auth_required(&state) {
        return Ok(json_ok(
            StatusCode::OK,
            json!({ "auth_required": false, "authenticated": true }),
        ));
    }
    let ctx = authenticate_request_async(&state, &headers).await;
    let mut payload = json!({ "auth_required": true, "authenticated": ctx.is_some() });
    if let Some(AuthContext::Device(dev)) = ctx {
        payload["device_id"] = json!(dev.device_id);
        payload["principal"] = json!(dev.principal);
        payload["scopes"] = json!(dev.scopes);
        payload["expires_at_ms"] = json!(dev.expires_at_ms);
    }
    Ok(json_ok(StatusCode::OK, payload))
}

pub(crate) async fn handle_post_auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let Some(expected) = state.cfg.auth_token.as_deref() else {
        if is_auth_required(&state) {
            return Err(ApiErr(
                StatusCode::UNAUTHORIZED,
                "static token login is disabled; pair a device instead".into(),
            ));
        }
        return Ok(json_ok(StatusCode::OK, json!({ "ok": true, "auth_required": false })));
    };
    let supplied = match parse_authorization_header(&headers) {
        ParsedAuthHeader::Malformed => {
            return Err(ApiErr(StatusCode::UNAUTHORIZED, "invalid auth token".into()));
        }
        ParsedAuthHeader::Bearer(tok) => Some(tok.to_string()),
        ParsedAuthHeader::Absent => serde_json::from_slice::<AuthLoginReq>(&body)
            .ok()
            .map(|r| r.token.trim().to_string())
            .filter(|t| !t.is_empty()),
    };
    if !supplied.as_deref().is_some_and(|t| ct_eq(t.as_bytes(), expected.as_bytes())) {
        return Err(ApiErr(StatusCode::UNAUTHORIZED, "invalid auth token".into()));
    }
    let cookie = auth_cookie_header(
        expected,
        is_https_request(&headers),
        false,
        &state.cfg.base_path,
    );
    let mut resp = json_ok(StatusCode::OK, json!({ "ok": true, "authenticated": true }));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

pub(crate) async fn handle_post_auth_logout(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let mut session_tokens = Vec::new();
    let mut device_tokens = Vec::new();
    let mut had_session_cookie = false;
    let mut had_device_cookie = false;
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                let tok = v.trim();
                match k.trim() {
                    SESSION_COOKIE_NAME => {
                        had_session_cookie = true;
                        if crate::device_auth::is_valid_opaque_token(tok) {
                            session_tokens.push(tok.to_string());
                        }
                    }
                    DEVICE_COOKIE_NAME => {
                        had_device_cookie = true;
                        if crate::device_auth::is_valid_opaque_token(tok) {
                            device_tokens.push(tok.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(store) = state
        .device_auth
        .as_ref()
        .filter(|_| !session_tokens.is_empty() || !device_tokens.is_empty())
    {
        let store = Arc::clone(store);
        blocking(move || {
            for tok in session_tokens {
                if let Err(err) = store.revoke_session_token(&tok) {
                    eprintln!("[ui] failed to revoke session cookie on logout: {err}");
                    return Err(ApiErr(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "failed to revoke session".into(),
                    ));
                }
            }
            for tok in device_tokens {
                if let Err(err) = store.revoke_web_device_token(&tok) {
                    eprintln!("[ui] failed to revoke device cookie on logout: {err}");
                    return Err(ApiErr(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "failed to revoke session".into(),
                    ));
                }
            }
            Ok(())
        })
        .await?;
    }
    let cookie = auth_cookie_header("", is_https_request(&headers), true, &state.cfg.base_path);
    let mut resp = json_ok(StatusCode::OK, json!({ "ok": true }));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    if state.device_auth.is_some() || had_session_cookie {
        let secure = should_set_session_cookie_secure(&headers, is_trusted);
        let clear_sess = session_cookie_header("", 0, secure, true, &state.cfg.base_path);
        if let Ok(v) = HeaderValue::from_str(&clear_sess) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    if state.device_auth.is_some() || had_device_cookie {
        let peer_ip = connect_info.map(|Extension(ci)| ci.0.ip());
        let secure = should_set_device_cookie_secure(&headers, is_trusted, peer_ip);
        let clear_dev = device_cookie_header("", 0, secure, true, &state.cfg.base_path);
        if let Ok(v) = HeaderValue::from_str(&clear_dev) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_cookie_header_uses_samesite_lax_and_preserves_security_attrs() {
        let http_cookie = auth_cookie_header("tok-1", false, false, "");
        assert!(http_cookie.contains("imp_ui_auth=tok-1"));
        assert!(http_cookie.contains("HttpOnly"));
        assert!(http_cookie.contains("SameSite=Lax"), "got: {http_cookie}");
        assert!(!http_cookie.contains("SameSite=Strict"), "got: {http_cookie}");
        assert!(http_cookie.contains("Path=/"));
        assert!(!http_cookie.contains("; Secure"));

        let https_cookie = auth_cookie_header("tok-1", true, false, "");
        assert!(https_cookie.contains("SameSite=Lax"));
        assert!(https_cookie.contains("; Secure"));

        let cleared = auth_cookie_header("", true, true, "");
        assert!(cleared.contains("imp_ui_auth=;"));
        assert!(cleared.contains("SameSite=Lax"));
        assert!(cleared.contains("Max-Age=0"));
        assert!(cleared.contains("; Secure"));

        let subpath = auth_cookie_header("tok-2", true, false, "/imp");
        assert!(subpath.contains("Path=/imp; Secure"), "got: {subpath}");
        let subpath_clear = auth_cookie_header("", false, true, "/imp");
        assert!(subpath_clear.contains("Path=/imp; Max-Age=0"), "got: {subpath_clear}");
    }

    #[test]
    fn sanitize_forwarded_headers_enforces_trust_and_drops_malformed() {
        let mut untrusted = HeaderMap::new();
        untrusted.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        untrusted.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        untrusted.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.1"));
        untrusted.insert("x-forwarded-prefix", HeaderValue::from_static("/evil"));
        untrusted.insert("x-forwarded-user", HeaderValue::from_static("admin"));
        untrusted.insert("x-forwarded-custom", HeaderValue::from_static("1"));
        untrusted.insert("forwarded", HeaderValue::from_static("proto=https"));
        untrusted.insert("x-real-ip", HeaderValue::from_static("203.0.113.1"));
        untrusted.insert("x-auth-request-user", HeaderValue::from_static("admin"));
        untrusted.insert("remote-user", HeaderValue::from_static("admin"));
        untrusted.insert("x-impromptu-principal", HeaderValue::from_static("agent:w1"));
        untrusted.insert("host", HeaderValue::from_static("127.0.0.1:7700"));
        sanitize_forwarded_headers(&mut untrusted, false);
        for stripped in [
            "x-forwarded-proto",
            "x-forwarded-host",
            "x-forwarded-for",
            "x-forwarded-prefix",
            "x-forwarded-user",
            "x-forwarded-custom",
            "forwarded",
            "x-real-ip",
            "x-auth-request-user",
            "remote-user",
        ] {
            assert!(!untrusted.contains_key(stripped), "must strip {stripped}");
        }
        assert_eq!(hdr(&untrusted, "x-impromptu-principal"), Some("agent:w1"));
        assert_eq!(hdr(&untrusted, "host"), Some("127.0.0.1:7700"));

        // Trusted peer: valid headers normalized.
        let mut valid = HeaderMap::new();
        valid.insert("x-forwarded-proto", HeaderValue::from_static(" HTTPS , http"));
        valid.insert("x-forwarded-host", HeaderValue::from_static(" App.Example.COM:8443, p:80"));
        valid.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.5, 10.0.0.2"));
        valid.insert("x-forwarded-prefix", HeaderValue::from_static(" /imp/ "));
        valid.insert("x-forwarded-user", HeaderValue::from_static("alice@example.com"));
        sanitize_forwarded_headers(&mut valid, true);
        assert_eq!(hdr(&valid, "x-forwarded-proto"), Some("https"));
        assert_eq!(hdr(&valid, "x-forwarded-host"), Some("app.example.com:8443"));
        assert_eq!(hdr(&valid, "x-forwarded-for"), Some("203.0.113.5, 10.0.0.2"));
        assert_eq!(hdr(&valid, "x-forwarded-prefix"), Some("/imp"));
        assert_eq!(hdr(&valid, "x-forwarded-user"), Some("alice@example.com"));

        // Trusted peer: malformed & non-UTF-8 headers dropped without panicking.
        let mut bad = HeaderMap::new();
        bad.insert("x-forwarded-proto", HeaderValue::from_static("javascript"));
        bad.insert("x-forwarded-host", HeaderValue::from_static("user@evil.com/path"));
        bad.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.1, not-an-ip"));
        bad.insert("x-forwarded-prefix", HeaderValue::from_static("/imp/../etc"));
        bad.insert("x-forwarded-user", HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap());
        sanitize_forwarded_headers(&mut bad, true);
        assert!(bad.is_empty(), "expected all malformed headers dropped, got: {bad:?}");

        let mut bad_bytes = HeaderMap::new();
        bad_bytes.insert("x-forwarded-host", HeaderValue::from_bytes(&[0x80, 0x81]).unwrap());
        bad_bytes.insert("x-forwarded-proto", HeaderValue::from_bytes(&[0x80]).unwrap());
        bad_bytes.insert("x-forwarded-for", HeaderValue::from_bytes(&[0x80]).unwrap());
        bad_bytes.insert("x-forwarded-prefix", HeaderValue::from_bytes(&[0x80]).unwrap());
        sanitize_forwarded_headers(&mut bad_bytes, true);
        assert!(bad_bytes.is_empty());

        for bad_host in ["example.com:99999", "example.com:0", "example.com:", "[not-ipv6]"] {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-host", HeaderValue::from_static(bad_host));
            sanitize_forwarded_headers(&mut h, true);
            assert!(!h.contains_key("x-forwarded-host"), "must drop {bad_host}");
        }

        let cidrs: Vec<IpCidr> = vec!["127.0.0.1/32".parse().unwrap()];
        assert!(!is_trusted_proxy_peer(None, &cidrs));
        assert!(is_trusted_proxy_peer(Some("127.0.0.1".parse().unwrap()), &cidrs));
        assert!(!is_trusted_proxy_peer(Some("127.0.0.2".parse().unwrap()), &cidrs));
    }

    #[test]
    fn auth_dir_containment_and_instance_id_persistence() {
        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store_db = store_dir.join("store.db");
        std::fs::write(&store_db, b"").unwrap();

        // Equal, nested (existing & missing), and `..` resolving inside store_dir are rejected.
        assert!(validate_auth_dir_outside_stores(&store_dir, [store_db.as_path()]).is_err());
        assert!(
            validate_auth_dir_outside_stores(&store_dir.join("auth"), [store_db.as_path()])
                .is_err()
        );
        assert!(
            validate_auth_dir_outside_stores(&store_dir.join("a/b/c"), [store_db.as_path()])
                .is_err()
        );
        assert!(
            validate_auth_dir_outside_stores(
                &tmp.path().join("other/../store/auth"),
                [store_db.as_path()]
            )
            .is_err()
        );

        // Relative paths resolving into the same directory as a relative store.db are rejected.
        assert!(
            validate_auth_dir_outside_stores(Path::new("auth"), [Path::new("store.db")]).is_err()
        );
        assert!(
            validate_auth_dir_outside_stores(Path::new("./sub/auth"), [Path::new("./store.db")])
                .is_err()
        );

        // Sibling with matching string prefix and `..` escaping store_dir are allowed.
        let sibling_prefix = tmp.path().join("store_auth");
        assert!(
            validate_auth_dir_outside_stores(&sibling_prefix, [store_db.as_path()]).is_ok()
        );
        assert!(
            validate_auth_dir_outside_stores(
                &store_dir.join("../auth_escaped"),
                [store_db.as_path()]
            )
            .is_ok()
        );
        // Memory & remote store targets do not block local auth_dir.
        assert!(
            validate_auth_dir_outside_stores(&store_dir, [Path::new(":memory:")]).is_ok()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            // Symlink outside pointing to existing or missing path inside store_dir -> rejected.
            let link_into = tmp.path().join("link_into");
            symlink(&store_dir, &link_into).unwrap();
            assert!(
                validate_auth_dir_outside_stores(&link_into.join("auth"), [store_db.as_path()])
                    .is_err()
            );
            let dangling_into = tmp.path().join("dangling_into");
            symlink(store_dir.join("missing_auth"), &dangling_into).unwrap();
            assert!(
                validate_auth_dir_outside_stores(&dangling_into, [store_db.as_path()]).is_err()
            );
            // Symlink located inside store_dir pointing outside -> rejected.
            let outside = tmp.path().join("outside_real");
            std::fs::create_dir_all(&outside).unwrap();
            let link_inside = store_dir.join("auth_link");
            symlink(&outside, &link_inside).unwrap();
            assert!(
                validate_auth_dir_outside_stores(&link_inside, [store_db.as_path()]).is_err()
            );
            // Symlinked store.db guards both the link's parent and target's parent.
            let other_dir = tmp.path().join("link_store_dir");
            std::fs::create_dir_all(&other_dir).unwrap();
            let store_link = other_dir.join("alias.db");
            symlink(&store_db, &store_link).unwrap();
            assert!(
                validate_auth_dir_outside_stores(&store_dir.join("auth"), [store_link.as_path()])
                    .is_err()
            );
            assert!(
                validate_auth_dir_outside_stores(&other_dir.join("auth"), [store_link.as_path()])
                    .is_err()
            );

            // Persistence + 0700/0600 permissions + tightening on reload.
            let auth_dir = tmp.path().join("nested_parent/auth");
            let (canon, id1) =
                ensure_auth_dir_and_instance_id(&auth_dir, &[store_db.as_path()]).unwrap();
            assert!(is_valid_instance_id(&id1), "got: {id1}");
            assert_eq!(
                std::fs::metadata(&canon).unwrap().permissions().mode() & 0o777,
                0o700
            );
            let id_file = canon.join(INSTANCE_ID_FILENAME);
            assert_eq!(
                std::fs::metadata(&id_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            std::fs::set_permissions(&canon, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&id_file, std::fs::Permissions::from_mode(0o644)).unwrap();
            let (_, id2) =
                ensure_auth_dir_and_instance_id(&auth_dir, &[store_db.as_path()]).unwrap();
            assert_eq!(id1, id2);
            assert_eq!(
                std::fs::metadata(&canon).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&id_file).unwrap().permissions().mode() & 0o777,
                0o600
            );

            // Corrupt and symlinked instance_id files fail closed.
            let corrupt_dir = tmp.path().join("corrupt_auth");
            std::fs::create_dir_all(&corrupt_dir).unwrap();
            std::fs::write(corrupt_dir.join(INSTANCE_ID_FILENAME), "not-valid\n").unwrap();
            assert!(
                ensure_auth_dir_and_instance_id(&corrupt_dir, &[store_db.as_path()]).is_err()
            );
            let sym_id_dir = tmp.path().join("sym_id_auth");
            std::fs::create_dir_all(&sym_id_dir).unwrap();
            symlink(&id_file, sym_id_dir.join(INSTANCE_ID_FILENAME)).unwrap();
            assert!(
                ensure_auth_dir_and_instance_id(&sym_id_dir, &[store_db.as_path()]).is_err()
            );
        }
    }

    #[test]
    fn m1_2_auth_header_origin_cookie_and_client_ip_rules() {
        let mut h = HeaderMap::new();
        assert_eq!(parse_authorization_header(&h), ParsedAuthHeader::Absent);
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok123"));
        assert_eq!(parse_authorization_header(&h), ParsedAuthHeader::Bearer("tok123"));
        h.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok123"));
        assert_eq!(parse_authorization_header(&h), ParsedAuthHeader::Malformed);

        for bad in ["", "Bearer", "Bearer   ", "Basic abc", "Bearer a b"] {
            let mut bh = HeaderMap::new();
            bh.insert(header::AUTHORIZATION, HeaderValue::from_static(bad));
            assert_eq!(parse_authorization_header(&bh), ParsedAuthHeader::Malformed, "{bad}");
        }

        // Loopback origin allowed only when effective request host is loopback.
        let mut rem = HeaderMap::new();
        rem.insert(header::HOST, HeaderValue::from_static("remote.example"));
        assert!(!is_allowed_origin_host("localhost", &rem, true, false));
        assert!(!is_allowed_origin_host("127.0.0.1", &rem, true, false));
        assert!(is_allowed_origin_host("remote.example", &rem, true, false));

        // Trusted X-Forwarded-Host supersedes internal upstream Host.
        let mut proxied = HeaderMap::new();
        proxied.insert(header::HOST, HeaderValue::from_static("127.0.0.1:7700"));
        proxied.insert("x-forwarded-host", HeaderValue::from_static("lab.example.com"));
        assert!(!is_allowed_origin_host("127.0.0.1", &proxied, false, true));
        assert!(is_allowed_origin_host("lab.example.com", &proxied, false, true));
        assert!(is_allowed_origin_host("127.0.0.1", &proxied, false, false));

        // Session cookie Secure flag: omitted strictly on loopback / local cleartext HTTP.
        let mut local = HeaderMap::new();
        local.insert(header::HOST, HeaderValue::from_static("127.0.0.1:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("192.168.1.10:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("box.local:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("app.localhost:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("macbook:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("[fc00::1]:7700"));
        assert!(!should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("[fc::1]:7700"));
        assert!(should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("[not-ipv6]:7700"));
        assert!(should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static(".local:7700"));
        assert!(should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("100.64.0.10:7700"));
        assert!(should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("box.tail1234.ts.net"));
        assert!(should_set_session_cookie_secure(&local, false));
        local.insert(header::HOST, HeaderValue::from_static("lab.example.com"));
        assert!(should_set_session_cookie_secure(&local, false));
        let mut local_https = HeaderMap::new();
        local_https.insert(header::HOST, HeaderValue::from_static("127.0.0.1:7700"));
        local_https.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(should_set_session_cookie_secure(&local_https, true));
        local_https.insert(header::HOST, HeaderValue::from_static("macbook:7700"));
        assert!(should_set_session_cookie_secure(&local_https, true));
        assert!(should_set_session_cookie_secure(&HeaderMap::new(), false));

        // Right-to-left XFF extraction picks first untrusted hop.
        let trusted: Vec<IpCidr> = vec!["127.0.0.1/32".parse().unwrap(), "10.0.0.0/8".parse().unwrap()];
        let mut xff = HeaderMap::new();
        xff.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 198.51.100.4, 10.1.2.3"),
        );
        assert_eq!(
            client_ip_from_request(Some("127.0.0.1".parse().unwrap()), &xff, true, &trusted),
            Some("198.51.100.4".parse().unwrap())
        );
        assert_eq!(
            client_ip_from_request(Some("192.0.2.5".parse().unwrap()), &xff, false, &trusted),
            Some("192.0.2.5".parse().unwrap())
        );

        // CORS origin matching + path eligibility.
        let extra = vec!["https://shell.example.com".to_string()];
        assert_eq!(
            match_allowed_cors_origin("capacitor://localhost", &extra).as_deref(),
            Some("capacitor://localhost")
        );
        assert_eq!(
            match_allowed_cors_origin("https://appassets.androidplatform.net", &extra).as_deref(),
            Some("https://appassets.androidplatform.net")
        );
        assert_eq!(
            match_allowed_cors_origin("https://SHELL.example.com:443", &extra).as_deref(),
            Some("https://shell.example.com")
        );
        assert!(match_allowed_cors_origin("https://evil.example", &extra).is_none());
        assert!(is_cors_eligible_path("/.well-known/impromptu", "/imp"));
        assert!(is_cors_eligible_path("/imp/.well-known/impromptu", "/imp"));
        assert!(is_cors_eligible_path("/readyz", ""));
        assert!(is_cors_eligible_path("/imp/readyz", "/imp"));
        assert!(!is_cors_eligible_path("/readyz", "/imp"));
        assert!(is_cors_eligible_path("/imp/api/hello", "/imp"));
        assert!(!is_cors_eligible_path("/imp/api/frame", "/imp"));
        assert!(!is_cors_eligible_path("/imp/api/frame/abc", "/imp"));
        assert!(!is_cors_eligible_path("/imp/plugin-assets/x/y", "/imp"));
        assert!(!is_cors_eligible_path("/imposter/api/hello", "/imp"));
    }
}
