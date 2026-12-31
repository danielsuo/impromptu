//! 6-part viewer-scoped weak `ETag` helpers and sync-metadata headers.

use crate::auth::AuthenticatedIdentity;
use crate::config::{DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu_core::state::StoreSyncMeta;
use sha2::{Digest, Sha256};
use std::io::Write;

pub(crate) const PRIVATE_CACHE_CONTROL: &str = "private, no-cache";
pub(crate) const PRIVATE_VARY: &str =
    "Accept-Encoding, Authorization, Cookie, x-impromptu-principal, x-impromptu-scope-token";
pub(crate) const REV_EPOCH_HEADER: &str = "x-imp-rev-epoch";
/// Minimum raw JSON byte length required before opt-in gzip compression engages.
pub const GZIP_MIN_BYTES: usize = 1024;
const GZIP_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Parsed components of `W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWeakEtag {
    pub domain: String,
    pub uid: String,
    pub viewer: String,
    pub domain_rev: u64,
    pub viewer_rev: u64,
    pub qhash: String,
}

fn sanitize_etag_domain(domain: &str) -> String {
    let mut out = String::with_capacity(domain.len());
    for b in domain.bytes() {
        if (0x21..=0x7e).contains(&b) && !matches!(b, b'"' | b'\\' | b'%') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() {
        "0".to_string()
    } else {
        out
    }
}

fn sanitize_uid_token(raw: &str) -> String {
    let out: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(12)
        .collect();
    if out.is_empty() {
        "0".to_string()
    } else {
        out
    }
}

/// Encodes a 6-part viewer-scoped weak `ETag`:
/// `W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`.
pub fn format_weak_etag(
    domain: &str,
    store_uid: &str,
    viewer: &str,
    domain_rev: u64,
    viewer_rev: u64,
    qhash: &str,
) -> String {
    let dom = sanitize_etag_domain(domain);
    let uid = sanitize_uid_token(store_uid);
    format!("W/\"{dom}:{uid}:{viewer}:{domain_rev}:{viewer_rev}:{qhash}\"")
}

/// Parses a 6-part weak or strong `ETag` back into its typed components.
pub fn parse_weak_etag(raw: &str) -> Option<ParsedWeakEtag> {
    let inner = strip_etag_quotes(raw)?;
    let mut it = inner.rsplitn(6, ':');
    let qhash = it.next()?;
    let viewer_rev: u64 = it.next()?.parse().ok()?;
    let domain_rev: u64 = it.next()?.parse().ok()?;
    let viewer = it.next()?;
    let uid = it.next()?;
    let domain = it.next()?;
    if domain.is_empty() || uid.is_empty() || viewer.is_empty() || qhash.is_empty() {
        return None;
    }
    Some(ParsedWeakEtag {
        domain: domain.to_string(),
        uid: uid.to_string(),
        viewer: viewer.to_string(),
        domain_rev,
        viewer_rev,
        qhash: qhash.to_string(),
    })
}

fn strip_etag_quotes(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let quoted = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    if inner.contains('"') {
        return None;
    }
    Some(inner)
}

/// RFC 9110 weak comparison against `If-None-Match` headers.
///
/// Intentionally ignores wildcard `*` so callers cannot short-circuit `304`
/// without presenting a concrete matching entity tag.
pub fn if_none_match_matches(headers: &HeaderMap, current_etag: &str) -> bool {
    let Some(target) = strip_etag_quotes(current_etag) else {
        return false;
    };
    for hv in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(raw) = hv.to_str() else { continue };
        for candidate in split_etag_list(raw) {
            if let Some(inner) = strip_etag_quotes(candidate) {
                if inner == target {
                    return true;
                }
            }
        }
    }
    false
}

fn split_etag_list(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    for (idx, b) in raw.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                out.push(&raw[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&raw[start..]);
    out
}

/// Deterministic 16-hex viewer scope digest derived from principal, scope, and
/// optional ACL tag (never exposing the raw principal string in an ETag).
pub(crate) fn compute_viewer_tag(identity: &AuthenticatedIdentity) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-store-http-viewer-v1\0");
    let fields = [
        identity.principal.as_str(),
        identity.scope.as_str(),
        identity.viewer_acl_tag.as_deref().unwrap_or(""),
        identity.read_authorizer.as_ref().map_or("", |a| a.name()),
    ];
    for s in fields {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    }
    hex::encode(&h.finalize()[..8])
}

/// Deterministic 16-hex query/store/schema/epoch digest for weak ETags.
pub(crate) fn compute_qhash(
    rev_epoch: &str,
    meta: &StoreSyncMeta,
    parts: &[(&str, &str)],
) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-store-http-qhash-v1\0");
    for s in [rev_epoch, meta.store_uid.as_str()] {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.update(meta.schema_version.to_le_bytes());
    h.update(meta.events_floor_seq.to_le_bytes());
    h.update((parts.len() as u64).to_le_bytes());
    for (k, v) in parts {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k.as_bytes());
        h.update((v.len() as u64).to_le_bytes());
        h.update(v.as_bytes());
    }
    hex::encode(&h.finalize()[..8])
}

/// Deterministic 16-hex query/store/schema/epoch digest for scoped non-event
/// weak ETags (omits `meta.events_floor_seq` so event-log compaction does not
/// invalidate caught-up scoped reads).
pub(crate) fn compute_scoped_qhash(
    rev_epoch: &str,
    meta: &StoreSyncMeta,
    parts: &[(&str, &str)],
) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-store-http-qhash-scoped-v1\0");
    for s in [rev_epoch, meta.store_uid.as_str()] {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.update(meta.schema_version.to_le_bytes());
    h.update((parts.len() as u64).to_le_bytes());
    for (k, v) in parts {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k.as_bytes());
        h.update((v.len() as u64).to_le_bytes());
        h.update(v.as_bytes());
    }
    hex::encode(&h.finalize()[..8])
}

/// Stamps `x-imp-rev-epoch` on HTTP responses carrying scoped ETags.
pub(crate) fn stamp_rev_epoch_header(resp: &mut Response, rev_epoch: &str) {
    if let Ok(v) = HeaderValue::from_str(rev_epoch) {
        resp.headers_mut()
            .insert(HeaderName::from_static(REV_EPOCH_HEADER), v);
    }
}

/// Stamps `x-imp-store-*` sync headers and `x-imp-protocol-version`.
pub(crate) fn stamp_sync_headers(resp: &mut Response, meta: &StoreSyncMeta) {
    let headers = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&meta.store_uid) {
        headers.insert(HeaderName::from_static("x-imp-store-uid"), v);
    }
    headers.insert(
        HeaderName::from_static("x-imp-store-schema-version"),
        HeaderValue::from(meta.schema_version),
    );
    headers.insert(
        HeaderName::from_static("x-imp-store-seq"),
        HeaderValue::from(meta.head_seq),
    );
    headers.insert(
        HeaderName::from_static("x-imp-store-floor-seq"),
        HeaderValue::from(meta.events_floor_seq),
    );
    headers.insert(
        HeaderName::from_static(PROTOCOL_VERSION_HEADER),
        HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
    );
}

/// Stamps `ETag`, `Cache-Control: private, no-cache`, and `Vary`.
pub(crate) fn stamp_etag_headers(resp: &mut Response, etag: &str) {
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_CACHE_CONTROL),
    );
    headers.insert(header::VARY, HeaderValue::from_static(PRIVATE_VARY));
    if let Ok(v) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, v);
    }
}

/// Builds an empty-body `304 Not Modified` response carrying `ETag` and sync
/// headers.
pub(crate) fn not_modified_response(etag: &str, meta: &StoreSyncMeta) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NOT_MODIFIED;
    stamp_etag_headers(&mut resp, etag);
    stamp_sync_headers(&mut resp, meta);
    resp
}

/// Parses RFC 9110 `Accept-Encoding` headers to determine whether the caller
/// accepts `gzip` (honoring `gzip;q=0`, `x-gzip;q=0`, and `*;q=0`).
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut explicit_gzip: Option<bool> = None;
    let mut wildcard: Option<bool> = None;
    for val in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';');
            let coding = parts.next().unwrap_or("").trim();
            if coding.is_empty() {
                continue;
            }
            let mut allowed = true;
            for param in parts {
                if let Some((k, v)) = param.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("q") {
                        allowed = parse_qvalue_positive(v.trim());
                    }
                }
            }
            if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                explicit_gzip = Some(allowed);
            } else if coding == "*" {
                wildcard = Some(allowed);
            }
        }
    }
    explicit_gzip.or(wildcard).unwrap_or(false)
}

fn parse_qvalue_positive(q: &str) -> bool {
    match q.parse::<f32>() {
        Ok(v) => v.is_finite() && (0.0..=1.0).contains(&v) && v > 0.0,
        Err(_) => false,
    }
}

fn gzip_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    if !(GZIP_MIN_BYTES..=GZIP_MAX_BYTES).contains(&raw.len()) {
        return None;
    }
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 3), Compression::fast());
    enc.write_all(raw).ok()?;
    let gz = enc.finish().ok()?;
    (gz.len() < raw.len()).then_some(gz)
}

/// Builds a JSON HTTP response from pre-serialized bytes, applying opt-in gzip
/// compression when `Accept-Encoding` permits it and the payload meets the size
/// threshold and compresses smaller than the raw bytes.
pub(crate) fn json_bytes_response_maybe_gzip(
    req_headers: &HeaderMap,
    status: StatusCode,
    raw_bytes: Vec<u8>,
) -> Response {
    let want_gzip = status == StatusCode::OK
        && !raw_bytes.is_empty()
        && raw_bytes.len() >= GZIP_MIN_BYTES
        && accepts_gzip(req_headers);
    let compressed = if want_gzip {
        gzip_bytes(&raw_bytes)
    } else {
        None
    };
    let (body_bytes, is_gzip) = match compressed {
        Some(gz) => (gz, true),
        None => (raw_bytes, false),
    };
    let len = body_bytes.len();
    let mut resp = Response::new(Body::from(body_bytes));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if is_gzip {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdrs(val: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(val).unwrap());
        m
    }

    #[test]
    fn accepts_gzip_honors_rfc9110_qvalues() {
        assert!(!accepts_gzip(&HeaderMap::new()));
        assert!(accepts_gzip(&hdrs("gzip, deflate, br")));
        assert!(accepts_gzip(&hdrs("x-gzip")));
        assert!(accepts_gzip(&hdrs("*")));
        assert!(!accepts_gzip(&hdrs("gzip;q=0")));
        assert!(!accepts_gzip(&hdrs("gzip; q=0.000")));
        assert!(!accepts_gzip(&hdrs("*;q=0")));
        assert!(!accepts_gzip(&hdrs("gzip;q=0, *;q=1")));
        assert!(accepts_gzip(&hdrs("*;q=0, gzip;q=0.5")));
        assert!(!accepts_gzip(&hdrs("deflate, br")));
        assert!(!accepts_gzip(&hdrs("gzip;q=bogus")));
    }

    #[test]
    fn json_bytes_response_maybe_gzip_skips_small_and_compresses_large() {
        let small = br#"{"ok":true}"#.to_vec();
        let r_small = json_bytes_response_maybe_gzip(&hdrs("gzip"), StatusCode::OK, small);
        assert!(r_small.headers().get(header::CONTENT_ENCODING).is_none());

        let big = format!(r#"{{"data":"{}"}}"#, "a".repeat(2048)).into_bytes();
        let r_plain = json_bytes_response_maybe_gzip(&hdrs("gzip;q=0"), StatusCode::OK, big.clone());
        assert!(r_plain.headers().get(header::CONTENT_ENCODING).is_none());

        let r_gz = json_bytes_response_maybe_gzip(&hdrs("gzip, deflate"), StatusCode::OK, big);
        assert_eq!(
            r_gz.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("gzip")
        );
    }
}
