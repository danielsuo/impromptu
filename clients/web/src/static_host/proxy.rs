//! Optional (off-by-default) allowlisted `/stores/{store_id}/*` HTTP/SSE pass-through proxy
//! for [`super::StaticUiHost`]. Never originates requests, follows redirects, or persists state.

use super::{HostState, StaticUiHostError};
use crate::settings::prefix_base_path;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use reqwest::Url;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, StreamExt as _};

/// Upper bound for coalescing fixed-length, non-SSE upstream responses into a single
/// `Content-Length` body instead of chunked streaming (avoids splitting headers and small
/// bodies across separate TCP writes on HTTP/1.1 keep-alive connections).
const MAX_COALESCED_PROXY_RESP_BYTES: usize = 1024 * 1024;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

pub(super) async fn handle_proxy(
    State(state): State<Arc<HostState>>,
    OriginalUri(uri): OriginalUri,
    req: Request,
) -> Result<Response, StatusCode> {
    let client = state.proxy_client.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let method = req.method().clone();
    if matches!(method, Method::CONNECT | Method::TRACE) {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let rel_path = crate::settings::strip_base_path(uri.path(), &state.base_path)
        .ok_or(StatusCode::NOT_FOUND)?;
    let after = rel_path.strip_prefix("/stores/").ok_or(StatusCode::NOT_FOUND)?;
    let (store_id, raw_rest) = after.split_once('/').unwrap_or((after, ""));
    if !is_valid_store_id(store_id) {
        return Err(if store_id.contains(['.', '%', '\\', '@', ':']) {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::NOT_FOUND
        });
    }
    let base = state.proxy_stores.get(store_id).ok_or(StatusCode::NOT_FOUND)?;
    let target = build_proxy_target(base, raw_rest, uri.query()).ok_or(StatusCode::BAD_REQUEST)?;
    let (parts, body) = req.into_parts();
    let payload = read_bounded_body(&parts.headers, body, state.max_proxy_body_bytes).await?;
    let (req_hop, mut out_hdrs) = (connection_tokens(&parts.headers), HeaderMap::new());
    for (k, v) in &parts.headers {
        let n = k.as_str();
        if !HOP_BY_HOP.contains(&n)
            && !req_hop.contains(n)
            && !matches!(n, "host" | "content-length" | "forwarded")
            && !n.starts_with("x-forwarded-")
        {
            out_hdrs.append(k.clone(), v.clone());
        }
    }
    let mut rb = client.request(method.clone(), target).headers(out_hdrs);
    if !payload.is_empty() {
        rb = rb.body(payload);
    }
    let mut upstream = rb.send().await.map_err(|e| {
        if e.is_timeout() {
            StatusCode::GATEWAY_TIMEOUT
        } else {
            StatusCode::BAD_GATEWAY
        }
    })?;
    let status = upstream.status();
    let is_blob = is_blob_proxy_path(raw_rest);
    let mut resp_hdrs = filter_resp_headers(upstream.headers(), store_id, &state.base_path, &method, is_blob);
    let coalesce_cap = MAX_COALESCED_PROXY_RESP_BYTES.min(state.max_proxy_body_bytes);
    let body = if method == Method::HEAD
        || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED)
    {
        Body::empty()
    } else if let Some(expected) = coalescable_response_len(&upstream, &resp_hdrs, coalesce_cap) {
        let bytes = read_exact_upstream_body(&mut upstream, expected).await?;
        resp_hdrs.insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
        Body::from(bytes)
    } else {
        // Stream via `Response::chunk()` without requiring reqwest's optional `stream` feature.
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    next = upstream.chunk() => match next {
                        Ok(Some(c)) => if tx.send(Ok(c)).await.is_err() { break; },
                        Err(_) => {
                            let _ = tx.send(Err(std::io::Error::other("upstream stream error"))).await;
                            break;
                        }
                        Ok(None) => break,
                    }
                }
            }
        });
        Body::from_stream(ReceiverStream::new(rx))
    };
    Ok((status, resp_hdrs, body).into_response())
}

fn coalescable_response_len(
    upstream: &reqwest::Response,
    resp_hdrs: &HeaderMap,
    cap: usize,
) -> Option<usize> {
    let is_sse = resp_hdrs.get_all(header::CONTENT_TYPE).iter().any(|v| {
        v.to_str()
            .ok()
            .and_then(|s| s.split(';').next())
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/event-stream"))
    });
    if is_sse {
        return None;
    }
    let len = usize::try_from(upstream.content_length()?).ok()?;
    (len <= cap).then_some(len)
}

async fn read_exact_upstream_body(
    upstream: &mut reqwest::Response,
    expected: usize,
) -> Result<Bytes, StatusCode> {
    let mut single: Option<Bytes> = None;
    let mut buf: Vec<u8> = Vec::new();
    let mut total = 0usize;
    while let Some(chunk) = upstream.chunk().await.map_err(|e| {
        if e.is_timeout() {
            StatusCode::GATEWAY_TIMEOUT
        } else {
            StatusCode::BAD_GATEWAY
        }
    })? {
        if chunk.is_empty() {
            continue;
        }
        total = total.saturating_add(chunk.len());
        if total > expected {
            return Err(StatusCode::BAD_GATEWAY);
        }
        if buf.is_empty() {
            match single.take() {
                None => single = Some(chunk),
                Some(first) => {
                    buf.reserve_exact(expected);
                    buf.extend_from_slice(&first);
                    buf.extend_from_slice(&chunk);
                }
            }
        } else {
            buf.extend_from_slice(&chunk);
        }
    }
    if total != expected {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(single.unwrap_or_else(|| Bytes::from(buf)))
}

async fn read_bounded_body(
    hdrs: &HeaderMap,
    body: Body,
    limit: usize,
) -> Result<Bytes, StatusCode> {
    let mut declared: Option<usize> = None;
    for v in hdrs.get_all(header::CONTENT_LENGTH) {
        let len = v
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        if declared.is_some_and(|p| p != len) {
            return Err(StatusCode::BAD_REQUEST);
        }
        declared = Some(len);
    }
    if declared.is_some_and(|n| n > limit) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (mut stream, mut buf) = (body.into_data_stream(), Vec::new());
    while let Some(next) = stream.next().await {
        let chunk = next.map_err(|_| StatusCode::BAD_REQUEST)?;
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

fn connection_tokens(hdrs: &HeaderMap) -> BTreeSet<String> {
    hdrs.get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(',').map(str::trim).filter(|t| !t.is_empty()))
        .map(str::to_ascii_lowercase)
        .collect()
}

fn decode_ascii_pct(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |k| (b[k] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(i + 1), hex(i + 2)) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_blob_proxy_path(raw_rest: &str) -> bool {
    let decoded = decode_ascii_pct(raw_rest);
    decoded.starts_with("api/v1/blobs/") || decoded.starts_with("api/blobs/")
}

fn filter_resp_headers(
    src: &HeaderMap,
    store_id: &str,
    base_path: &str,
    method: &Method,
    is_blob: bool,
) -> HeaderMap {
    let (hop, mut out) = (connection_tokens(src), HeaderMap::new());
    for (k, v) in src {
        let n = k.as_str();
        if HOP_BY_HOP.contains(&n)
            || hop.contains(n)
            || matches!(n, "clear-site-data" | "service-worker-allowed")
            || (k == header::CONTENT_LENGTH && method != Method::HEAD)
        {
            continue;
        }
        if k == header::SET_COOKIE {
            if let Some(c) = v.to_str().ok().and_then(|s| rewrite_set_cookie(s, store_id, base_path)) {
                out.append(header::SET_COOKIE, c);
            }
        } else {
            out.append(k.clone(), v.clone());
        }
    }
    out.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    let tok = |h: HeaderName| {
        out.get(h)?
            .to_str()
            .ok()?
            .split(';')
            .next()
            .map(|s| s.trim().to_ascii_lowercase())
    };
    let single_ct = out.get_all(header::CONTENT_TYPE).iter().count() == 1;
    let (mime, disp) = (
        if single_ct { tok(header::CONTENT_TYPE) } else { None },
        tok(header::CONTENT_DISPOSITION),
    );
    if mime.as_deref() == Some("text/event-stream") {
        out.insert(HeaderName::from_static("x-accel-buffering"), HeaderValue::from_static("no"));
    }
    if is_blob {
        out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox"));
        let inline = single_ct
            && matches!(
                mime.as_deref(),
                Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
            );
        let single_attach = disp.as_deref() == Some("attachment")
            && out.get_all(header::CONTENT_DISPOSITION).iter().count() == 1;
        if matches!(method, &Method::GET | &Method::HEAD) && !inline && !single_attach {
            out.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
        }
    }
    out
}

fn rewrite_set_cookie(raw: &str, store_id: &str, base_path: &str) -> Option<HeaderValue> {
    if raw.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return None;
    }
    let mut parts = raw.split(';');
    let pair = parts.next()?.trim();
    let name = pair.split_once('=')?.0.trim();
    if name.is_empty() || name.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("__host-")) {
        return None;
    }
    let mut out = pair.to_string();
    for attr in parts.map(str::trim).filter(|a| !a.is_empty()) {
        let key = attr.split_once('=').map_or(attr, |(k, _)| k).trim();
        if !key.eq_ignore_ascii_case("domain") && !key.eq_ignore_ascii_case("path") {
            out.push_str("; ");
            out.push_str(attr);
        }
    }
    out.push_str(&format!("; Path={base_path}/stores/{store_id}/"));
    HeaderValue::from_str(&out).ok()
}

fn build_proxy_target(base: &Url, raw_rest: &str, query: Option<&str>) -> Option<Url> {
    if !is_valid_proxy_rest(raw_rest) {
        return None;
    }
    let prefix = format!("{}/", base.path().trim_end_matches('/'));
    let mut t = base.clone();
    t.set_path(&format!("{prefix}{raw_rest}"));
    t.set_query(query);
    (t.scheme() == base.scheme()
        && t.host_str() == base.host_str()
        && t.port_or_known_default() == base.port_or_known_default()
        && t.username().is_empty()
        && t.password().is_none()
        && t.path().starts_with(&prefix))
    .then_some(t)
}

fn is_valid_proxy_rest(raw: &str) -> bool {
    if raw.starts_with('/')
        || raw.contains("//")
        || raw.contains("://")
        || raw.bytes().any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b'\\' | b'@' | b'?' | b'#'))
    {
        return false;
    }
    let trimmed = raw.strip_suffix('/').unwrap_or(raw);
    trimmed.is_empty()
        || trimmed.split('/').enumerate().all(|(idx, seg)| {
            if seg.is_empty() || seg == "." || seg == ".." || (idx == 0 && seg.contains(':')) {
                return false;
            }
            let (b, mut i) = (seg.as_bytes(), 0);
            while i < b.len() {
                if b[i] != b'%' {
                    i += 1;
                    continue;
                }
                let hex = |k| b.get(k).and_then(|&c| (c as char).to_digit(16));
                let (Some(hi), Some(lo)) = (hex(i + 1), hex(i + 2)) else {
                    return false;
                };
                let ch = ((hi << 4) | lo) as u8;
                if ch <= 0x1f
                    || ch >= 0x7f
                    || matches!(ch, b'.' | b'/' | b'\\' | b'@' | b'?' | b'#' | b'%')
                    || (idx == 0 && ch == b':')
                {
                    return false;
                }
                i += 3;
            }
            true
        })
}

pub(super) fn is_valid_store_id(id: &str) -> bool {
    let b = id.as_bytes();
    (1..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

pub(super) fn validate_stores(
    defaults: Vec<super::StoreEndpoint>,
    proxies: &BTreeMap<String, Url>,
    base_path: &str,
) -> Result<Vec<super::StoreEndpoint>, StaticUiHostError> {
    let (mut seen, mut out) = (BTreeSet::new(), Vec::with_capacity(defaults.len() + proxies.len()));
    let mut check = |id: &str, u: &Url| {
        if !is_valid_store_id(id) {
            return Err(StaticUiHostError::InvalidStore(format!("bad id '{id}'")));
        }
        if !matches!(u.scheme(), "http" | "https")
            || u.host_str().is_none_or(str::is_empty)
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
        {
            return Err(StaticUiHostError::InvalidStore(
                "URL must be http(s) with non-empty host and no userinfo, query, or fragment".into(),
            ));
        }
        seen.insert(id.to_string())
            .then_some(())
            .ok_or_else(|| StaticUiHostError::InvalidStore(format!("duplicate id '{id}'")))
    };
    for ep in defaults {
        if ep.proxied {
            return Err(StaticUiHostError::InvalidStore(format!("default '{}' cannot set proxied", ep.id)));
        }
        check(&ep.id, &Url::parse(&ep.url).map_err(|e| StaticUiHostError::InvalidStore(e.to_string()))?)?;
        out.push(ep);
    }
    for (id, url) in proxies {
        check(id, url)?;
        out.push(super::StoreEndpoint {
            id: id.clone(),
            url: prefix_base_path(base_path, &format!("/stores/{id}")),
            label: None,
            proxied: true,
        });
    }
    Ok(out)
}

pub(super) fn validate_default_store(
    default_store: Option<&str>,
    stores: &[super::StoreEndpoint],
) -> Result<(), StaticUiHostError> {
    if let Some(id) = default_store {
        if !is_valid_store_id(id) || !stores.iter().any(|s| s.id == id) {
            return Err(StaticUiHostError::InvalidStore(format!(
                "unknown or invalid default_store '{id}'"
            )));
        }
    }
    Ok(())
}

pub(super) fn build_discovery_json(
    ui_version: &str,
    asset_manifest_hash: &str,
    base_path: &str,
    stores: &[super::StoreEndpoint],
    default_store: Option<&str>,
    feedback_channel: Option<&str>,
) -> (Bytes, Bytes) {
    let hello = Bytes::from(
        serde_json::json!({
            "service": "impromptu",
            "role": "ui",
            "protocol_version": super::STATIC_UI_PROTOCOL_VERSION,
            "min_protocol_version": super::STATIC_UI_MIN_PROTOCOL_VERSION,
            "ui_version": ui_version,
            "asset_manifest_hash": asset_manifest_hash,
            "base_path": base_path,
            "stores": stores,
        })
        .to_string(),
    );
    let mut config_val = serde_json::json!({
        "service": "impromptu",
        "role": "ui",
        "protocol_version": super::STATIC_UI_PROTOCOL_VERSION,
        "min_protocol_version": super::STATIC_UI_MIN_PROTOCOL_VERSION,
        "ui_version": ui_version,
        "asset_manifest_hash": asset_manifest_hash,
        "base_path": base_path,
        "default_store": default_store,
        "stores": stores,
    });
    if let Some(ch) = feedback_channel {
        if let Some(obj) = config_val.as_object_mut() {
            obj.insert("feedback_channel".into(), serde_json::json!(ch));
        }
    }
    let config = Bytes::from(config_val.to_string());
    (hello, config)
}
