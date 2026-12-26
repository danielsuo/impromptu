//! Shared upstream HTTP helpers, URL validation, and closed error mapping.

use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{redirect, Client, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};
use url::{Host, Url};

pub(crate) const MAX_UPSTREAM_BODY_BYTES: usize = 16 * 1024;
pub(crate) const DEFAULT_RETRY_AFTER_SECS: u64 = 60;
/// Maximum backward wall-clock step tolerated before refreshing a cached provider token.
pub(crate) const MAX_BACKWARD_CLOCK_SKEW_SECS: i64 = 60;
const MAX_RETRY_AFTER_SECS: u64 = 3600;
const MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Closed error set returned by APNs and FCM forwarders (never embeds upstream text or URLs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpstreamError {
    Unregistered,
    PayloadTooLarge,
    RateLimited { retry_after_secs: u64 },
    BadGateway,
    Unavailable { retry_after_secs: Option<u64> },
}

/// Validates an upstream endpoint URL.
///
/// Requires `https://` unless `allow_loopback_http` is explicitly enabled, in which
/// case `http://` is permitted strictly for loopback hosts (`127.0.0.0/8`, `::1`, `localhost`).
pub(crate) fn validate_upstream_url(
    raw: &str,
    allow_loopback_http: bool,
    allow_path: bool,
) -> Result<String, &'static str> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "invalid upstream URL")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("upstream URL must not contain credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("upstream URL must not contain query or fragment");
    }
    let Some(host) = parsed.host() else {
        return Err("upstream URL must include a host");
    };
    match parsed.scheme() {
        "https" => {}
        "http" if allow_loopback_http && is_loopback_host(host) => {}
        _ => return Err("upstream URL must use https"),
    }
    if !allow_path && parsed.path() != "/" && !parsed.path().is_empty() {
        return Err("upstream base URL must not include a path");
    }
    let mut normalized = parsed.into();
    if !allow_path {
        trim_trailing_slashes(&mut normalized);
    }
    Ok(normalized)
}

fn trim_trailing_slashes(s: &mut String) {
    while s.ends_with('/') {
        s.pop();
    }
}

fn is_loopback_host(host: Host<&str>) -> bool {
    match host {
        Host::Ipv4(v4) => v4.is_loopback(),
        Host::Ipv6(v6) => v6.is_loopback(),
        Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
    }
}

/// Builds a redirect-free `reqwest::Client` compatible with both TLS-enabled Cargo
/// builds and non-TLS HTTP/2-capable library configurations.
pub(crate) fn build_http_client(
    timeout: Duration,
    http2_only: bool,
    allow_loopback_http: bool,
) -> Result<Client, &'static str> {
    let mut builder = Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(timeout)
        .connect_timeout(timeout.min(MAX_CONNECT_TIMEOUT))
        .https_only(!allow_loopback_http);
    if http2_only {
        builder = builder
            .http2_prior_knowledge()
            .http2_keep_alive_interval(Duration::from_secs(30))
            .http2_keep_alive_timeout(Duration::from_secs(10));
    }
    if allow_loopback_http {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|_| "failed to construct upstream HTTP client")
}

/// Reads at most `MAX_UPSTREAM_BODY_BYTES` from an upstream response body.
pub(crate) async fn read_bounded_body(mut resp: Response) -> Result<Vec<u8>, UpstreamError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(map_transport_error)? {
        if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BODY_BYTES {
            return Err(UpstreamError::BadGateway);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Parses an integer `Retry-After` header in seconds, clamped to `1..=3600`.
pub(crate) fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(secs.clamp(1, MAX_RETRY_AFTER_SECS))
}

/// Maps a `reqwest` transport error without retaining its message or URL.
pub(crate) fn map_transport_error(err: reqwest::Error) -> UpstreamError {
    if err.is_timeout() || err.is_connect() {
        UpstreamError::Unavailable {
            retry_after_secs: None,
        }
    } else {
        UpstreamError::BadGateway
    }
}

/// Encodes `<b64url(header)>.<b64url(claims)>` for compact JWS signing.
pub(crate) fn encode_jwt_signing_input(
    header: &impl Serialize,
    claims: &impl Serialize,
) -> Result<String, UpstreamError> {
    let hdr_json = serde_json::to_vec(header).map_err(|_| UpstreamError::BadGateway)?;
    let claims_json = serde_json::to_vec(claims).map_err(|_| UpstreamError::BadGateway)?;
    Ok(format!(
        "{}.{}",
        B64URL.encode(hdr_json),
        B64URL.encode(claims_json)
    ))
}

/// Scopes a caller `collapse_key` to `route_id` so one paired server cannot
/// overwrite another server's notification on the same device.
pub(crate) fn scope_collapse_key(route_id: &str, collapse_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(route_id.as_bytes());
    hasher.update([0u8]);
    hasher.update(collapse_key.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}
