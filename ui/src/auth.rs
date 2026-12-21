//! Loopback/remote authentication middleware, CSRF origin guard, and `/api/auth/*` handlers.

use crate::server::{hdr, json_ok, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{uri::Authority, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use impromptu_core::config::{is_loopback_host, strip_brackets};
use serde::Deserialize;
use serde_json::json;

const AUTH_COOKIE_NAME: &str = "imp_ui_auth";

const LOGIN_HTML: &str = r##"<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="dark"><meta name="theme-color" content="#282c34">
<title>Impromptu Sign In</title>
<link rel="icon" href="/favicon.svg?v=__IMP_LOGO_V__" type="image/svg+xml" sizes="any">
<link rel="apple-touch-icon" href="/apple-touch-icon.png?v=__IMP_LOGO_V__" sizes="180x180">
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
  input { width: 100%; box-sizing: border-box; min-height: 36px; padding: 8px 10px; border-radius: var(--imp-radius-sm, 6px); border: 1px solid var(--imp-border, rgba(0,0,0,0.12)); background: var(--imp-bg, #fbfbfa); color: var(--imp-fg, #141416); margin-bottom: 10px; font: inherit; }
  button { width: 100%; min-height: 36px; padding: 8px 12px; border: 0; border-radius: var(--imp-radius-sm, 6px); background: var(--imp-accent, #1e62d0); color: var(--imp-accent-fg, #ffffff); font: inherit; font-weight: 600; cursor: pointer; }
  #err { color: var(--imp-danger, #c62828); font-size: 12px; min-height: 16px; margin-top: 8px; }
</style></head>
<body><form class="card" id="f"><h1>Impromptu UI Sign In</h1>
<p>Remote access requires your Impromptu UI access token.</p>
<div class="hint">Find your token in <code>[ui].auth_token</code> in <code>config.toml</code> or the <code>IMP_UI_TOKEN</code> server environment variable.</div>
<input id="tok" type="password" placeholder="Access token" aria-label="Access token" autocomplete="current-password" required autofocus />
<button type="submit">Sign In</button><div id="err" role="alert" aria-live="polite"></div></form>
<script>
document.getElementById('f').onsubmit = async (e) => {
  e.preventDefault();
  const err = document.getElementById('err');
  err.textContent = '';
  const r = await fetch('/api/auth/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ token: document.getElementById('tok').value })
  });
  if (r.ok) { location.replace('/'); return; }
  err.textContent = 'Invalid access token. Verify [ui].auth_token in config.toml or IMP_UI_TOKEN.';
};
</script></body></html>"##;

pub(crate) fn authority_host(s: &str) -> Option<String> {
    let auth = s.trim().parse::<Authority>().ok()?;
    let h = strip_brackets(auth.host());
    (!h.is_empty()).then(|| h.to_string())
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = hdr(headers, header::AUTHORIZATION.as_str())?;
    let (scheme, rest) = raw.trim().split_once(char::is_whitespace)?;
    scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim()).filter(|s| !s.is_empty())
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<&str> {
    let raw = hdr(headers, header::COOKIE.as_str())?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == AUTH_COOKIE_NAME {
                let tok = v.trim();
                if !tok.is_empty() {
                    return Some(tok);
                }
            }
        }
    }
    None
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

pub(crate) fn auth_cookie_header(token: &str, secure: bool, clear: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    if clear {
        format!("{AUTH_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{sec}")
    } else {
        format!("{AUTH_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/{sec}")
    }
}

pub(crate) fn is_request_authenticated(headers: &HeaderMap, expected: &str) -> bool {
    let eb = expected.as_bytes();
    extract_bearer_token(headers).is_some_and(|t| ct_eq(t.as_bytes(), eb))
        || extract_cookie_token(headers).is_some_and(|t| ct_eq(t.as_bytes(), eb))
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
    LOGIN_HTML
        .replace("__IMP_LOGO_V__", &logo_v)
        .replacen("/*__IMP_THEME_CSS__*/", &theme_css.replace("</", "<\\/"), 1)
}

fn is_public_auth_exempt_path(path: &str) -> bool {
    matches!(
        path,
        "/healthz"
            | "/readyz"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/status"
            | "/widget_frame"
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

pub(crate) async fn auth_middleware(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let Some(expected) = s.cfg.auth_token.as_deref() else {
        return next.run(req).await;
    };
    let path = req.uri().path();
    if is_public_auth_exempt_path(path) {
        return next.run(req).await;
    }
    if crate::api_ui_drive::is_turn_authed_drive_request(req.method(), path) {
        return next.run(req).await;
    }
    if matches!(path, "/" | "/index.html" | "/guardrails") {
        if matches!(path, "/" | "/index.html") {
            if let Some(qtok) = extract_query_token(req.uri().query()) {
                if ct_eq(qtok.as_bytes(), expected.as_bytes()) {
                    let cookie = auth_cookie_header(expected, is_https_request(req.headers()), false);
                    let mut resp = (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response();
                    if let Ok(v) = HeaderValue::from_str(&cookie) {
                        resp.headers_mut().insert(header::SET_COOKIE, v);
                    }
                    return resp;
                }
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    login_html(&s.cfg),
                )
                    .into_response();
            }
        }
        if is_request_authenticated(req.headers(), expected) {
            return next.run(req).await;
        }
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            login_html(&s.cfg),
        )
            .into_response();
    }
    if is_request_authenticated(req.headers(), expected) {
        return next.run(req).await;
    }
    let mut resp = ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    resp.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    resp
}

pub(crate) async fn csrf_origin_middleware(
    State(s): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if matches!(req.method(), &Method::POST | &Method::DELETE | &Method::PUT | &Method::PATCH) {
        if let Some(origin) = hdr(req.headers(), header::ORIGIN.as_str()) {
            let uri = origin.trim().parse::<Uri>().ok();
            let http = |u: &Uri| {
                matches!(u.scheme_str(), Some(x) if x.eq_ignore_ascii_case("http") || x.eq_ignore_ascii_case("https"))
            };
            let oh = uri.filter(http).and_then(|u| authority_host(u.authority()?.as_str()));
            let ok = oh.as_deref().is_some_and(|oh| {
                let eq = |r: &str| authority_host(r).is_some_and(|h| oh.eq_ignore_ascii_case(&h));
                let rmt = hdr(req.headers(), header::HOST.as_str()).is_some_and(eq)
                    || hdr(req.headers(), "x-forwarded-host").is_some_and(|h| h.split(',').any(eq));
                is_loopback_host(oh) || (s.cfg.allow_remote && rmt)
            });
            if !ok {
                return ApiErr(StatusCode::FORBIDDEN, "forbidden cross-origin request".into())
                    .into_response();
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
    let expected = state.cfg.auth_token.as_deref();
    let authenticated = match expected {
        None => true,
        Some(tok) => is_request_authenticated(&headers, tok),
    };
    Ok(json_ok(
        StatusCode::OK,
        json!({ "auth_required": expected.is_some(), "authenticated": authenticated }),
    ))
}

pub(crate) async fn handle_post_auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let Some(expected) = state.cfg.auth_token.as_deref() else {
        return Ok(json_ok(StatusCode::OK, json!({ "ok": true, "auth_required": false })));
    };
    let supplied = extract_bearer_token(&headers).map(str::to_string).or_else(|| {
        serde_json::from_slice::<AuthLoginReq>(&body)
            .ok()
            .map(|r| r.token.trim().to_string())
            .filter(|t| !t.is_empty())
    });
    if !supplied.as_deref().is_some_and(|t| ct_eq(t.as_bytes(), expected.as_bytes())) {
        return Err(ApiErr(StatusCode::UNAUTHORIZED, "invalid auth token".into()));
    }
    let cookie = auth_cookie_header(expected, is_https_request(&headers), false);
    let mut resp = json_ok(StatusCode::OK, json!({ "ok": true, "authenticated": true }));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

pub(crate) async fn handle_post_auth_logout(headers: HeaderMap) -> Result<Response, ApiErr> {
    let cookie = auth_cookie_header("", is_https_request(&headers), true);
    let mut resp = json_ok(StatusCode::OK, json!({ "ok": true }));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_cookie_header_uses_samesite_lax_and_preserves_security_attrs() {
        let http_cookie = auth_cookie_header("tok-1", false, false);
        assert!(http_cookie.contains("imp_ui_auth=tok-1"));
        assert!(http_cookie.contains("HttpOnly"));
        assert!(http_cookie.contains("SameSite=Lax"), "got: {http_cookie}");
        assert!(!http_cookie.contains("SameSite=Strict"), "got: {http_cookie}");
        assert!(http_cookie.contains("Path=/"));
        assert!(!http_cookie.contains("; Secure"));

        let https_cookie = auth_cookie_header("tok-1", true, false);
        assert!(https_cookie.contains("SameSite=Lax"));
        assert!(https_cookie.contains("; Secure"));

        let cleared = auth_cookie_header("", true, true);
        assert!(cleared.contains("imp_ui_auth=;"));
        assert!(cleared.contains("SameSite=Lax"));
        assert!(cleared.contains("Max-Age=0"));
        assert!(cleared.contains("; Secure"));
    }
}
