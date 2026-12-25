//! Tailscale M1 transport hygiene, unified `/pair` web/PWA pairing, read-only
//! `GET /api/auth/remote-access` status probe, zero-dependency ISO/IEC 18004
//! byte-mode ECC-M QR encoder + terminal renderer, and offline
//! [`DeviceAuthStore`] helpers (`specs/tailscale.md` sec. 3-7).

use crate::api_settings::{is_direct_human_caller, is_settings_request_tainted};
use crate::asset_pack::{read_theme_css, CspNonce, UiAssetOverlay};
use crate::auth::{
    authority_host, client_ip_from_request, device_cookie_header, ensure_auth_dir_and_instance_id,
    has_named_cookie, is_allowed_origin_host, is_auth_required, parse_single_origin_header,
    resolve_http_caller, session_cookie_header, should_set_device_cookie_secure,
    should_set_session_cookie_secure, AuthContext, TrustedProxy, SESSION_COOKIE_NAME,
};
use crate::device_auth::{
    require_device_store, DeviceAuthError, DeviceAuthStore, DeviceScope, DeviceSummary,
    PairExchangeInput, PairStartInput, PairStartOutput, RevokeOutcome, MAX_AUTH_BODY_BYTES,
};
use crate::frame::resolve_request_origin_with;
use crate::server::{blocking, json_ok, ApiErr, AppState};
use crate::settings::{
    default_auth_dir, strip_base_path, validate_auth_dir_path, validate_cors_origin, UiConfig,
};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, OriginalUri, State};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use chrono::{DateTime, Datelike};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::config::{is_loopback_host, resolve_path, strip_brackets};
use impromptu_store::epoch_now_ms;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Request header stamped by Tailscale on public Funnel ingress (always lowercased in `HeaderMap`).
pub(crate) const TAILSCALE_FUNNEL_HEADER: &str = "tailscale-funnel-request";
pub(crate) const TAILSCALE_USER_LOGIN_HEADER: &str = "tailscale-user-login";
pub(crate) const TAILSCALE_USER_NAME_HEADER: &str = "tailscale-user-name";
pub(crate) const TAILSCALE_USER_PIC_HEADER: &str = "tailscale-user-profile-pic";
pub(crate) const TAILSCALE_HEADERS_INFO_HEADER: &str = "tailscale-headers-info";

/// Maximum byte length of a single normalized `[ui].funnel_allow_paths` entry.
pub const MAX_FUNNEL_ALLOW_PATH_BYTES: usize = 256;
/// Hard ceiling on total `tailscale {status,serve status} --json` probe runtime.
pub const MAX_REMOTE_ACCESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum UTF-8 payload bytes accepted by [`encode_qr`] (ISO/IEC 18004 v16, byte mode, ECC-M).
pub const QR_MAX_BYTES: usize = 450;
/// Quiet-zone border (in modules) rendered around [`render_qr_terminal`] output.
pub const QR_QUIET_ZONE: usize = 4;

const MAX_TAILSCALE_LOGIN_BYTES: usize = 254;
const MAX_TAILSCALE_NAME_BYTES: usize = 256;
const MAX_TAILSCALE_URL_BYTES: usize = 2048;
const MAX_PROBE_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PERCENT_DECODE_ROUNDS: usize = 4;
const DEFAULT_UI_PORT: u16 = 7700;

// ── Funnel path validation, matching & Tailscale header hygiene ─────────────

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

/// Validates and normalizes one `[ui].funnel_allow_paths` prefix (`"/mcp"`, `"/.well-known/"`).
///
/// Rejects empty values, root `"/"`, missing leading `'/'`, `"//"`, `.`/`..` segments,
/// query/fragment, wildcards, backslashes, percent-encoding, control characters, whitespace, and
/// `/api/auth` or `/api/auth/*`. Strips a single trailing `'/'`.
pub fn validate_funnel_allow_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.funnel_allow_paths entry must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.funnel_allow_paths entry must not be empty".into());
    }
    if trimmed == "/" {
        return Err("ui.funnel_allow_paths must not allow root '/'".into());
    }
    if !trimmed.starts_with('/') {
        return Err(format!("ui.funnel_allow_paths entry '{trimmed}' must start with '/'"));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(format!(
            "ui.funnel_allow_paths entry '{trimmed}' must not contain a query string or fragment"
        ));
    }
    if trimmed.contains("//") {
        return Err(format!("ui.funnel_allow_paths entry '{trimmed}' must not contain '//'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "ui.funnel_allow_paths entry '{trimmed}' contains unsupported characters (allowed: ASCII letters, digits, '/', '-', '_', '.', '~')"
        ));
    }
    let stripped = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if stripped.len() > MAX_FUNNEL_ALLOW_PATH_BYTES {
        return Err(format!(
            "ui.funnel_allow_paths entry exceeds {MAX_FUNNEL_ALLOW_PATH_BYTES} bytes"
        ));
    }
    for seg in stripped[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "ui.funnel_allow_paths entry '{trimmed}' must not contain empty, '.', or '..' segments"
            ));
        }
    }
    if is_forbidden_funnel_auth_path(stripped) {
        return Err("ui.funnel_allow_paths must not allow /api/auth or /api/auth/*".into());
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
            .map_err(|e| format!("ui.funnel_allow_paths[{idx}]: {e}"))?;
        if !base_path.is_empty() {
            if let Some(rel) = strip_base_path(&norm, base_path) {
                if rel == "/" {
                    return Err(format!(
                        "ui.funnel_allow_paths[{idx}]: must not allow mounted root '{base_path}'"
                    ));
                }
                if is_forbidden_funnel_auth_path(rel) {
                    return Err(format!(
                        "ui.funnel_allow_paths[{idx}]: must not allow /api/auth or /api/auth/*"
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

/// Evaluates whether a request carrying `Tailscale-Funnel-Request` may proceed.
///
/// Fails closed unless `allow_funnel` is `true`, `allow_paths` is non-empty, `raw_path` has no
/// traversal / empty / percent-encoded dot or slash segments, is neither `/` nor `/api/auth*`
/// (before or after stripping `base_path`), and matches an entry on a path-segment boundary.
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
    // Outside `base_path`, only RFC 8615 root `/.well-known/*` is mounted.
    segment_prefix_match(raw_norm, "/.well-known")
        && allow_paths
            .iter()
            .any(|p| segment_prefix_match(raw_norm, p) && segment_prefix_match(&decoded, p))
}

/// Validates and normalizes an advisory `Tailscale-User-Login` value (e.g. `alice@example.com`,
/// `alice@github`, or a bare Headscale handle). Never used for authentication.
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

fn single_header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut vals = headers.get_all(name).iter();
    let first = vals.next()?;
    if vals.next().is_some() {
        return None;
    }
    first.to_str().ok()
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
            && u.authority().is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
    })
}

/// Drops all `Tailscale-User-*` and `Tailscale-Headers-Info` headers unconditionally.
pub(crate) fn strip_tailscale_identity_headers(headers: &mut HeaderMap) {
    let drop_names: Vec<HeaderName> = headers
        .keys()
        .filter(|k| {
            let s = k.as_str();
            s.starts_with("tailscale-user-") || s == TAILSCALE_HEADERS_INFO_HEADER
        })
        .cloned()
        .collect();
    for name in drop_names {
        headers.remove(&name);
    }
}

/// Validates `Tailscale-User-*` and `Tailscale-Headers-Info` supplied by a trusted proxy,
/// dropping duplicate, control-character, non-UTF-8, oversized, or malformed values.
pub(crate) fn sanitize_trusted_tailscale_headers(headers: &mut HeaderMap) {
    if headers.contains_key(TAILSCALE_USER_LOGIN_HEADER) {
        let clean = single_header_str(headers, TAILSCALE_USER_LOGIN_HEADER)
            .and_then(sanitize_tailscale_user_login)
            .and_then(|s| HeaderValue::from_str(&s).ok());
        match clean {
            Some(hv) => {
                headers.insert(HeaderName::from_static(TAILSCALE_USER_LOGIN_HEADER), hv);
            }
            None => {
                headers.remove(TAILSCALE_USER_LOGIN_HEADER);
            }
        }
    }
    if headers.contains_key(TAILSCALE_USER_NAME_HEADER) {
        let ok = single_header_str(headers, TAILSCALE_USER_NAME_HEADER).is_some_and(|s| {
            let t = s.trim();
            !t.is_empty() && t.len() <= MAX_TAILSCALE_NAME_BYTES && !s.chars().any(char::is_control)
        });
        if !ok {
            headers.remove(TAILSCALE_USER_NAME_HEADER);
        }
    }
    for name in [TAILSCALE_USER_PIC_HEADER, TAILSCALE_HEADERS_INFO_HEADER] {
        if headers.contains_key(name)
            && !single_header_str(headers, name).is_some_and(is_valid_tailscale_meta_url)
        {
            headers.remove(name);
        }
    }
    let bad_extra: Vec<HeaderName> = headers
        .keys()
        .filter(|k| {
            k.as_str().starts_with("tailscale-user-")
                && !headers
                    .get_all(*k)
                    .iter()
                    .all(|v| v.to_str().is_ok_and(|s| !s.chars().any(char::is_control)))
        })
        .cloned()
        .collect();
    for name in bad_extra {
        headers.remove(&name);
    }
}

/// Extracts the sanitized advisory `Tailscale-User-Login` strictly when `trusted_proxy` is `true`.
pub(crate) fn extract_trusted_tailscale_login(
    headers: &HeaderMap,
    trusted_proxy: bool,
) -> Option<String> {
    if !trusted_proxy {
        return None;
    }
    single_header_str(headers, TAILSCALE_USER_LOGIN_HEADER).and_then(sanitize_tailscale_user_login)
}

/// Injects `[ui].allow_funnel` and `[ui].funnel_allow_paths` into the `SettingsCatalog` `ui`
/// section schema without growing `ui/src/api_settings.rs` (`ui_domain_api_loc`).
pub(crate) fn with_tailscale_ui_schema(mut schema: Value) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert(
            "allow_funnel".into(),
            json!({
                "type": "boolean",
                "default": false,
                "title": "Allow scoped Tailscale Funnel",
                "description": "Permit requests carrying Tailscale-Funnel-Request strictly on normalized prefixes in ui.funnel_allow_paths (default false rejects all Funnel requests with 403; / and /api/auth/* remain blocked).",
                "x-reload": "restart",
                "x-door": "one-way",
                "x-advanced": true
            }),
        );
        props.insert(
            "funnel_allow_paths".into(),
            json!({
                "type": "array",
                "items": { "type": "string", "minLength": 2, "maxLength": MAX_FUNNEL_ALLOW_PATH_BYTES },
                "default": [],
                "title": "Tailscale Funnel allowlist paths",
                "description": "Normalized '/' path prefixes matched on segment boundaries (e.g. /.well-known or /mcp) when ui.allow_funnel is true; rejects /, dot-segments, percent-encoding, and /api/auth/*.",
                "x-reload": "restart",
                "x-door": "one-way",
                "x-advanced": true
            }),
        );
    }
    schema
}

/// Builds the unified `<base>/pair#code=<qr_code>` URL for `https://` and loopback `http://`
/// origins (matching `mobile/src/pairing.ts` and `imp_ui_device` `Secure` cookie rules).
pub(crate) fn build_web_pair_url(base_url: &str, qr_code: &str) -> Option<String> {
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

// ── Unified `/pair` page & `POST /api/auth/pair/web` ────────────────────────

const PAIR_HTML: &str = r##"<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="dark"><meta name="theme-color" content="#282c34"><meta name="referrer" content="no-referrer">
<title>Pair Device — __IMP_DISPLAY_NAME__</title>
<link rel="manifest" href="__IMP_BASE_PATH__/manifest.webmanifest">
<link rel="icon" href="__IMP_BASE_PATH__/favicon.svg?v=__IMP_LOGO_V__" type="image/svg+xml" sizes="any">
<link rel="apple-touch-icon" href="__IMP_BASE_PATH__/apple-touch-icon.png?v=__IMP_LOGO_V__" sizes="180x180">
<script nonce="__IMP_NONCE__">(function(){try{var r=document.documentElement,s='';try{s=localStorage.getItem('imp:theme')||'';}catch(e){}var t=s.trim(),d=t==='light'||t==='dark'?{theme:'default',scheme:t}:(t?JSON.parse(t):{});if(d&&typeof d==='object'){var id=typeof d.theme==='string'?d.theme:d.id;if(typeof id==='string'&&/^[a-z][a-z0-9-]{1,31}$/.test(id))r.setAttribute('data-theme',id);var sc=d.scheme||d.colorScheme;if(sc==='light'||sc==='dark'){r.setAttribute('data-scheme',sc);}else if(t){r.removeAttribute('data-scheme');}else{r.setAttribute('data-scheme','dark');}}}catch(e){}})();</script>
<style id="imp-tokens-css" nonce="__IMP_NONCE__">/*__IMP_THEME_CSS__*/</style>
<style id="imp-pair-css" nonce="__IMP_NONCE__">
  :root { color-scheme: light dark; }
  html[data-scheme="dark"] { color-scheme: dark; }
  html[data-scheme="light"] { color-scheme: light; }
  body { margin: 0; min-block-size: 100vh; display: grid; place-items: center; font: 14px/1.45 var(--imp-font-sans, ui-monospace, monospace); background: var(--imp-bg, #21252b); color: var(--imp-fg, #f1f3f8); padding: 16px; box-sizing: border-box; }
  .card { inline-size: min(400px, 100%); padding: 20px; border-radius: var(--imp-radius-lg, 4px); background: var(--imp-surface-1, #282c34); border: 1px solid var(--imp-border, #424854); box-sizing: border-box; }
  h1 { margin: 0 0 6px; font-size: 17px; overflow-wrap: anywhere; }
  p { margin: 0 0 12px; font-size: 13px; color: var(--imp-fg-muted, #5c5c66); line-height: 1.45; }
  .origin { display: block; margin-block-end: 12px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); background: var(--imp-surface-2, rgba(0,0,0,0.04)); border: 1px solid var(--imp-border, #424854); font-family: var(--imp-font-mono, ui-monospace, monospace); font-size: 12px; color: var(--imp-fg, #f1f3f8); overflow-wrap: anywhere; }
  .hint { margin-block-start: 12px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); background: var(--imp-surface-2, rgba(0,0,0,0.04)); font-size: 12px; color: var(--imp-fg-muted, #5c5c66); line-height: 1.45; }
  label { display: block; margin-block-end: 4px; font-size: 12px; color: var(--imp-fg-muted, #5c5c66); }
  code { font-family: var(--imp-font-mono, ui-monospace, monospace); font-size: 11.5px; color: var(--imp-fg, #f1f3f8); }
  input { inline-size: 100%; box-sizing: border-box; min-block-size: 44px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); border: 1px solid var(--imp-border, #424854); background: var(--imp-bg, #21252b); color: var(--imp-fg, #f1f3f8); margin-block-end: 12px; font: inherit; }
  #pair-code { font-family: var(--imp-font-mono, ui-monospace, monospace); letter-spacing: 0.08em; }
  button, .btn-link { display: inline-flex; align-items: center; justify-content: center; inline-size: 100%; box-sizing: border-box; min-block-size: 44px; padding: 8px 12px; border-radius: var(--imp-radius-sm, 6px); font: inherit; font-weight: 600; text-decoration: none; cursor: pointer; }
  button[type="submit"] { border: 0; background: var(--imp-accent, #1e62d0); color: var(--imp-accent-fg, #ffffff); }
  button:disabled { opacity: 0.6; cursor: wait; }
  .btn-link { margin-block-start: 8px; border: 1px solid var(--imp-border, #424854); background: var(--imp-surface-2, rgba(0,0,0,0.04)); color: var(--imp-fg, #f1f3f8); }
  input:focus-visible, button:focus-visible, .btn-link:focus-visible { outline: 2px solid var(--imp-focus-ring, var(--imp-accent, #1e62d0)); outline-offset: 2px; }
  [hidden] { display: none; }
  #err { color: var(--imp-danger, #c62828); font-size: 12px; min-block-size: 16px; margin-block-start: 10px; }
</style></head>
<body data-base-path="__IMP_BASE_PATH__" data-instance-id="__IMP_INSTANCE_ID__" data-server-url="__IMP_SERVER_URL__" data-query-rejected="__IMP_QUERY_REJECTED__">
<form class="card" id="pair-form" novalidate>
<h1>Connect to __IMP_DISPLAY_NAME__</h1>
<p>Confirm this server origin before pairing your device.</p>
<code class="origin" id="pair-origin">__IMP_SERVER_URL__</code>
<p id="code-ready" hidden>One-time pairing code loaded from link. Ready to connect.</p>
<div id="code-wrap">
<label for="pair-code">Pairing code</label>
<input id="pair-code" type="text" placeholder="K7M4-P9Q2" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" maxlength="64" />
</div>
<label for="device-label">Device label</label>
<input id="device-label" type="text" maxlength="128" autocomplete="off" />
<button type="submit" id="connect-btn">Connect This Browser</button>
<a class="btn-link" id="open-app" rel="noreferrer" hidden>Open in Impromptu App</a>
<div id="err" role="alert" aria-live="polite">__IMP_INITIAL_ERR__</div>
<div class="hint">iOS PWA: tap Share &rarr; Add to Home Screen before connecting, then enter the 8-character <code>imp pair</code> code on first launch (iOS isolates Home Screen storage from Safari).</div>
</form>
<script nonce="__IMP_NONCE__">
(function(){
  var body = document.body;
  var base = body.getAttribute('data-base-path') || '';
  var iid = body.getAttribute('data-instance-id') || '';
  var serverUrl = body.getAttribute('data-server-url') || (location.origin + base);
  var originEl = document.getElementById('pair-origin');
  if (originEl && !originEl.textContent) originEl.textContent = serverUrl;
  var queryRejected = body.getAttribute('data-query-rejected') === '1';
  var rawHash = location.hash || '';
  var rawSearch = location.search || '';
  try { history.replaceState(null, '', base + '/pair'); } catch (e) {}

  function detectDevice() {
    var ua = navigator.userAgent || '';
    var standalone = !!(navigator.standalone || (window.matchMedia && window.matchMedia('(display-mode: standalone)').matches));
    if (/iPhone/i.test(ua)) return standalone ? ['iPhone Home Screen', 'ios_pwa'] : [/Safari/i.test(ua) && !/CriOS|FxiOS/i.test(ua) ? 'iPhone Safari' : 'iPhone Browser', 'ios_web'];
    if (/iPad/i.test(ua)) return standalone ? ['iPad Home Screen', 'ios_pwa'] : [/Safari/i.test(ua) && !/CriOS|FxiOS/i.test(ua) ? 'iPad Safari' : 'iPad Browser', 'ios_web'];
    if (/Android/i.test(ua)) return standalone ? ['Android PWA', 'android_pwa'] : [/Chrome/i.test(ua) ? 'Android Chrome' : 'Android Browser', 'android_web'];
    if (/Macintosh|Mac OS X/i.test(ua)) return ['Mac Browser', 'macos_web'];
    if (/Windows/i.test(ua)) return ['Windows Browser', 'windows_web'];
    if (/Linux/i.test(ua)) return ['Linux Browser', 'linux_web'];
    return ['Web Browser', 'web'];
  }

  var det = detectDevice();
  var labelEl = document.getElementById('device-label');
  var codeEl = document.getElementById('pair-code');
  var codeWrap = document.getElementById('code-wrap');
  var readyEl = document.getElementById('code-ready');
  var appLink = document.getElementById('open-app');
  var btn = document.getElementById('connect-btn');
  var errEl = document.getElementById('err');
  labelEl.value = det[0];

  var pendingCode = '';
  function validCode(c) {
    return /^[A-Za-z0-9_-]{22}$/.test(c) || /^[0-9A-Za-z]{8}$/.test(c.replace(/[-\s]/g, ''));
  }
  function activeCode() {
    return pendingCode || codeEl.value.trim();
  }
  function syncAppLink() {
    var c = activeCode();
    if (validCode(c)) {
      var uri = 'impromptu://pair?v=1&url=' + encodeURIComponent(serverUrl) + '&code=' + encodeURIComponent(c);
      if (iid) uri += '&iid=' + encodeURIComponent(iid);
      appLink.setAttribute('href', uri);
      appLink.hidden = false;
    } else {
      appLink.removeAttribute('href');
      appLink.hidden = true;
    }
  }

  if (queryRejected || /(?:^|[?&])(?:code|token)(?:=|$)/i.test(rawSearch)) {
    errEl.textContent = 'Pairing codes in the URL query string are rejected. Run imp pair for a fresh code.';
    codeWrap.hidden = false;
  } else if (rawHash.indexOf('#code=') === 0) {
    var cand = rawHash.slice(6);
    if (validCode(cand)) {
      pendingCode = cand;
      readyEl.hidden = false;
      codeWrap.hidden = true;
    } else {
      errEl.textContent = 'Invalid pairing link fragment. Enter a fresh 8-character code from imp pair.';
    }
  }
  rawHash = '';
  rawSearch = '';
  syncAppLink();

  codeEl.addEventListener('input', function(e) {
    if (e && e.isComposing) return;
    pendingCode = '';
    var v = codeEl.value;
    if (/^[0-9A-Za-z -]*$/.test(v) && v.replace(/[-\s]/g, '').length <= 8 && v.length <= 10) {
      var compact = v.replace(/[-\s]/g, '').toUpperCase();
      codeEl.value = compact.length > 4 ? compact.slice(0, 4) + '-' + compact.slice(4) : compact;
    }
    syncAppLink();
  });

  document.getElementById('pair-form').addEventListener('submit', async function(e) {
    e.preventDefault();
    errEl.textContent = '';
    var code = activeCode();
    if (!code) {
      errEl.textContent = 'Enter the 8-character pairing code from imp pair.';
      codeWrap.hidden = false;
      codeEl.focus();
      return;
    }
    btn.disabled = true;
    btn.textContent = 'Connecting...';
    try {
      var r = await fetch('__IMP_BASE_PATH__/api/auth/pair/web', {
        method: 'POST',
        credentials: 'same-origin',
        cache: 'no-store',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          code: code,
          device_label: labelEl.value.trim() || det[0],
          platform: det[1]
        })
      });
      if (r.ok) {
        pendingCode = '';
        codeEl.value = '';
        location.replace('__IMP_BASE_PATH__/');
        return;
      }
      var msg = 'Pairing failed. Run imp pair for a fresh code.';
      try {
        var data = await r.json();
        if (data && typeof data.error === 'string' && data.error) msg = data.error;
      } catch (je) {}
      errEl.textContent = msg;
      if (pendingCode && r.status !== 429 && r.status < 500) {
        pendingCode = '';
        readyEl.hidden = true;
        codeWrap.hidden = false;
        syncAppLink();
      }
    } catch (ne) {
      errEl.textContent = 'Could not reach server. Check your connection and try again.';
    } finally {
      btn.disabled = false;
      btn.textContent = 'Connect This Browser';
    }
  });
})();
</script></body></html>"##;

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn has_forbidden_pair_query_param(query: Option<&str>) -> bool {
    let Some(q) = query else {
        return false;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        let mut cur = key.to_string();
        for _ in 0..=MAX_PERCENT_DECODE_ROUNDS {
            if cur.eq_ignore_ascii_case("code") || cur.eq_ignore_ascii_case("token") {
                return true;
            }
            if !cur.contains('%') {
                break;
            }
            match percent_decode_strict(&cur) {
                Some(next) => cur = next,
                None => return true,
            }
        }
        if cur.contains('%') {
            return true;
        }
    }
    false
}

fn build_pair_csp(nonce: &CspNonce) -> String {
    format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; \
img-src 'self'; manifest-src 'self'; connect-src 'self'; base-uri 'none'; \
form-action 'self'; frame-ancestors 'none'; object-src 'none'"
    )
}

pub(crate) fn routes(state: AppState) -> Router {
    Router::new()
        .route("/pair", get(handle_get_pair))
        .route("/api/auth/pair/web", post(handle_post_pair_web))
        .route("/api/auth/remote-access", get(handle_get_remote_access))
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES))
}

async fn handle_get_pair(
    State(state): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    if let Err(err) = require_device_store(&state) {
        let mut resp = err.into_response();
        resp.headers_mut()
            .insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        return resp;
    }
    let query_rejected = has_forbidden_pair_query_param(uri.query());
    let nonce = match CspNonce::generate() {
        Ok(n) => n,
        Err(_) => {
            return ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "failed to generate CSP nonce".into())
                .into_response();
        }
    };
    let csp = build_pair_csp(&nonce);
    let Ok(csp_hv) = HeaderValue::from_str(&csp) else {
        return ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "invalid CSP header".into())
            .into_response();
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let req_url = resolve_request_origin_with(&headers, is_trusted)
        .ok()
        .map(|origin| format!("{origin}{}", state.cfg.base_path));
    let server_url = req_url
        .as_deref()
        .or(state.cfg.public_url.as_deref())
        .unwrap_or("");
    let display_name = state.cfg.instance_name.as_deref().unwrap_or("Impromptu");
    let logo_v = crate::logo::resolve_server_logo_colors(&state.cfg).cache_key();
    let overlay = UiAssetOverlay::from_config(&state.cfg);
    let theme_css = read_theme_css(&overlay);
    let nonce_str = nonce.to_string();
    let initial_err = if query_rejected {
        "Pairing codes in the URL query string are rejected. Run imp pair for a fresh code."
    } else {
        ""
    };
    let html = PAIR_HTML
        .replace("__IMP_NONCE__", &nonce_str)
        .replace("__IMP_BASE_PATH__", &state.cfg.base_path)
        .replace("__IMP_LOGO_V__", &logo_v)
        .replace("__IMP_INSTANCE_ID__", &escape_html(&state.instance_id))
        .replace("__IMP_QUERY_REJECTED__", if query_rejected { "1" } else { "0" })
        .replace("__IMP_INITIAL_ERR__", initial_err)
        .replacen("/*__IMP_THEME_CSS__*/", &theme_css.replace("</", "<\\/"), 1)
        .replace("__IMP_SERVER_URL__", &escape_html(server_url))
        .replace("__IMP_DISPLAY_NAME__", &escape_html(display_name));
    let status = if query_rejected { StatusCode::BAD_REQUEST } else { StatusCode::OK };
    let mut resp = (status, html).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CONTENT_SECURITY_POLICY, csp_hv);
    resp
}

fn verify_pair_web_csrf_and_media(
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
) -> Result<(), ApiErr> {
    for raw in headers.get_all("sec-fetch-site") {
        let Ok(val) = raw.to_str() else {
            return Err(ApiErr(StatusCode::FORBIDDEN, "forbidden cross-site pairing request".into()));
        };
        if val.trim().eq_ignore_ascii_case("cross-site") {
            return Err(ApiErr(StatusCode::FORBIDDEN, "forbidden cross-site pairing request".into()));
        }
    }
    let Some(raw_origin) = parse_single_origin_header(headers).ok().flatten() else {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "same-origin Origin header is required for web pairing".into(),
        ));
    };
    let norm_origin = validate_cors_origin(raw_origin)
        .ok()
        .filter(|o| o.starts_with("http://") || o.starts_with("https://"))
        .ok_or_else(|| ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into()))?;
    let origin_host = norm_origin
        .parse::<Uri>()
        .ok()
        .and_then(|u| authority_host(u.authority()?.as_str()))
        .ok_or_else(|| ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into()))?;
    let expected_origin = resolve_request_origin_with(headers, trusted_proxy)
        .map_err(|_| ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into()))?;
    if !is_allowed_origin_host(&origin_host, headers, allow_remote, trusted_proxy)
        || norm_origin != expected_origin
    {
        return Err(ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into()));
    }
    let is_json = single_header_str(headers, header::CONTENT_TYPE.as_str()).is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    });
    if !is_json {
        return Err(ApiErr(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json".into(),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct PairWebReq {
    code: String,
    #[serde(default)]
    device_label: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
}

async fn handle_post_pair_web(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    if let Err(e) = verify_pair_web_csrf_and_media(&headers, state.cfg.allow_remote, is_trusted) {
        return e.into_response();
    }
    let Ok(req) = serde_json::from_slice::<PairWebReq>(&body) else {
        return ApiErr::bad("invalid web pairing request JSON").into_response();
    };
    let peer_ip = connect_info.map(|Extension(ci)| ci.0.ip());
    let client_ip = client_ip_from_request(peer_ip, &headers, is_trusted, &state.cfg.trusted_proxies)
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let tailscale_login = extract_trusted_tailscale_login(&headers, is_trusted);
    let input = PairExchangeInput {
        code: req.code,
        device_label: req.device_label,
        platform: req.platform.or_else(|| Some("web".into())),
        app_version: req.app_version,
    };
    let out = match blocking(move || Ok(store.exchange_web_pairing(input, client_ip, tailscale_login)))
        .await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return e.into_http_response(),
        Err(e) => return e.into_response(),
    };
    let secure = should_set_device_cookie_secure(&headers, is_trusted, peer_ip);
    let cookie = device_cookie_header(
        &out.session_token,
        out.expires_in,
        secure,
        false,
        &state.cfg.base_path,
    );
    let mut resp = json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "device_id": out.device_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
        }),
    );
    resp.headers_mut()
        .insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    if has_named_cookie(&headers, SESSION_COOKIE_NAME) {
        let sess_sec = should_set_session_cookie_secure(&headers, is_trusted);
        let clear = session_cookie_header("", 0, sess_sec, true, &state.cfg.base_path);
        if let Ok(hv) = HeaderValue::from_str(&clear) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
    }
    resp
}

// ── Read-only Tailscale remote-access probe (`GET /api/auth/remote-access`) ─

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
        "Run `tailscale up` to sign in, then `imp setup tailscale`."
    } else {
        "Run `sudo tailscale up` to sign in, then `imp setup tailscale`."
    }
}

fn daemon_stopped_hint(timed_out: bool) -> Vec<String> {
    if timed_out {
        return vec![
            "Tailscale status probe timed out after 2 s. Check `tailscale status` and retry.".into(),
        ];
    }
    if cfg!(target_os = "macos") {
        vec!["Open Tailscale.app to start the daemon, then run `imp setup tailscale`.".into()]
    } else {
        vec![
            "Start tailscaled (`sudo systemctl enable --now tailscaled`), then run `imp setup tailscale`."
                .into(),
        ]
    }
}

fn not_installed_hints() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec![
            "Install Tailscale from https://tailscale.com/download/mac (and enable the CLI), then run `imp setup tailscale`."
                .into(),
        ]
    } else {
        vec![
            "Install Tailscale from https://tailscale.com/download/linux, then run `imp setup tailscale`."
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
    let tailnet_name =
        clean_tailnet_name(parsed.current_tailnet.as_ref().and_then(|t| t.name.as_deref()));
    let with_meta = |state, hints| {
        let mut st = make_status(opts, state, hints);
        st.dns_name = dns_name.clone();
        st.tailnet_name = tailnet_name.clone();
        StatusCheck::Done(st)
    };
    match parsed.backend_state.as_deref().map(str::trim) {
        Some("Running") => {
            let expiry = parsed.self_node.as_ref().and_then(|s| s.key_expiry.as_deref());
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
                "Approve this machine at https://login.tailscale.com/admin/machines, then run `imp setup tailscale`."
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

pub(crate) fn classify_running_with_serve(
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
    let tailnet_name =
        clean_tailnet_name(status.current_tailnet.as_ref().and_then(|t| t.name.as_deref()));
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
            h.push("`[ui].allow_funnel = true` limits Funnel ingress to `[ui].funnel_allow_paths`.".into());
        } else {
            h.push("Impromptu currently rejects all Funnel requests with HTTP 403 (`[ui].allow_funnel = false`).".into());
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
                    "Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.".into(),
                    format!("Check certificate readiness with `tailscale cert {host}` or `imp setup tailscale --status`."),
                ],
            )
        } else {
            (
                RemoteAccessState::Active,
                vec![
                    "Pair a phone with `imp pair`, or stop serving with `imp setup tailscale --off`."
                        .into(),
                ],
            )
        }
    } else {
        let mut h = vec![format!(
            "Run `imp setup tailscale --port {}` to publish over private Tailscale HTTPS.",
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

    if matches!(state, RemoteAccessState::Active | RemoteAccessState::CertPending | RemoteAccessState::FunnelWarning) {
        if !opts.auth_configured {
            hints.push("Enable `[ui].device_auth = true` (or run `imp setup tailscale`) before sharing on a tailnet.".into());
        }
        if !opts.trusted_proxies_configured {
            hints.push("Add `127.0.0.1/32` and `::1/128` to `[ui].trusted_proxies` (or re-run `imp setup tailscale`).".into());
        }
        if let (Some(ref live), Some(ref configured)) = (&https_url, &opts.public_url) {
            if live != configured {
                hints.push("`[ui].public_url` differs from the active Tailscale HTTPS URL; re-run `imp setup tailscale`.".into());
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

enum ProbeCmdErr {
    NotInstalled,
    TimedOut,
    Failed,
}

async fn run_tailscale_json(
    bin: &Path,
    args: &[&str],
    budget: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, ProbeCmdErr> {
    if budget.is_zero() {
        return Err(ProbeCmdErr::TimedOut);
    }
    let mut cmd = Command::new(bin);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.args(args);
    match run_command_pgid(cmd, None, budget, cancel).await {
        Ok(CommandRunOutcome::Exited { code: 0, stdout, .. })
            if stdout.len() <= MAX_PROBE_OUTPUT_BYTES =>
        {
            Ok(stdout)
        }
        Ok(CommandRunOutcome::TimedOut) => Err(ProbeCmdErr::TimedOut),
        Ok(_) => Err(ProbeCmdErr::Failed),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(ProbeCmdErr::NotInstalled),
        Err(_) => Err(ProbeCmdErr::Failed),
    }
}

/// Executes a bounded (`<= 2 s`), read-only `tailscale {status,serve status} --json` probe with
/// scrubbed child environment and zero host mutation.
pub async fn probe_remote_access(
    opts: &RemoteAccessProbeOptions,
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    let bin = opts
        .tailscale_bin
        .as_deref()
        .unwrap_or_else(|| Path::new("tailscale"));
    let cap = opts.timeout.min(MAX_REMOTE_ACCESS_PROBE_TIMEOUT);
    let deadline = tokio::time::Instant::now() + cap;
    let status_bytes = match run_tailscale_json(bin, &["status", "--json"], cap, cancel).await {
        Ok(b) => b,
        Err(ProbeCmdErr::NotInstalled) => {
            return make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints());
        }
        Err(ProbeCmdErr::TimedOut) => {
            return make_status(opts, RemoteAccessState::DaemonStopped, daemon_stopped_hint(true));
        }
        Err(ProbeCmdErr::Failed) => {
            return make_status(opts, RemoteAccessState::DaemonStopped, daemon_stopped_hint(false));
        }
    };
    let now_ms = epoch_now_ms();
    if let StatusCheck::Done(early) = classify_status_only(opts, &status_bytes, now_ms) {
        return early;
    }
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let serve_bytes =
        match run_tailscale_json(bin, &["serve", "status", "--json"], remaining, cancel).await {
            Ok(b) => b,
            Err(ProbeCmdErr::NotInstalled) => {
                return make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints());
            }
            Err(ProbeCmdErr::TimedOut) => {
                return make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    daemon_stopped_hint(true),
                );
            }
            Err(ProbeCmdErr::Failed) => {
                return make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    daemon_stopped_hint(false),
                );
            }
        };
    classify_running_with_serve(opts, &status_bytes, &serve_bytes, now_ms)
}

async fn handle_get_remote_access(
    State(state): State<AppState>,
    auth_ctx: Option<Extension<AuthContext>>,
    headers: HeaderMap,
) -> Response {
    let auth_required = is_auth_required(&state);
    if auth_required && auth_ctx.is_none() {
        let mut resp = ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
        resp.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return resp;
    }
    if let Some(Extension(AuthContext::Device(ref dev))) = auth_ctx {
        if !dev.has_scope(DeviceScope::Owner) {
            return ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: owner scope required to inspect remote access".into(),
            )
            .into_response();
        }
    }
    if is_settings_request_tainted(&state, &headers) {
        return ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted or tainted request cannot inspect remote access".into(),
        )
        .into_response();
    }
    let caller = match resolve_http_caller(&headers) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if !is_direct_human_caller(&caller, &headers) {
        return ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: only direct human callers may inspect remote access".into(),
        )
        .into_response();
    }
    let act = state.active.borrow().clone();
    if let Err(e) = crate::api::require_ui_roster_admin(&state.cfg, &act.store, false, &caller) {
        return ApiErr(StatusCode::FORBIDDEN, e.1).into_response();
    }

    let trusted_proxies_configured = state.cfg.trusted_proxies.iter().any(|cidr| {
        cidr.contains(IpAddr::V4(Ipv4Addr::LOCALHOST))
            || cidr.contains(IpAddr::V6(Ipv6Addr::LOCALHOST))
    });
    let opts = RemoteAccessProbeOptions {
        tailscale_bin: state.cfg.tailscale_bin.clone(),
        listen_port: if state.listen_port > 0 {
            state.listen_port
        } else if state.cfg.port > 0 {
            state.cfg.port
        } else {
            DEFAULT_UI_PORT
        },
        base_path: state.cfg.base_path.clone(),
        public_url: state.cfg.public_url.clone(),
        device_auth: state.cfg.device_auth,
        auth_configured: auth_required,
        trusted_proxies_configured,
        allow_funnel: state.cfg.allow_funnel,
        funnel_allow_paths: state.cfg.funnel_allow_paths.clone(),
        timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
    };
    let status = probe_remote_access(&opts, Some(&state.stop)).await;
    let mut resp = json_ok(StatusCode::OK, status);
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    h.insert(header::VARY, HeaderValue::from_static("Cookie, Authorization"));
    resp
}

// ── Zero-dep ISO/IEC 18004 QR encoder (byte mode, ECC-M, versions 1-16) ─────

/// Encoded ISO/IEC 18004 QR symbol (`modules` holds row-major `0` = light, `1` = dark).
#[derive(Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    pub mask: u8,
    pub modules: Vec<u8>,
}

impl fmt::Debug for QrMatrix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrMatrix")
            .field("version", &self.version)
            .field("size", &self.size)
            .field("mask", &self.mask)
            .finish_non_exhaustive()
    }
}

impl QrMatrix {
    /// Returns `true` when module `(x, y)` is dark (`false` outside bounds).
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x] != 0
    }
}

const QR_M_EC_PER_BLOCK: [usize; 16] =
    [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28];
const QR_M_NUM_BLOCKS: [usize; 16] = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10];
const QR_TOTAL_CODEWORDS: [usize; 16] =
    [26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733];

fn qr_gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u16 = 0;
    let x16 = u16::from(x);
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11d);
        z ^= u16::from((y >> i) & 1) * x16;
    }
    z as u8
}

fn qr_rs_divisor(degree: usize) -> Vec<u8> {
    let mut res = vec![0u8; degree];
    res[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            res[j] = qr_gf_mul(res[j], root);
            if j + 1 < degree {
                res[j] ^= res[j + 1];
            }
        }
        root = qr_gf_mul(root, 2);
    }
    res
}

fn qr_rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let deg = divisor.len();
    let mut res = vec![0u8; deg];
    for &byte in data {
        let factor = byte ^ res[0];
        res.copy_within(1.., 0);
        res[deg - 1] = 0;
        for (r, &d) in res.iter_mut().zip(divisor) {
            *r ^= qr_gf_mul(d, factor);
        }
    }
    res
}

fn qr_alignment_positions(version: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let num_align = version / 7 + 2;
    let size = version * 4 + 17;
    let step = (size - 13).div_ceil(2 * num_align - 2) * 2;
    let mut out = vec![6];
    let mut pos = size - 7;
    while out.len() < num_align {
        out.insert(1, pos);
        pos -= step;
    }
    out
}

fn qr_mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (x / 3 + y / 2).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn qr_draw_format_bits(modules: &mut [u8], is_func: &mut [bool], size: usize, mask: u8) {
    // ECC-M format indicator is 0b00, so data = (0 << 3) | mask.
    let mut rem = u32::from(mask);
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((u32::from(mask) << 10) | rem) ^ 0x5412;
    let mut set = |x: usize, y: usize, bit: u32| {
        let idx = y * size + x;
        modules[idx] = (bit & 1) as u8;
        is_func[idx] = true;
    };
    for i in 0..=5 {
        set(8, i, bits >> i);
    }
    set(8, 7, bits >> 6);
    set(8, 8, bits >> 7);
    set(7, 8, bits >> 8);
    for i in 9..15 {
        set(14 - i, 8, bits >> i);
    }
    for i in 0..8 {
        set(size - 1 - i, 8, bits >> i);
    }
    for i in 8..15 {
        set(8, size - 15 + i, bits >> i);
    }
    set(8, size - 8, 1);
}

fn qr_finder_penalty_count(hist: &[usize; 7]) -> usize {
    let n = hist[1];
    let core = n > 0 && hist[2] == n && hist[3] == n * 3 && hist[4] == n && hist[5] == n;
    if !core {
        return 0;
    }
    usize::from(hist[0] >= n * 4 && hist[6] >= n) + usize::from(hist[6] >= n * 4 && hist[0] >= n)
}

fn qr_push_hist(hist: &mut [usize; 7], mut run: usize, size: usize) {
    if hist[0] == 0 {
        run += size;
    }
    hist.copy_within(0..6, 1);
    hist[0] = run;
}

fn qr_penalty(modules: &[u8], size: usize) -> usize {
    let mut score = 0usize;
    for vertical in [false, true] {
        for a in 0..size {
            let mut run_color = 0u8;
            let mut run_len = 0usize;
            let mut hist = [0usize; 7];
            for b in 0..size {
                let c = modules[if vertical { b * size + a } else { a * size + b }];
                if c == run_color {
                    run_len += 1;
                    if run_len == 5 {
                        score += 3;
                    } else if run_len > 5 {
                        score += 1;
                    }
                } else {
                    qr_push_hist(&mut hist, run_len, size);
                    if run_color == 0 {
                        score += qr_finder_penalty_count(&hist) * 40;
                    }
                    run_color = c;
                    run_len = 1;
                }
            }
            if run_color == 1 {
                qr_push_hist(&mut hist, run_len, size);
                run_len = 0;
            }
            qr_push_hist(&mut hist, run_len + size, size);
            score += qr_finder_penalty_count(&hist) * 40;
        }
    }
    let mut dark = 0usize;
    for y in 0..size {
        for x in 0..size {
            let c = modules[y * size + x];
            dark += usize::from(c);
            if x + 1 < size
                && y + 1 < size
                && c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }
    let total = size * size;
    let diff = (dark * 20).abs_diff(total * 10);
    let k = diff.div_ceil(total).saturating_sub(1);
    score + k * 10
}

fn qr_draw_function_patterns(version: usize, size: usize) -> (Vec<u8>, Vec<bool>) {
    let mut modules = vec![0u8; size * size];
    let mut is_func = vec![false; size * size];
    let set_func = |m: &mut [u8], f: &mut [bool], x: usize, y: usize, dark: bool| {
        let idx = y * size + x;
        m[idx] = u8::from(dark);
        f[idx] = true;
    };
    for i in 0..size {
        set_func(&mut modules, &mut is_func, 6, i, i & 1 == 0);
        set_func(&mut modules, &mut is_func, i, 6, i & 1 == 0);
    }
    let s_i = size as isize;
    for (cx, cy) in [(3isize, 3isize), (s_i - 4, 3), (3, s_i - 4)] {
        for dy in -4..=4isize {
            for dx in -4..=4isize {
                let (x, y) = (cx + dx, cy + dy);
                if x >= 0 && x < s_i && y >= 0 && y < s_i {
                    let dist = dx.abs().max(dy.abs());
                    set_func(&mut modules, &mut is_func, x as usize, y as usize, dist != 2 && dist != 4);
                }
            }
        }
    }
    let align = qr_alignment_positions(version);
    for (i, &cx) in align.iter().enumerate() {
        for (j, &cy) in align.iter().enumerate() {
            if (i == 0 && (j == 0 || j + 1 == align.len()))
                || (i + 1 == align.len() && j == 0)
            {
                continue;
            }
            for dy in -2..=2isize {
                for dx in -2..=2isize {
                    set_func(
                        &mut modules,
                        &mut is_func,
                        (cx as isize + dx) as usize,
                        (cy as isize + dy) as usize,
                        dx.abs().max(dy.abs()) != 1,
                    );
                }
            }
        }
    }
    qr_draw_format_bits(&mut modules, &mut is_func, size, 0);
    if version >= 7 {
        let mut rem = version as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let v_bits = ((version as u32) << 12) | rem;
        for i in 0..18 {
            let dark = (v_bits >> i) & 1 == 1;
            let (a, b) = (size - 11 + (i % 3), i / 3);
            set_func(&mut modules, &mut is_func, a, b, dark);
            set_func(&mut modules, &mut is_func, b, a, dark);
        }
    }
    (modules, is_func)
}

/// Encodes UTF-8 `text` as an ISO/IEC 18004 byte-mode ECC-M QR matrix (versions 1-16, up to
/// [`QR_MAX_BYTES`] bytes). Matches `plugins/workbench/ui/settings.ts` `encodeQrMatrix` 1:1 and
/// never echoes `text` in error messages.
pub fn encode_qr(text: &str) -> Result<QrMatrix, String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Err("QR payload must not be empty".into());
    }
    let mut chosen = None;
    for v in 1..=QR_TOTAL_CODEWORDS.len() {
        let cap = QR_TOTAL_CODEWORDS[v - 1] - QR_M_EC_PER_BLOCK[v - 1] * QR_M_NUM_BLOCKS[v - 1];
        let count_bits = if v <= 9 { 8 } else { 16 };
        if 4 + count_bits + bytes.len() * 8 <= cap * 8 {
            chosen = Some((v, cap));
            break;
        }
    }
    let Some((version, data_codewords)) = chosen else {
        return Err(format!(
            "QR payload ({} bytes) exceeds maximum {QR_MAX_BYTES} bytes",
            bytes.len()
        ));
    };

    let cap_bits = data_codewords * 8;
    let mut bits = Vec::with_capacity(cap_bits);
    let append_bits = |out: &mut Vec<u8>, val: usize, len: usize| {
        for i in (0..len).rev() {
            out.push(((val >> i) & 1) as u8);
        }
    };
    append_bits(&mut bits, 0b0100, 4);
    append_bits(&mut bits, bytes.len(), if version <= 9 { 8 } else { 16 });
    for &b in bytes {
        append_bits(&mut bits, usize::from(b), 8);
    }
    let term = 4.min(cap_bits - bits.len());
    append_bits(&mut bits, 0, term);
    let align_pad = (8 - (bits.len() & 7)) & 7;
    append_bits(&mut bits, 0, align_pad);
    let mut pad = 0xecusize;
    while bits.len() < cap_bits {
        append_bits(&mut bits, pad, 8);
        pad ^= 0xec ^ 0x11;
    }

    let mut data = vec![0u8; data_codewords];
    for (i, &bit) in bits.iter().enumerate() {
        data[i >> 3] |= bit << (7 - (i & 7));
    }

    let ec_len = QR_M_EC_PER_BLOCK[version - 1];
    let num_blocks = QR_M_NUM_BLOCKS[version - 1];
    let short_len = data_codewords / num_blocks;
    let num_short = num_blocks - (data_codewords % num_blocks);
    let divisor = qr_rs_divisor(ec_len);
    let mut data_blocks = Vec::with_capacity(num_blocks);
    let mut ec_blocks = Vec::with_capacity(num_blocks);
    let mut offset = 0;
    for b in 0..num_blocks {
        let len = short_len + usize::from(b >= num_short);
        let slice = &data[offset..offset + len];
        offset += len;
        data_blocks.push(slice);
        ec_blocks.push(qr_rs_remainder(slice, &divisor));
    }
    let mut codewords = Vec::with_capacity(QR_TOTAL_CODEWORDS[version - 1]);
    for i in 0..=short_len {
        for blk in &data_blocks {
            if let Some(&cw) = blk.get(i) {
                codewords.push(cw);
            }
        }
    }
    for i in 0..ec_len {
        for blk in &ec_blocks {
            codewords.push(blk[i]);
        }
    }

    let size = version * 4 + 17;
    let (mut modules, mut is_func) = qr_draw_function_patterns(version, size);
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let r = right as usize;
        let upward = (r + 1) & 2 == 0;
        for vert in 0..size {
            let y = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let x = r - j;
                let idx = y * size + x;
                if is_func[idx] {
                    continue;
                }
                modules[idx] = if bit_idx < total_bits {
                    (codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1
                } else {
                    0
                };
                bit_idx += 1;
            }
        }
        right -= 2;
    }

    let toggle_mask = |m: &mut [u8], f: &[bool], mask: u8| {
        for y in 0..size {
            for x in 0..size {
                let idx = y * size + x;
                if !f[idx] && qr_mask_bit(mask, x, y) {
                    m[idx] ^= 1;
                }
            }
        }
    };
    let mut best_mask = 0u8;
    let mut best_score = usize::MAX;
    for mask in 0..8u8 {
        toggle_mask(&mut modules, &is_func, mask);
        qr_draw_format_bits(&mut modules, &mut is_func, size, mask);
        let score = qr_penalty(&modules, size);
        if score < best_score {
            best_score = score;
            best_mask = mask;
        }
        toggle_mask(&mut modules, &is_func, mask);
    }
    toggle_mask(&mut modules, &is_func, best_mask);
    qr_draw_format_bits(&mut modules, &mut is_func, size, best_mask);
    Ok(QrMatrix {
        version: version as u8,
        size,
        mask: best_mask,
        modules,
    })
}

/// Renders `qr` as compact ANSI-free Unicode half-blocks (`█`, `▀`, `▄`, ` `) with a symmetric
/// [`QR_QUIET_ZONE`]-module light border (light modules painted as foreground blocks, matching
/// standard dark-terminal QR polarity).
pub fn render_qr_terminal(qr: &QrMatrix) -> String {
    let total = qr.size + 2 * QR_QUIET_ZONE;
    let is_light = |x: usize, y: usize| -> bool {
        if y >= total || x >= total {
            return false;
        }
        if x < QR_QUIET_ZONE
            || y < QR_QUIET_ZONE
            || x >= QR_QUIET_ZONE + qr.size
            || y >= QR_QUIET_ZONE + qr.size
        {
            return true;
        }
        !qr.is_dark(x - QR_QUIET_ZONE, y - QR_QUIET_ZONE)
    };
    let rows = total.div_ceil(2);
    let mut out = String::with_capacity(rows * (total * 3 + 1));
    for r in 0..rows {
        let y = r * 2;
        for x in 0..total {
            let ch = match (is_light(x, y), is_light(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
    }
    out
}

// ── Offline `DeviceAuthStore` helpers (reusable by `imp pair`) ──────────────

/// Handle to a verified `0700` `auth_dir`, its persistent `instance_id`, and its `0600`
/// [`DeviceAuthStore`] for local CLI operations (`imp pair`).
#[derive(Debug)]
pub struct OfflineDeviceStore {
    pub auth_dir: PathBuf,
    pub instance_id: String,
    pub store: DeviceAuthStore,
}

/// Parameters for minting a single-use pairing offer via [`OfflineDeviceStore::start_pairing`].
#[derive(Debug, Clone)]
pub struct OfflinePairRequest {
    pub principal: String,
    pub scope: DeviceScope,
    pub label: Option<String>,
    pub ttl_secs: u64,
    pub base_url: Option<String>,
}

impl OfflineDeviceStore {
    /// Mints a new single-use pairing offer bound to this store's `instance_id`.
    pub fn start_pairing(&self, req: OfflinePairRequest) -> Result<PairStartOutput, DeviceAuthError> {
        self.store.start_pairing(PairStartInput {
            principal: req.principal,
            scope: req.scope,
            label: req.label,
            ttl_secs: req.ttl_secs,
            base_url: req.base_url,
            instance_id: self.instance_id.clone(),
        })
    }

    /// Lists scrubbed metadata for all paired devices (active and revoked).
    pub fn list_devices(&self) -> Result<Vec<DeviceSummary>, DeviceAuthError> {
        self.store.list_devices(None)
    }

    /// Revokes a single paired device by `device_id`.
    pub fn revoke_device(&self, device_id: &str) -> Result<RevokeOutcome, DeviceAuthError> {
        self.store.revoke_device(device_id)
    }

    /// Revokes every currently active paired device, returning the number newly revoked.
    pub fn revoke_all_devices(&self) -> Result<usize, DeviceAuthError> {
        self.store.revoke_all_devices()
    }
}

/// Opens (or initializes) the persistent `0700` `auth_dir`, `0600` `instance_id`, and `0600`
/// `devices.db` after verifying `auth_dir` sits outside every `store_paths` parent tree.
pub fn open_offline_device_store(
    auth_dir: Option<&Path>,
    store_paths: &[&Path],
) -> Result<OfflineDeviceStore, String> {
    let target = match auth_dir {
        Some(raw) => validate_auth_dir_path(raw)?,
        None => default_auth_dir(),
    };
    let (verified_dir, instance_id) = ensure_auth_dir_and_instance_id(&target, store_paths)?;
    let store = DeviceAuthStore::open(&verified_dir)?;
    Ok(OfflineDeviceStore {
        auth_dir: verified_dir,
        instance_id,
        store,
    })
}

/// Loads `[ui]` from `config_path` and opens its verified [`OfflineDeviceStore`].
pub fn open_offline_device_store_for_config(
    config_path: Option<&Path>,
    store_paths: &[&Path],
) -> Result<(OfflineDeviceStore, UiConfig), String> {
    let ui_cfg = UiConfig::load_from_path(config_path)?;
    let resolved_dir = ui_cfg.auth_dir.as_ref().map(|raw| {
        raw.to_str()
            .and_then(resolve_path)
            .unwrap_or_else(|| raw.clone())
    });
    let offline = open_offline_device_store(resolved_dir.as_deref(), store_paths)?;
    Ok((offline, ui_cfg))
}

/// Resolves the direct loopback base URL (`http://127.0.0.1:<port><base_path>`) for `imp pair --open`.
pub fn resolve_local_pairing_base_url(ui_cfg: &UiConfig) -> String {
    let port = ui_cfg.port.filter(|&p| p > 0).unwrap_or(DEFAULT_UI_PORT);
    let is_v6_loopback = ui_cfg
        .bind
        .as_deref()
        .map(|b| strip_brackets(b.trim()))
        .and_then(|b| b.parse::<Ipv6Addr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    let host = if is_v6_loopback { "[::1]" } else { "127.0.0.1" };
    format!("http://{host}:{port}{}", ui_cfg.base_path)
}

/// Resolves the preferred pairing base URL (`[ui].public_url`, falling back to local loopback).
pub fn resolve_pairing_base_url(ui_cfg: &UiConfig) -> Option<String> {
    ui_cfg
        .public_url
        .clone()
        .or_else(|| Some(resolve_local_pairing_base_url(ui_cfg)))
}

#[cfg(test)]
#[path = "tailscale_test.rs"]
mod tests;
