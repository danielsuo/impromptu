//! Capability-scoped `/api/frame` + `/api/frame/{cap}` document endpoint for `<imp-frame>`
//! (`ui/SPEC.md` §7.2.6): `blob:`-free HTTP-header CSP (`'imp'` & `'mcp-apps'` SEP-1865 profiles),
//! CORS immutable `/assets/<sha16>/ui/*` importmap (omitting direct-network transports), and
//! nonced private `MessageChannel` bootstrap.

use crate::asset_pack::{
    fill_os_csprng, is_sha16, load_asset_manifest_for_overlay, AssetManifest, CspNonce,
    UiAssetOverlay,
};
use crate::auth::{is_https_request, TrustedProxy};
use crate::server::{blocking, hdr, json_ok, ApiErr, AppState};
use crate::settings::strip_base_path;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::is_valid_plugin_ident;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_FRAME_SOURCE_BYTES: usize = 256 * 1024;
const MAX_FRAME_MINT_BODY_BYTES: usize = 320 * 1024;
const MAX_FRAME_TITLE_BYTES: usize = 256;
const MAX_FRAME_URL_BYTES: usize = 1024;
const MAX_PENDING_CAPS: usize = 256;
const FRAME_CAP_TTL: Duration = Duration::from_secs(60);
const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";

/// Core modules withheld from sandboxed `<imp-frame>` importmaps (no direct network/SW/host/relay).
const OMITTED_CORE_IMPORTS: &[&str] = &[
    "ui/core/client.js",
    "ui/core/platform.js",
    "ui/core/sw.js",
    "ui/core/transports/sse_worker.js",
    "ui/core/transports/store.js",
    "ui/core/webmcp/server.js",
];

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

#[derive(Debug, Clone)]
struct PendingFrame {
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

#[derive(Default)]
struct RegistryInner {
    entries: HashMap<String, PendingFrame>,
    order: VecDeque<String>,
}

/// Bounded in-memory registry of single-use 128-bit `/api/frame/{cap}` document capabilities.
#[derive(Default)]
pub struct FrameRegistry {
    inner: std::sync::Mutex<RegistryInner>,
}

impl FrameRegistry {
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

/// Validates a frame `srcUrl`, returning `(full_module_url, optional_cap_prefix)`.
/// Rejects `blob:`, `data:`, `javascript:`, external origins, traversal, and unmapped `ui://`.
fn resolve_frame_src_url(
    raw: &str,
    origin: &str,
    base_path: &str,
    manifest: &AssetManifest,
) -> Result<(String, Option<String>), String> {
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
            || !logical.ends_with(".js")
            || !is_clean_rel_path(logical)
            || OMITTED_CORE_IMPORTS.contains(&logical)
            || !manifest.assets.contains_key(logical)
        {
            return Err("srcUrl is not a permitted immutable UI module".into());
        }
        return Ok((format!("{origin}{base_path}/assets/{sha16}/{logical}"), None));
    }
    if let Some(rest) = rel_u.strip_prefix("/plugin-assets/") {
        let parts: Vec<&str> = rest.splitn(4, '/').collect();
        if let [plugin, sha16, cap, tail] = parts.as_slice() {
            let prefix = format!("/plugin-assets/{plugin}/{sha16}/{cap}/");
            if validate_cap_prefix(&prefix).is_ok() && tail.ends_with(".js") && is_clean_rel_path(tail) {
                return Ok((format!("{origin}{base_path}{prefix}{tail}"), Some(prefix)));
            }
        }
        return Err("plugin srcUrl must carry a single-use capability prefix".into());
    }
    if let Some(rest) = rel_u.strip_prefix("/user-assets/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if let [sha16, cap, tail] = parts.as_slice() {
            let prefix = format!("/user-assets/{sha16}/{cap}/");
            if validate_cap_prefix(&prefix).is_ok() && tail.ends_with(".js") && is_clean_rel_path(tail) {
                return Ok((format!("{origin}{base_path}{prefix}{tail}"), Some(prefix)));
            }
        }
        return Err("user srcUrl must carry a single-use capability prefix".into());
    }
    Err("srcUrl scheme or path is not allowed in <imp-frame>".into())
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
        if OMITTED_CORE_IMPORTS.contains(&key.as_str()) {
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
/// `CSSStyleSheet` (zero `style-src-attr` usage), forwards `F6`/`Shift+F6`/unhandled `Escape`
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
for(const s of doc.querySelectorAll('script')){{s.nonce='';s.removeAttribute('nonce');}}
doc.currentScript?.remove();
let port=null,fid='',caps=Object.freeze({{capabilities:Object.freeze([]),tainted:true}}),curTheme=null,rseq=0,mseq=0,readySent=false,manualReady=false,resReady;
const readyP=new Promise((r)=>{{resReady=r;}});
const q=[],rpcP=new Map(),mcpP=new Map(),tools=new Map(),thSubs=new Set(),sySubs=new Set(),msgSubs=new Set(),mcpSubs=new Set();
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
  if(port){{try{{port.postMessage(m);return true;}}catch{{return false;}}}}
  if(q.length<32){{q.push(m);return true;}}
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
  else if(m.type==='host.sync'){{for(const fn of [...sySubs]){{try{{fn(m.event);}}catch{{}}}}}}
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
  const d=ev.data;
  if(port||ev.source!==parentWin||ev.origin!==ORIGIN||!d||d.v!==1||d.type!=='host.init'||d.initNonce!==NONCE||!ev.ports||ev.ports.length!==1)return;
  ev.stopImmediatePropagation();
  win.removeEventListener('message',onInit,true);
  port=ev.ports[0];
  fid=typeof d.frameId==='string'?d.frameId:'';
  if(d.capabilities&&typeof d.capabilities==='object')caps=Object.freeze({{...d.capabilities}});
  if(d.theme)applyTheme(d.theme);
  port.onmessage=onPortMsg;
  port.start();
  while(q.length)rawSend(q.shift());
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
  get connected(){{return port!==null;}},
  get ready(){{manualReady=true;return readyP;}},
  send:(msg)=>rawSend(msg),
  notifyReady:()=>{{if(readySent)return true;readySent=true;return rawSend({{v:1,type:'frame.ready'}});}},
  resize:(height)=>rawSend({{v:1,type:'frame.resize',height}}),
  escapeFocus:(dir)=>rawSend({{v:1,type:'frame.escape_focus',dir}}),
  reportError:(detail)=>rawSend({{v:1,type:'frame.error',detail:String(detail??'').slice(0,256)}}),
  dispatch:(command,args)=>rpc({{v:1,type:'frame.dispatch',command,...(args!==undefined?{{args}}:{{}})}}),
  state:(method,payload)=>rpc({{v:1,type:'frame.state',method,payload}}),
  registerTools:(decls,state)=>{{
    const wire=[];const next=new Map();
    if(Array.isArray(decls)){{for(const t of decls){{if(t&&typeof t==='object'){{const {{run,...rest}}=t;wire.push(rest);if(typeof t.name==='string'&&typeof run==='function')next.set(t.name,run);}}}}}}
    return rpc({{v:1,type:'frame.tools',tools:wire,...(state!==undefined?{{state}}:{{}})}}).then((r)=>{{tools.clear();for(const [k,v] of next)tools.set(k,v);return r;}});
  }},
  mcpRequest:(method,params)=>new Promise((res,rej)=>{{const id=++mseq;mcpP.set(id,[res,rej]);if(!rawSend({{jsonrpc:'2.0',id,method,...(params!==undefined?{{params}}:{{}})}})){{mcpP.delete(id);rej(mkErr('E_CLOSED','Port closed'));}}}}),
  mcpNotify:(method,params)=>rawSend({{jsonrpc:'2.0',method,...(params!==undefined?{{params}}:{{}})}}),
  onTheme:(fn)=>sub(thSubs,fn),
  onSync:(fn)=>sub(sySubs,fn),
  onMessage:(fn)=>sub(msgSubs,fn),
  onMcp:(fn)=>sub(mcpSubs,fn),
}});
Object.defineProperty(win,'impFrame',{{value:bridge,configurable:false,enumerable:false,writable:false}});
win.addEventListener('keydown',(e)=>{{
  if(e.key==='F6'&&!e.ctrlKey&&!e.metaKey&&!e.altKey){{e.preventDefault();e.stopPropagation();rawSend({{v:1,type:'frame.escape_focus',dir:e.shiftKey?'prev':'region'}});}}
}},true);
win.addEventListener('keydown',(e)=>{{
  if(e.key==='Escape'&&!e.defaultPrevented&&!e.isComposing&&e.keyCode!==229&&!e.ctrlKey&&!e.metaKey&&!e.altKey&&!e.shiftKey){{rawSend({{v:1,type:'frame.escape_focus',dir:'prev'}});}}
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
        let trimmed = hdr_origin.trim();
        let norm = trimmed
            .strip_suffix(":80")
            .filter(|p| p.len() > 7 && p[..7].eq_ignore_ascii_case("http://"))
            .or_else(|| {
                trimmed
                    .strip_suffix(":443")
                    .filter(|p| p.len() > 8 && p[..8].eq_ignore_ascii_case("https://"))
            })
            .unwrap_or(trimmed);
        if !norm.eq_ignore_ascii_case(&origin) {
            return Err(ApiErr(StatusCode::FORBIDDEN, "origin mismatch".into()));
        }
    }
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
            let (u, p) = resolve_frame_src_url(raw, &origin, &s.cfg.base_path, &manifest)
                .map_err(ApiErr::bad)?;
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

fn frame_err(status: StatusCode, msg: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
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
        assert!(m.assets.contains_key("ui/core/platform.js"), "manifest must pack ui/core/platform.js");
        assert!(!imports.contains_key("@imp/core/platform"));
        assert!(!imports.contains_key("@imp/core/platform.js"));
        for omitted in OMITTED_CORE_IMPORTS {
            assert!(!imap.contains(omitted), "{omitted} leaked into frame importmap: {imap}");
            let src_url = format!("/assets/{}/{omitted}", m.asset_manifest_hash);
            assert!(
                resolve_frame_src_url(&src_url, "http://127.0.0.1:7700", "", m).is_err(),
                "frame srcUrl must reject omitted core module {omitted}"
            );
        }

        // Tombstone compaction keeps `order` bounded under heavy mint+take churn with live entries.
        let live = format!("{:032x}", u128::MAX);
        reg.insert(
            live.clone(),
            PendingFrame {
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
            "/plugin-assets/demo/0123456789abcdef/no_cap.js",
            &format!("/assets/{}/ui/core/transports/store.js", m.asset_manifest_hash),
        ] {
            assert!(
                resolve_frame_src_url(bad_url, "http://127.0.0.1:8080", "", m).is_err(),
                "expected rejection for {bad_url}"
            );
        }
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
}
