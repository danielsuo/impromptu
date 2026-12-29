//! SSRF-hardened, DNS-pinned, streaming-bounded HTTP fetcher for the Flywheel ecosystem audit.
//!
//! Self-contained inside `packages/flywheel` (zero `impromptu_media` or `impromptu_net` crate dep)
//! to honor `l2_sibling_dep_edges = 0`, reusing `crate::leak_guard` IP classification and
//! `impromptu_core::pkg::runtime::is_loopback_host`.

use super::{
    EcosystemError, EcosystemFeedFormat, EcosystemSourceConfig, MAX_RESPONSE_BYTES_CAP,
};
use crate::leak_guard::{canonical_ip_addr, embedded_transition_ipv4, is_private_or_loopback_ip};
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use flate2::read::GzDecoder;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::BoxFut;
use reqwest::dns::{Addrs as DnsAddrs, Name as DnsName, Resolve as DnsResolve, Resolving};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, ETAG, IF_MODIFIED_SINCE,
    IF_NONE_MATCH, LAST_MODIFIED, LOCATION, RETRY_AFTER, USER_AGENT,
};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_MAX_REDIRECTS: usize = 3;
pub const MAX_CONDITIONAL_HEADER_BYTES: usize = 512;
pub const MAX_RETRY_AFTER_SECS: u64 = 86_400;
pub const MAX_URL_BYTES: usize = 2_048;
const ECOSYSTEM_USER_AGENT: &str = "impromptu-flywheel-ecosystem-audit/0.1";
const ACCEPT_GITHUB_JSON: &str = "application/vnd.github+json, application/json";
const ACCEPT_ATOM_RSS: &str = "application/atom+xml, application/rss+xml, application/xml, text/xml";
const AWS_IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Pluggable async DNS lookup function (defaults to `tokio::net::lookup_host`).
pub type EcosystemDnsLookupFn =
    Arc<dyn Fn(&str, u16) -> BoxFut<Result<Vec<SocketAddr>, String>> + Send + Sync>;

/// Outbound network policy for [`SafeEcosystemHttp`].
///
/// `allow_http_loopback` is intentionally absent from `EcosystemAuditConfig` so production TOML/JSON
/// configs can never enable plaintext or loopback fetches; only explicit Rust callers (such as
/// offline test harnesses) can construct [`EcosystemFetchPolicy::loopback_for_tests`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcosystemFetchPolicy {
    pub allow_http_loopback: bool,
    pub max_redirects: usize,
}

impl Default for EcosystemFetchPolicy {
    fn default() -> Self {
        Self {
            allow_http_loopback: false,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }
}

impl EcosystemFetchPolicy {
    /// Strict production policy (`https://` only, zero loopback/private/metadata IPs, max 3 hops).
    pub const fn strict() -> Self {
        Self {
            allow_http_loopback: false,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }

    /// Permits `http://` strictly to literal loopback hosts (`127.0.0.1`, `::1`, `localhost`) whose
    /// resolved addresses are all loopback. Private RFC1918, metadata, and non-loopback `http://`
    /// targets remain blocked.
    pub const fn loopback_for_tests() -> Self {
        Self {
            allow_http_loopback: true,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }
}

/// One bounded, conditional HTTP GET request issued by the ecosystem audit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EcosystemFetchRequest {
    pub url: String,
    pub format: EcosystemFeedFormat,
    pub max_response_bytes: usize,
    pub timeout: Duration,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub now_ms: i64,
}

/// Bounded HTTP response returned by an [`EcosystemFeedFetcher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EcosystemFetchResponse {
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Ok {
        body: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// Abstraction over outbound feed fetching for deterministic offline tests and custom transports.
#[async_trait]
pub trait EcosystemFeedFetcher: Send + Sync {
    /// Whether this fetcher permits `http://` to literal loopback hosts during URL validation.
    fn allow_http_loopback(&self) -> bool {
        false
    }

    /// Fetches `req.url` honoring `max_response_bytes`, `timeout`, and conditional headers.
    async fn fetch(
        &self,
        req: &EcosystemFetchRequest,
    ) -> Result<EcosystemFetchResponse, EcosystemError>;
}

/// DNS resolver pinned strictly to the single validated host and its pre-checked socket addresses.
struct PinnedOnlyResolver {
    host: String,
    addrs: Vec<SocketAddr>,
}

impl DnsResolve for PinnedOnlyResolver {
    fn resolve(&self, name: DnsName) -> Resolving {
        let candidate = normalize_host(name.as_str());
        let matched = candidate == self.host;
        let addrs = self.addrs.clone();
        let raw_name = name.as_str().to_string();
        let expected = self.host.clone();
        Box::pin(async move {
            if matched {
                let iter: DnsAddrs = Box::new(addrs.into_iter());
                Ok(iter)
            } else {
                Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "unpinned DNS lookup blocked for '{raw_name}' (expected '{expected}')"
                    ),
                )) as Box<dyn std::error::Error + Send + Sync>)
            }
        })
    }
}

/// Default SSRF-hardened, DNS-pinned `reqwest` fetcher.
#[derive(Clone)]
pub struct SafeEcosystemHttp {
    policy: EcosystemFetchPolicy,
    dns_lookup: Option<EcosystemDnsLookupFn>,
}

impl Default for SafeEcosystemHttp {
    fn default() -> Self {
        Self::new(EcosystemFetchPolicy::strict())
    }
}

impl SafeEcosystemHttp {
    pub fn new(policy: EcosystemFetchPolicy) -> Self {
        Self {
            policy,
            dns_lookup: None,
        }
    }

    /// Overrides DNS resolution (used in deterministic offline SSRF/DNS-rebinding tests).
    pub fn with_dns_lookup(mut self, lookup: EcosystemDnsLookupFn) -> Self {
        self.dns_lookup = Some(lookup);
        self
    }

    async fn validate_and_resolve_hop(
        &self,
        raw_url: &str,
    ) -> Result<(Url, String, Vec<SocketAddr>), EcosystemError> {
        let parsed = validate_feed_url(raw_url, self.policy.allow_http_loopback)?;
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| EcosystemError::SsrfBlocked(format!("missing host in '{raw_url}'")))?;
        let host = normalize_host(raw_host);
        let port = parsed.port_or_known_default().ok_or_else(|| {
            EcosystemError::SsrfBlocked(format!("missing default port for '{raw_url}'"))
        })?;
        // Only a literal loopback hostname under `allow_http_loopback` may resolve to loopback IPs;
        // external domain names resolving to 127.0.0.1 are always blocked (DNS-rebinding defense).
        let allow_loopback_ip = self.policy.allow_http_loopback && is_plain_loopback_host(&host);

        if let Ok(ip) = host.parse::<IpAddr>() {
            check_ip(ip, allow_loopback_ip)?;
            return Ok((parsed, host, vec![SocketAddr::new(ip, port)]));
        }

        let resolved: Vec<SocketAddr> = match &self.dns_lookup {
            Some(lookup) => lookup(&host, port)
                .await
                .map_err(|e| EcosystemError::Transport(format!("DNS lookup failed for '{host}': {e}")))?,
            None => tokio::net::lookup_host((host.as_str(), port))
                .await
                .map_err(|e| EcosystemError::Transport(format!("DNS lookup failed for '{host}': {e}")))?
                .collect(),
        };
        if resolved.is_empty() {
            return Err(EcosystemError::Transport(format!(
                "DNS lookup returned zero addresses for '{host}'"
            )));
        }
        for addr in &resolved {
            check_ip(addr.ip(), allow_loopback_ip)?;
        }
        Ok((parsed, host, resolved))
    }

    async fn fetch_inner(
        &self,
        req: &EcosystemFetchRequest,
        max_bytes: usize,
        timeout: Duration,
        timeout_secs: u64,
    ) -> Result<EcosystemFetchResponse, EcosystemError> {
        let initial_url = validate_feed_url(&req.url, self.policy.allow_http_loopback)?;
        let mut current = req.url.trim().to_string();
        let mut hops = 0usize;
        let accept = match req.format {
            EcosystemFeedFormat::AtomRss => ACCEPT_ATOM_RSS,
            EcosystemFeedFormat::GithubReleasesJson | EcosystemFeedFormat::GithubSearchJson => {
                ACCEPT_GITHUB_JSON
            }
        };
        let safe_etag = req.etag.as_deref().and_then(sanitize_conditional_header);
        let safe_last_mod = req
            .last_modified
            .as_deref()
            .and_then(sanitize_conditional_header);

        loop {
            let (parsed, host, addrs) = self.validate_and_resolve_hop(&current).await?;
            if hops > 0 && initial_url.scheme() == "https" && parsed.scheme() != "https" {
                return Err(EcosystemError::SsrfBlocked(format!(
                    "blocked https-to-{} redirect downgrade to '{current}'",
                    parsed.scheme()
                )));
            }

            let client = reqwest::Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(timeout)
                .timeout(timeout)
                .dns_resolver(Arc::new(PinnedOnlyResolver { host, addrs }))
                .build()
                .map_err(|e| EcosystemError::Transport(format!("build HTTP client: {e}")))?;

            let mut builder = client
                .get(parsed.as_str())
                .header(USER_AGENT, ECOSYSTEM_USER_AGENT)
                .header(ACCEPT, accept)
                .header(ACCEPT_ENCODING, "gzip, identity");

            // Never leak or capture conditional validators across cross-origin redirects.
            let is_same_origin = hops == 0 || same_origin(&initial_url, &parsed);
            if is_same_origin {
                if let Some(ref etag) = safe_etag {
                    builder = builder.header(IF_NONE_MATCH, etag);
                }
                if let Some(ref lm) = safe_last_mod {
                    builder = builder.header(IF_MODIFIED_SINCE, lm);
                }
            }

            let mut resp = builder.send().await.map_err(|e| {
                if e.is_timeout() {
                    EcosystemError::Timeout { timeout_secs }
                } else {
                    EcosystemError::Transport(format!("GET '{current}' failed: {e}"))
                }
            })?;
            let status = resp.status();

            if is_redirect_status(status) {
                if hops >= self.policy.max_redirects {
                    return Err(EcosystemError::SsrfBlocked(format!(
                        "exceeded max redirect hops ({}) from '{}'",
                        self.policy.max_redirects, req.url
                    )));
                }
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| EcosystemError::HttpStatus {
                        status: status.as_u16(),
                        retry_after_secs: None,
                        message: format!("redirect {} missing Location header", status.as_u16()),
                    })?;
                let next_url = parsed.join(loc).map_err(|e| {
                    EcosystemError::SsrfBlocked(format!("invalid redirect Location: {e}"))
                })?;
                current = next_url.to_string();
                hops += 1;
                continue;
            }

            let (etag, last_modified) = if is_same_origin {
                (
                    resp.headers()
                        .get(ETAG)
                        .and_then(|v| v.to_str().ok())
                        .and_then(sanitize_conditional_header),
                    resp.headers()
                        .get(LAST_MODIFIED)
                        .and_then(|v| v.to_str().ok())
                        .and_then(sanitize_conditional_header),
                )
            } else {
                (None, None)
            };

            if status == StatusCode::NOT_MODIFIED {
                return Ok(EcosystemFetchResponse::NotModified {
                    etag,
                    last_modified,
                });
            }

            if !status.is_success() {
                let retry_after_secs = if matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS
                        | StatusCode::SERVICE_UNAVAILABLE
                        | StatusCode::FORBIDDEN
                ) {
                    resp.headers()
                        .get(RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|raw| parse_retry_after_secs(raw, req.now_ms))
                } else {
                    None
                };
                return Err(EcosystemError::HttpStatus {
                    status: status.as_u16(),
                    retry_after_secs,
                    message: format!("HTTP {} from '{current}'", status.as_u16()),
                });
            }

            if let Some(cl) = resp
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                if cl > max_bytes as u64 {
                    return Err(EcosystemError::SizeLimitExceeded {
                        max_bytes,
                        message: format!(
                            "Content-Length ({cl} bytes) exceeds cap ({max_bytes} bytes)"
                        ),
                    });
                }
            }

            let content_encoding = extract_single_content_encoding(resp.headers())?;

            let mut raw = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| {
                if e.is_timeout() {
                    EcosystemError::Timeout { timeout_secs }
                } else {
                    EcosystemError::Transport(format!("stream read '{current}' failed: {e}"))
                }
            })? {
                if raw.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(EcosystemError::SizeLimitExceeded {
                        max_bytes,
                        message: format!("response body exceeded {max_bytes} byte cap"),
                    });
                }
                raw.extend_from_slice(&chunk);
            }

            let body = decode_bounded_body(raw, content_encoding.as_deref(), max_bytes)?;
            return Ok(EcosystemFetchResponse::Ok {
                body,
                etag,
                last_modified,
            });
        }
    }
}

#[async_trait]
impl EcosystemFeedFetcher for SafeEcosystemHttp {
    fn allow_http_loopback(&self) -> bool {
        self.policy.allow_http_loopback
    }

    async fn fetch(
        &self,
        req: &EcosystemFetchRequest,
    ) -> Result<EcosystemFetchResponse, EcosystemError> {
        if req.max_response_bytes == 0 || req.max_response_bytes > MAX_RESPONSE_BYTES_CAP {
            return Err(EcosystemError::InvalidConfig(format!(
                "max_response_bytes ({}) must be in 1..={MAX_RESPONSE_BYTES_CAP}",
                req.max_response_bytes
            )));
        }
        let timeout = if req.timeout.is_zero() {
            Duration::from_secs(1)
        } else {
            req.timeout
        };
        let timeout_secs = timeout.as_secs().max(1);
        match tokio::time::timeout(
            timeout,
            self.fetch_inner(req, req.max_response_bytes, timeout, timeout_secs),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(EcosystemError::Timeout { timeout_secs }),
        }
    }
}

/// Normalizes a hostname for SSRF checks (strips brackets and trailing dots, ASCII-lowercases).
pub(crate) fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn is_plain_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn is_metadata_ip(ip: IpAddr) -> bool {
    match canonical_ip_addr(ip) {
        IpAddr::V4(v4) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => {
            v6 == AWS_IPV6_METADATA
                || embedded_transition_ipv4(v6).is_some_and(|v4| is_metadata_ip(IpAddr::V4(v4)))
        }
    }
}

fn is_metadata_host(host: &str) -> bool {
    if matches!(
        host,
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(is_metadata_ip)
}

fn is_private_or_loopback_host(host: &str) -> bool {
    is_loopback_host(host)
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.parse::<IpAddr>().is_ok_and(is_private_or_loopback_ip)
}

fn check_ip(ip: IpAddr, allow_loopback: bool) -> Result<(), EcosystemError> {
    let canonical = canonical_ip_addr(ip);
    if is_metadata_ip(canonical) {
        return Err(EcosystemError::SsrfBlocked(format!(
            "blocked cloud metadata IP '{canonical}'"
        )));
    }
    if allow_loopback && canonical.is_loopback() {
        return Ok(());
    }
    if is_private_or_loopback_ip(canonical) {
        return Err(EcosystemError::SsrfBlocked(format!(
            "blocked private/loopback IP '{canonical}'"
        )));
    }
    Ok(())
}

/// Validates a feed or item URL against scheme, userinfo, length, and SSRF host/IP rules.
pub fn validate_feed_url(raw: &str, allow_http_loopback: bool) -> Result<Url, EcosystemError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EcosystemError::SsrfBlocked("URL must not be empty".into()));
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err(EcosystemError::SsrfBlocked(format!(
            "URL exceeds {MAX_URL_BYTES} byte limit"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(EcosystemError::SsrfBlocked(
            "URL must not contain whitespace or control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| EcosystemError::SsrfBlocked(format!("invalid URL '{trimmed}': {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(EcosystemError::SsrfBlocked(
            "URL must not contain embedded userinfo/credentials".into(),
        ));
    }
    let raw_host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| EcosystemError::SsrfBlocked(format!("URL '{trimmed}' is missing a host")))?;
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return Err(EcosystemError::SsrfBlocked(format!(
            "URL '{trimmed}' has an empty host"
        )));
    }

    let scheme = parsed.scheme();
    let is_allowed_loopback = allow_http_loopback && is_plain_loopback_host(&host);
    match scheme {
        "https" => {}
        "http" if is_allowed_loopback => {}
        other => {
            return Err(EcosystemError::SsrfBlocked(format!(
                "URL scheme '{other}://' rejected: only https:// is allowed"
            )));
        }
    }

    if is_metadata_host(&host) {
        return Err(EcosystemError::SsrfBlocked(format!(
            "blocked cloud metadata host '{host}'"
        )));
    }
    if !is_allowed_loopback && is_private_or_loopback_host(&host) {
        return Err(EcosystemError::SsrfBlocked(format!(
            "blocked private/loopback host '{host}'"
        )));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        check_ip(ip, is_allowed_loopback)?;
    }
    Ok(parsed)
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(normalize_host) == b.host_str().map(normalize_host)
        && a.port_or_known_default() == b.port_or_known_default()
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Validates and bounds an `ETag` or `Last-Modified` header value (printable ASCII, `<= 512 B`).
pub fn sanitize_conditional_header(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CONDITIONAL_HEADER_BYTES {
        return None;
    }
    if !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Parses an HTTP `Retry-After` header (delta-seconds or RFC 2822 HTTP-date), capped to 24h.
pub fn parse_retry_after_secs(raw: &str, now_ms: i64) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.clamp(1, MAX_RETRY_AFTER_SECS));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let now_secs = now_ms.div_euclid(1_000);
        let diff = dt.timestamp().saturating_sub(now_secs);
        if diff > 0 {
            return Some((diff as u64).clamp(1, MAX_RETRY_AFTER_SECS));
        }
        return Some(60);
    }
    None
}

fn extract_single_content_encoding(
    headers: &reqwest::header::HeaderMap,
) -> Result<Option<String>, EcosystemError> {
    let mut seen: Option<String> = None;
    for val in headers.get_all(CONTENT_ENCODING) {
        let s = val.to_str().map_err(|_| {
            EcosystemError::UnsupportedEncoding("non-ASCII Content-Encoding header".into())
        })?;
        let norm = s.trim().to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        if norm.contains(',') || seen.is_some() {
            return Err(EcosystemError::UnsupportedEncoding(format!(
                "chained Content-Encoding rejected: '{norm}'"
            )));
        }
        if !matches!(norm.as_str(), "identity" | "gzip" | "x-gzip") {
            return Err(EcosystemError::UnsupportedEncoding(format!(
                "unsupported Content-Encoding '{norm}'"
            )));
        }
        seen = Some(norm);
    }
    Ok(seen)
}

/// Decompresses a single `gzip` response body strictly bounded by `max_bytes`, rejecting chained
/// or unknown encodings (`br`, `zstd`, `deflate`, `gzip, gzip`).
pub fn decode_bounded_body(
    raw: Vec<u8>,
    encoding: Option<&str>,
    max_bytes: usize,
) -> Result<Vec<u8>, EcosystemError> {
    if raw.len() > max_bytes {
        return Err(EcosystemError::SizeLimitExceeded {
            max_bytes,
            message: format!("response body exceeded {max_bytes} byte cap"),
        });
    }
    let enc = encoding.unwrap_or("").trim().to_ascii_lowercase();
    if enc.is_empty() || enc == "identity" {
        return Ok(raw);
    }
    if enc != "gzip" && enc != "x-gzip" {
        return Err(EcosystemError::UnsupportedEncoding(format!(
            "unsupported Content-Encoding '{enc}'"
        )));
    }
    let cap = (max_bytes as u64).saturating_add(1);
    let mut out = Vec::new();
    GzDecoder::new(raw.as_slice())
        .take(cap)
        .read_to_end(&mut out)
        .map_err(|e| EcosystemError::Parse(format!("invalid gzip response body: {e}")))?;
    if out.len() > max_bytes {
        return Err(EcosystemError::SizeLimitExceeded {
            max_bytes,
            message: format!("decompressed response body exceeded {max_bytes} byte cap"),
        });
    }
    Ok(out)
}

/// Builds the effective request URL for `source`.
///
/// For [`EcosystemFeedFormat::GithubSearchJson`], appends `created:>=YYYY-MM-DD` (from
/// `max_age_days`) and `stars:>=N` (from `min_stars`) to an existing `q` parameter when those
/// qualifiers are not already present. Both filters are still enforced strictly after parsing.
pub fn build_request_url(
    source: &EcosystemSourceConfig,
    now_ms: i64,
    allow_http_loopback: bool,
) -> Result<String, EcosystemError> {
    let mut url = validate_feed_url(&source.url, allow_http_loopback)?;
    if source.format != EcosystemFeedFormat::GithubSearchJson {
        return Ok(url.to_string());
    }
    if source.max_age_days.is_none() && source.min_stars.is_none_or(|s| s == 0) {
        return Ok(url.to_string());
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if !pairs.iter().any(|(k, _)| k == "q") {
        return Ok(url.to_string());
    }

    let cutoff_date = source.max_age_days.and_then(|days| {
        let cutoff_ms = now_ms.saturating_sub(i64::from(days).saturating_mul(86_400_000));
        Utc.timestamp_millis_opt(cutoff_ms)
            .single()
            .map(|dt| dt.format("%Y-%m-%d").to_string())
    });

    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        for (k, mut v) in pairs {
            if k == "q" {
                let low = v.to_ascii_lowercase();
                if let Some(ref date) = cutoff_date {
                    if !low.contains("created:") {
                        if !v.trim().is_empty() {
                            v.push(' ');
                        }
                        v.push_str(&format!("created:>={date}"));
                    }
                }
                if let Some(stars) = source.min_stars.filter(|&s| s > 0) {
                    if !low.contains("stars:") {
                        if !v.trim().is_empty() {
                            v.push(' ');
                        }
                        v.push_str(&format!("stars:>={stars}"));
                    }
                }
            }
            qp.append_pair(&k, &v);
        }
    }
    Ok(url.to_string())
}
