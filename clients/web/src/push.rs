//! Pure `[ui.push]` configuration schema, strict SSRF-safe URL validation, and
//! vendor-neutral [`PushHttpsTransport`] contract.
//!
//! Live push subscriptions, VAPID key management, and `/api/push/*` HTTP endpoints
//! live in `impromptu_store_http`.

use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::plugin::is_strict_https_url;
use impromptu_core::redact::REDACTED;
use impromptu_core::BoxFut;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

pub const MAX_RELAY_URL_BYTES: usize = 1024;
pub const MAX_WEBPUSH_ENDPOINT_BYTES: usize = 2048;
pub const MAX_VAPID_SUBJECT_BYTES: usize = 256;
pub const MAX_ALLOWED_RELAYS: usize = 16;

#[derive(Clone)]
pub(crate) struct PushTransportHook(pub(crate) Arc<dyn PushHttpsTransport>);

impl fmt::Debug for PushTransportHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PushTransportHook(..)")
    }
}

impl PartialEq for PushTransportHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PushTransportHook {}

/// `[ui.push]` configuration section parsed strictly from `config.toml` / JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PushConfig {
    /// Enables `<auth_dir>/vapid.key`, `/api/push/subscriptions/{id}`, and the async dispatcher.
    pub enabled: bool,
    /// Explicit canonical HTTPS relay base URLs permitted for `transport = "relay"`.
    pub allowed_relays: Vec<String>,
    /// RFC 8292 VAPID `sub` contact URI (`mailto:` or public `https://` URL) enabling Web Push.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vapid_subject: Option<String>,
}

impl PushConfig {
    /// Validates and canonicalizes `[ui.push]` under strict production HTTPS rules.
    pub fn normalize_and_validate(&mut self) -> Result<(), String> {
        self.normalize_and_validate_with_opts(false)
    }

    pub(crate) fn normalize_and_validate_with_opts(
        &mut self,
        allow_loopback_http: bool,
    ) -> Result<(), String> {
        self.allowed_relays = normalize_allowed_relays(&self.allowed_relays, allow_loopback_http)?;
        if let Some(ref raw) = self.vapid_subject {
            self.vapid_subject = Some(validate_vapid_subject(raw)?);
        }
        Ok(())
    }
}


pub(crate) fn validate_push_settings_value(val: &Value) -> Result<(), String> {
    if val.is_null() {
        return Ok(());
    }
    let obj = val
        .as_object()
        .ok_or_else(|| "[ui.push] must be an object/table".to_string())?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "enabled" | "allowed_relays" | "vapid_subject") {
            return Err(format!("ui.push.{key}: unknown setting"));
        }
    }
    if let Some(en) = obj.get("enabled").filter(|v| !v.is_null()) {
        if !en.is_boolean() {
            return Err("ui.push.enabled must be a boolean".into());
        }
    }
    if let Some(ar) = obj.get("allowed_relays").filter(|v| !v.is_null()) {
        let arr = ar
            .as_array()
            .ok_or_else(|| "ui.push.allowed_relays must be an array of strings".to_string())?;
        let mut raw = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let s = item
                .as_str()
                .ok_or_else(|| format!("ui.push.allowed_relays[{idx}] must be a string"))?;
            raw.push(s.to_string());
        }
        normalize_allowed_relays(&raw, false)?;
    }
    if let Some(sub) = obj.get("vapid_subject").filter(|v| !v.is_null()) {
        let s = sub
            .as_str()
            .ok_or_else(|| "ui.push.vapid_subject must be a string".to_string())?;
        validate_vapid_subject(s)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidatedPushUrl {
    url: Url,
    origin: String,
}

fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let segs = v6.segments();
    if (segs[..6] == [0, 0, 0, 0, 0, 0] && (segs[6] != 0 || segs[7] > 1))
        || segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
        || segs[..6] == [0, 0, 0, 0, 0, 0xffff]
    {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if segs[..6] == [0, 0, 0, 0, 0xffff, 0] {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    None
}

fn is_blocked_probe_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let s0 = segs[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s0 & 0xfe00) == 0xfc00
                || (s0 & 0xffc0) == 0xfe80
                || (s0 & 0xffc0) == 0xfec0
                || segs[..4] == [0x0100, 0, 0, 0]
                || (s0 == 0x2001 && segs[1] == 0x0db8)
                || (s0 == 0x3fff && (segs[1] & 0xf000) == 0)
                || (s0 == 0x2001 && segs[1] == 0)
                || (s0 == 0x2001 && segs[1] == 0x0002 && segs[2] == 0)
                || (s0 == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || embedded_ipv4(v6).is_some_and(|v4| is_blocked_probe_ip(IpAddr::V4(v4)))
        }
    }
}

fn is_blocked_probe_host(host: &str) -> bool {
    let h = normalize_host(host);
    if h.is_empty() || is_loopback_host(&h) {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return is_blocked_probe_ip(ip);
    }
    if matches!(
        h.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return true;
    }
    !h.contains('.')
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".localdomain")
        || h.ends_with(".internal")
}

fn parse_and_validate_probe_url(raw: &str) -> Result<(Url, String, u16), String> {
    if !is_strict_https_url(raw) {
        return Err("probe URL must use strict https://".into());
    }
    let url = Url::parse(raw).map_err(|_| "probe URL is malformed".to_string())?;
    if url.scheme() != "https" {
        return Err("probe URL must use https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("probe URL must not embed credentials".into());
    }
    if url.fragment().is_some() {
        return Err("probe URL must not contain a fragment".into());
    }
    let host_raw = url.host_str().ok_or_else(|| "probe URL is missing a host".to_string())?;
    let host = normalize_host(host_raw);
    if is_blocked_probe_host(&host) {
        return Err("probe target host is loopback, private, internal, or metadata".into());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    if port == 0 {
        return Err("probe URL port must be non-zero".into());
    }
    Ok((url, host, port))
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn format_origin(scheme: &str, host: &str, port: u16) -> String {
    let default_port = if scheme == "https" { 443 } else { 80 };
    let host_fmt = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    if port == default_port {
        format!("{scheme}://{host_fmt}")
    } else {
        format!("{scheme}://{host_fmt}:{port}")
    }
}

fn has_bad_raw_url_chars(raw: &str) -> bool {
    raw.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\')
}

fn is_strict_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

fn parse_push_url(
    raw: &str,
    max_bytes: usize,
    allow_loopback_http: bool,
    label: &str,
) -> Result<ValidatedPushUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if trimmed.len() > max_bytes {
        return Err(format!("{label} exceeds {max_bytes} bytes"));
    }
    if has_bad_raw_url_chars(trimmed) {
        return Err(format!("{label} must not contain whitespace, control chars, or backslashes"));
    }

    if let Some(rest) = trimmed.strip_prefix("http://") {
        if !allow_loopback_http {
            return Err(format!("{label} must use https://"));
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(format!("{label} has invalid authority or embedded credentials"));
        }
        let url = Url::parse(trimmed).map_err(|_| format!("{label} is malformed"))?;
        if url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(format!("{label} must be a plain loopback http:// URL without credentials or fragment"));
        }
        let host_raw = url.host_str().ok_or_else(|| format!("{label} is missing a host"))?;
        let host = normalize_host(host_raw);
        if !is_strict_loopback_host(&host) {
            return Err(format!("{label} http:// is permitted only for loopback hosts in tests"));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        if port == 0 {
            return Err(format!("{label} port must be non-zero"));
        }
        let origin = format_origin("http", &host, port);
        return Ok(ValidatedPushUrl { url, origin });
    }

    let (url, host, port) = if trimmed.len() <= MAX_RELAY_URL_BYTES {
        parse_and_validate_probe_url(trimmed).map_err(|msg| format!("{label}: {msg}"))?
    } else {
        let Some(rest) = trimmed.strip_prefix("https://") else {
            return Err(format!("{label} must use strict https://"));
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.starts_with('.') || authority.contains('@') {
            return Err(format!("{label} has invalid authority or embedded credentials"));
        }
        let url = Url::parse(trimmed).map_err(|_| format!("{label} is malformed"))?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(format!("{label} must use https:// without credentials or fragment"));
        }
        let host_raw = url.host_str().ok_or_else(|| format!("{label} is missing a host"))?;
        let host = normalize_host(host_raw);
        if is_blocked_probe_host(&host) {
            return Err(format!("{label} host is loopback, private, internal, or metadata"));
        }
        let port = url.port_or_known_default().unwrap_or(443);
        if port == 0 {
            return Err(format!("{label} port must be non-zero"));
        }
        (url, host, port)
    };
    let origin = format_origin("https", &host, port);
    Ok(ValidatedPushUrl { url, origin })
}

/// Validates a production Web Push endpoint URL (strict HTTPS, zero private/loopback/metadata IPs).
pub fn validate_webpush_endpoint(raw: &str) -> Result<String, String> {
    Ok(validate_webpush_endpoint_with_opts(raw, false)?.url.to_string())
}

fn validate_webpush_endpoint_with_opts(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<ValidatedPushUrl, String> {
    parse_push_url(raw, MAX_WEBPUSH_ENDPOINT_BYTES, allow_loopback_http, "webpush endpoint")
}

/// Validates and canonicalizes a production push relay base URL (strict HTTPS, no query/fragment).
pub fn validate_relay_url(raw: &str) -> Result<String, String> {
    validate_relay_url_with_opts(raw, false)
}

fn validate_relay_url_with_opts(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<String, String> {
    let parsed = parse_push_url(raw, MAX_RELAY_URL_BYTES, allow_loopback_http, "relay_url")?;
    if parsed.url.query().is_some() || raw.contains('?') {
        return Err("relay_url must not contain a query string".into());
    }
    let raw_path = raw
        .trim()
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
        .unwrap_or("");
    if raw_path.contains("//") {
        return Err("relay_url path must not contain '//'".into());
    }
    for seg in raw_path.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err("relay_url path must not contain dot segments".into());
        }
    }
    let clean_path = parsed.url.path().trim_end_matches('/');
    if clean_path.is_empty() {
        Ok(parsed.origin)
    } else {
        Ok(format!("{}{clean_path}", parsed.origin))
    }
}

fn normalize_allowed_relays(
    raw: &[String],
    allow_loopback_http: bool,
) -> Result<Vec<String>, String> {
    if raw.len() > MAX_ALLOWED_RELAYS {
        return Err(format!(
            "ui.push.allowed_relays exceeds maximum of {MAX_ALLOWED_RELAYS} entries"
        ));
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let norm = validate_relay_url_with_opts(item, allow_loopback_http)
            .map_err(|e| format!("ui.push.allowed_relays[{idx}]: {e}"))?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}


fn is_valid_email_local(local: &str) -> bool {
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'=' | b'^'
                    | b'_' | b'`' | b'{' | b'|' | b'}' | b'~'
            )
    })
}

fn is_valid_email_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || is_blocked_probe_host(domain) {
        return false;
    }
    let mut labels = 0usize;
    for label in domain.split('.') {
        labels += 1;
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    labels >= 2
}

/// Validates and normalizes an RFC 8292 VAPID `sub` claim (`mailto:` or public `https://` URL).
pub fn validate_vapid_subject(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.push.vapid_subject must not be empty".into());
    }
    if trimmed.len() > MAX_VAPID_SUBJECT_BYTES {
        return Err(format!(
            "ui.push.vapid_subject exceeds {MAX_VAPID_SUBJECT_BYTES} bytes"
        ));
    }
    if has_bad_raw_url_chars(trimmed) {
        return Err(
            "ui.push.vapid_subject must not contain whitespace, control chars, or backslashes"
                .into(),
        );
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
        let addr = &trimmed[7..];
        let Some((local, domain_raw)) = addr.split_once('@') else {
            return Err("ui.push.vapid_subject mailto: must contain a single '@'".into());
        };
        if domain_raw.contains('@') {
            return Err("ui.push.vapid_subject mailto: must contain a single '@'".into());
        }
        let domain = domain_raw.to_ascii_lowercase();
        if !is_valid_email_local(local) || !is_valid_email_domain(&domain) {
            return Err("ui.push.vapid_subject mailto: address is invalid".into());
        }
        return Ok(format!("mailto:{local}@{domain}"));
    }
    let (url, _, _) = parse_and_validate_probe_url(trimmed)
        .map_err(|msg| format!("ui.push.vapid_subject must be mailto: or public https:// ({msg})"))?;
    Ok(url.to_string())
}

/// Validated, DNS-pinned outbound HTTPS `POST` request passed to a [`PushHttpsTransport`].
///
/// `url`, `headers`, and `body` may hold capability tokens, VAPID signatures, or
/// encrypted payloads and are redacted in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct PushHttpsRequest {
    /// Validated `https://` destination URL without embedded credentials or fragment.
    pub url: String,
    /// Normalized lowercase host (no IPv6 brackets or trailing dot) for TLS SNI and cert checks.
    pub host: String,
    /// Validated non-zero destination port.
    pub port: u16,
    /// Non-empty SSRF-validated socket addresses to dial strictly without DNS re-resolution.
    pub pinned_addrs: Vec<SocketAddr>,
    /// Request headers as lowercase `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Encoded request body bytes.
    pub body: Vec<u8>,
    /// Per-connection TCP/TLS connect timeout ceiling.
    pub connect_timeout: Duration,
    /// Total request deadline.
    pub timeout: Duration,
}

impl fmt::Debug for PushHttpsRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushHttpsRequest")
            .field("url", &REDACTED)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("pinned_addrs", &self.pinned_addrs)
            .field("headers", &REDACTED)
            .field("body", &REDACTED)
            .field("body_len", &self.body.len())
            .field("connect_timeout", &self.connect_timeout)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Minimal response head returned by a [`PushHttpsTransport`] `POST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushHttpsResponse {
    /// Raw HTTP status code (`100..=599`); `3xx` must be returned without following redirects.
    pub status: u16,
    /// Optional raw `Retry-After` header value (delta-seconds or HTTP-date).
    pub retry_after: Option<String>,
}

/// Secret-free failure returned by a [`PushHttpsTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushTransportError {
    /// Connect, TLS handshake, or response exceeded the deadline.
    Timeout,
    /// TLS verification, connection, protocol, or invalid-request failure.
    Transport,
}

/// Optional vendor-neutral outbound HTTPS transport for `[ui.push]` delivery.
///
/// Implementations must connect strictly to [`PushHttpsRequest::pinned_addrs`] without
/// re-resolving DNS, verify TLS certificates (and send SNI for DNS hosts) against
/// [`PushHttpsRequest::host`], never follow `3xx` redirects or downgrade to plaintext HTTP,
/// bound request timeouts and response reads, and never log URLs, headers, or bodies.
pub trait PushHttpsTransport: Send + Sync {
    fn post_pinned(
        &self,
        req: PushHttpsRequest,
    ) -> BoxFut<Result<PushHttpsResponse, PushTransportError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_ssrf_url_validation_matches_services_parity() {
        let hosts = [
            "",
            "localhost",
            "127.0.0.1",
            "::1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "metadata.google.internal",
            "metadata.goog",
            "foo.local",
            "foo.internal",
            "singlelabel",
            "push.example.com",
            "1.1.1.1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "64:ff9b::10.0.0.1",
        ];
        for h in hosts {
            assert_eq!(
                is_blocked_probe_host(h),
                impromptu_services::plugin_setup::is_blocked_probe_host(h),
                "host={h}"
            );
        }
        let urls = [
            "https://push.example.com/v1",
            "http://push.example.com/v1",
            "https://user:pass@push.example.com/v1",
            "https://push.example.com/v1#frag",
            "https://127.0.0.1/v1",
            "https://metadata.google.internal/v1",
            "https://push.example.com:0/v1",
        ];
        for u in urls {
            assert_eq!(
                parse_and_validate_probe_url(u),
                impromptu_services::plugin_setup::parse_and_validate_probe_url(u),
                "url={u}"
            );
        }
        assert_eq!(
            validate_relay_url("https://push.example.com/relay/").unwrap(),
            "https://push.example.com/relay"
        );
        assert!(validate_relay_url("https://push.example.com/relay?x=1").is_err());
        assert_eq!(
            validate_vapid_subject("mailto:ops@Example.COM").unwrap(),
            "mailto:ops@example.com"
        );
    }
}
