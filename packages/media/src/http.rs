//! SSRF-hardened, DNS-pinned, streaming-bounded HTTP fetcher for untrusted external media.

use chrono::DateTime;
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::BoxFut;
use reqwest::dns::{Addrs as DnsAddrs, Name as DnsName, Resolve as DnsResolve, Resolving};
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH,
    LAST_MODIFIED, LOCATION, RETRY_AFTER, USER_AGENT,
};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Self-contained SSRF host/CIDR/metadata policy for Flywheel Media (zero `impromptu_net` crate dep).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaNetPolicy {
    pub deny_private_cidrs: bool,
    pub deny_metadata: bool,
    pub allow_hosts: Vec<String>,
    pub deny_hosts: Vec<String>,
}

impl Default for MediaNetPolicy {
    fn default() -> Self {
        Self {
            deny_private_cidrs: true,
            deny_metadata: true,
            allow_hosts: Vec::new(),
            deny_hosts: Vec::new(),
        }
    }
}

impl MediaNetPolicy {
    pub fn with_allow_hosts<I: IntoIterator<Item = S>, S: Into<String>>(mut self, hosts: I) -> Self {
        self.allow_hosts = hosts.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_deny_hosts<I: IntoIterator<Item = S>, S: Into<String>>(mut self, hosts: I) -> Self {
        self.deny_hosts = hosts.into_iter().map(Into::into).collect();
        self
    }

    pub fn check_host(&self, raw_host: &str) -> Result<(), String> {
        let host = normalize_host(raw_host);
        for pat in &self.deny_hosts {
            if host_matches(&host, pat) {
                return Err(format!(
                    "MediaNetPolicy blocked outbound host '{host}' (matched deny_hosts '{pat}')"
                ));
            }
        }
        if self.deny_metadata && is_metadata_host(&host) {
            return Err(format!(
                "MediaNetPolicy blocked cloud metadata endpoint '{host}' (SSRF protection)"
            ));
        }
        let active_allows: Vec<&str> = self
            .allow_hosts
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        let explicitly_allowed = active_allows.iter().any(|pat| host_matches(&host, pat));
        if !active_allows.is_empty() && !explicitly_allowed {
            return Err(format!(
                "MediaNetPolicy blocked outbound host '{host}': not in allow_hosts"
            ));
        }
        if self.deny_private_cidrs && !explicitly_allowed && is_private_or_loopback_host(&host) {
            return Err(format!(
                "MediaNetPolicy blocked private/loopback host '{host}' (SSRF protection)"
            ));
        }
        Ok(())
    }

    pub fn check_ip(&self, ip: IpAddr) -> Result<(), String> {
        let canonical = canonical_ip_addr(ip);
        let canonical_str = canonical.to_string();
        let raw_str = ip.to_string();
        let embedded_str = match canonical {
            IpAddr::V6(v6) => embedded_transition_ipv4(v6).map(|v4| v4.to_string()),
            IpAddr::V4(_) => None,
        };
        for pat in &self.deny_hosts {
            if host_matches(&canonical_str, pat)
                || host_matches(&raw_str, pat)
                || embedded_str.as_deref().is_some_and(|emb| host_matches(emb, pat))
            {
                return Err(format!(
                    "MediaNetPolicy blocked outbound IP '{canonical_str}' (matched deny_hosts '{pat}')"
                ));
            }
        }
        if self.deny_metadata && is_metadata_ip(canonical) {
            return Err(format!(
                "MediaNetPolicy blocked cloud metadata IP '{canonical_str}' (SSRF protection)"
            ));
        }
        let ip_explicitly_allowed = self.allow_hosts.iter().any(|pat| {
            let norm = normalize_host(pat);
            !norm.is_empty() && canonical_ip(&norm) == Some(canonical)
        });
        if self.deny_private_cidrs && !ip_explicitly_allowed && is_private_or_loopback_ip(canonical)
        {
            return Err(format!(
                "MediaNetPolicy blocked private/loopback IP '{canonical_str}' (SSRF protection)"
            ));
        }
        Ok(())
    }

    pub async fn resolve_and_check_host(
        &self,
        raw_host: &str,
        port: u16,
    ) -> Result<Vec<SocketAddr>, String> {
        let host = normalize_host(raw_host);
        self.check_host(&host)?;
        if let Ok(ip) = host.parse::<IpAddr>() {
            self.check_ip(ip)?;
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
            .collect();
        if resolved.is_empty() {
            return Err(format!("DNS resolution returned zero addresses for '{host}'"));
        }
        for addr in &resolved {
            self.check_ip(addr.ip())?;
        }
        Ok(resolved)
    }
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let pat = normalize_host(pattern);
    if pat.is_empty() {
        return false;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        !suffix.is_empty()
            && host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == pat
    }
}

pub(crate) fn canonical_ip_addr(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let segs = v6.segments();
                if segs[..6] == [0, 0, 0, 0, 0, 0] && !matches!((segs[6], segs[7]), (0, 0) | (0, 1))
                {
                    let hi = segs[6].to_be_bytes();
                    let lo = segs[7].to_be_bytes();
                    IpAddr::V4(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]))
                } else {
                    IpAddr::V6(v6)
                }
            }
        },
        v4 => v4,
    }
}

pub(crate) fn embedded_transition_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let segs = v6.segments();
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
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

fn canonical_ip(host: &str) -> Option<IpAddr> {
    host.parse::<IpAddr>().ok().map(canonical_ip_addr)
}

fn is_metadata_ip(ip: IpAddr) -> bool {
    match canonical_ip_addr(ip) {
        IpAddr::V4(v4) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => {
            v6 == "fd00:ec2::254".parse::<Ipv6Addr>().expect("valid ipv6")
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
    canonical_ip(host).is_some_and(is_metadata_ip)
}

pub(crate) fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
    match canonical_ip_addr(ip) {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 198 && (b == 18 || b == 19))
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let seg0 = segs[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xffc0) == 0xfec0
                || segs[..4] == [0x0100, 0, 0, 0]
                || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
                || embedded_transition_ipv4(v6)
                    .is_some_and(|v4| is_private_or_loopback_ip(IpAddr::V4(v4)))
        }
    }
}

fn is_private_or_loopback_host(host: &str) -> bool {
    if is_loopback_host(host) || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    canonical_ip(host).is_some_and(is_private_or_loopback_ip)
}

struct PinnedOnlyResolver {
    host: String,
    addrs: Vec<SocketAddr>,
}

impl DnsResolve for PinnedOnlyResolver {
    fn resolve(&self, name: DnsName) -> Resolving {
        let candidate = name.as_str().trim_end_matches('.').to_ascii_lowercase();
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

#[derive(Clone, Debug)]
pub struct HttpRequestBudget {
    used: Arc<AtomicUsize>,
    max: usize,
}

impl HttpRequestBudget {
    pub fn new(max: usize) -> Self {
        Self {
            used: Arc::new(AtomicUsize::new(0)),
            max: max.max(1),
        }
    }

    pub fn try_consume(&self) -> Result<(), MediaHttpError> {
        loop {
            let cur = self.used.load(Ordering::Acquire);
            if cur >= self.max {
                return Err(MediaHttpError::policy(format!(
                    "HTTP request budget exceeded ({cur}/{})",
                    self.max
                )));
            }
            if self
                .used
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(());
            }
        }
    }

    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

pub const MEDIA_USER_AGENT: &str = "impromptu-flywheel-media/0.1";
pub const DEFAULT_MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_MAX_ARTICLE_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_REDIRECTS: usize = 5;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_TEXT_TIMEOUT_SECS: u64 = 20;
pub const DEFAULT_AUDIO_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_PER_HOST_CONCURRENCY: usize = 2;

pub type DnsLookupFn =
    Arc<dyn Fn(&str, u16) -> BoxFut<Result<Vec<SocketAddr>, String>> + Send + Sync>;

#[derive(Clone)]
pub struct SafeMediaHttpConfig {
    pub safe_net: MediaNetPolicy,
    pub allow_http_loopback: bool,
    pub max_redirects: usize,
    pub connect_timeout: Duration,
    pub text_timeout: Duration,
    pub audio_timeout: Duration,
    pub per_host_concurrency: usize,
}

impl Default for SafeMediaHttpConfig {
    fn default() -> Self {
        Self {
            safe_net: MediaNetPolicy::default(),
            allow_http_loopback: false,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            text_timeout: Duration::from_secs(DEFAULT_TEXT_TIMEOUT_SECS),
            audio_timeout: Duration::from_secs(DEFAULT_AUDIO_TIMEOUT_SECS),
            per_host_concurrency: DEFAULT_PER_HOST_CONCURRENCY,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MediaFetchOpts {
    pub max_bytes: usize,
    pub timeout: Duration,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Default for MediaFetchOpts {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_ARTICLE_BYTES,
            timeout: Duration::from_secs(DEFAULT_TEXT_TIMEOUT_SECS),
            etag: None,
            last_modified: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaHttpResponse {
    NotModified,
    Ok {
        final_url: String,
        status: u16,
        content_type: Option<String>,
        etag: Option<String>,
        last_modified: Option<String>,
        body: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaHttpError {
    pub message: String,
    pub status: Option<u16>,
    pub retry_after_secs: Option<u64>,
    pub is_ssrf_or_policy: bool,
    pub is_size_limit: bool,
}

impl std::fmt::Display for MediaHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MediaHttpError {}

impl MediaHttpError {
    pub fn policy(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            status: None,
            retry_after_secs: None,
            is_ssrf_or_policy: true,
            is_size_limit: false,
        }
    }

    pub fn size_limit(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            status: None,
            retry_after_secs: None,
            is_ssrf_or_policy: false,
            is_size_limit: true,
        }
    }

    pub fn transport(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            status: None,
            retry_after_secs: None,
            is_ssrf_or_policy: false,
            is_size_limit: false,
        }
    }

    pub fn http_status(status: u16, retry_after_secs: Option<u64>, msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            status: Some(status),
            retry_after_secs,
            is_ssrf_or_policy: false,
            is_size_limit: false,
        }
    }
}

#[derive(Clone)]
pub struct SafeMediaHttp {
    cfg: SafeMediaHttpConfig,
    dns_override: Option<DnsLookupFn>,
    request_budget: Option<HttpRequestBudget>,
    host_semaphores: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
}

impl SafeMediaHttp {
    pub fn new(cfg: SafeMediaHttpConfig) -> Self {
        Self {
            cfg,
            dns_override: None,
            request_budget: None,
            host_semaphores: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_default_policy() -> Self {
        Self::new(SafeMediaHttpConfig::default())
    }

    /// Test helper enabling `http://127.0.0.1` / `http://[::1]` / `http://localhost` ONLY for
    /// explicitly allowlisted loopback hosts while keeping private CIDRs, NAT64, IPv4-mapped IPv6,
    /// metadata hosts, and non-HTTP schemes strictly blocked.
    pub fn for_test<I, S>(allow_hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new(SafeMediaHttpConfig {
            safe_net: MediaNetPolicy::default().with_allow_hosts(allow_hosts),
            allow_http_loopback: true,
            ..SafeMediaHttpConfig::default()
        })
    }

    pub fn with_dns_lookup(mut self, resolver: DnsLookupFn) -> Self {
        self.dns_override = Some(resolver);
        self
    }

    pub fn with_request_budget(mut self, budget: HttpRequestBudget) -> Self {
        self.request_budget = Some(budget);
        self
    }

    pub fn config(&self) -> &SafeMediaHttpConfig {
        &self.cfg
    }

    fn host_semaphore(&self, host: &str) -> Arc<Semaphore> {
        let key = host.trim().to_ascii_lowercase();
        let mut guard = self.host_semaphores.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(Semaphore::new(self.cfg.per_host_concurrency.max(1))))
            .clone()
    }

    async fn validate_and_resolve_hop(
        &self,
        raw_url: &str,
    ) -> Result<(Url, String, Vec<SocketAddr>), MediaHttpError> {
        let trimmed = raw_url.trim();
        let mut parsed = Url::parse(trimmed)
            .map_err(|e| MediaHttpError::policy(format!("invalid URL '{trimmed}': {e}")))?;

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(MediaHttpError::policy(format!(
                "URL userinfo credentials rejected: '{trimmed}'"
            )));
        }

        let raw_host = parsed
            .host_str()
            .ok_or_else(|| MediaHttpError::policy(format!("hostless URL rejected: '{trimmed}'")))?;
        let host = raw_host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host.is_empty() {
            return Err(MediaHttpError::policy(format!("empty host rejected: '{trimmed}'")));
        }
        if raw_host.ends_with('.') && host.parse::<IpAddr>().is_err() {
            parsed
                .set_host(Some(&host))
                .map_err(|e| MediaHttpError::policy(format!("normalize host '{host}': {e}")))?;
        }
        let target_url = parsed.as_str();

        match parsed.scheme() {
            "https" => {}
            "http" if self.cfg.allow_http_loopback && is_plain_loopback_host(&host) => {}
            "http" => {
                return Err(MediaHttpError::policy(format!(
                    "insecure http:// scheme rejected for non-test host '{host}' (https:// required)"
                )));
            }
            other => {
                return Err(MediaHttpError::policy(format!(
                    "unsupported URL scheme '{other}' rejected (https:// required)"
                )));
            }
        }

        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| MediaHttpError::policy(format!("missing port in '{target_url}'")))?;
        let addrs = if let Some(ref resolver) = self.dns_override {
            self.cfg
                .safe_net
                .check_host(&host)
                .map_err(MediaHttpError::policy)?;
            let resolved = if let Ok(ip) = host.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, port)]
            } else {
                (resolver)(&host, port)
                    .await
                    .map_err(MediaHttpError::policy)?
            };
            if resolved.is_empty() {
                return Err(MediaHttpError::policy(format!(
                    "DNS resolution returned zero addresses for '{host}'"
                )));
            }
            for addr in &resolved {
                self.cfg
                    .safe_net
                    .check_ip(addr.ip())
                    .map_err(MediaHttpError::policy)?;
            }
            resolved
        } else {
            self.cfg
                .safe_net
                .resolve_and_check_host(&host, port)
                .await
                .map_err(MediaHttpError::policy)?
        };

        Ok((parsed, host, addrs))
    }

    pub async fn get_bytes(
        &self,
        url: &str,
        opts: &MediaFetchOpts,
    ) -> Result<MediaHttpResponse, MediaHttpError> {
        if opts.max_bytes == 0 {
            return Err(MediaHttpError::policy("max_bytes must be >= 1"));
        }
        let mut current = url.trim().to_string();
        let mut hops = 0usize;

        loop {
            if let Some(ref budget) = self.request_budget {
                budget.try_consume()?;
            }
            let (parsed, host, addrs) = self.validate_and_resolve_hop(&current).await?;
            let sem = self.host_semaphore(&host);
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| MediaHttpError::transport("HTTP host semaphore closed"))?;

            let client = reqwest::Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(self.cfg.connect_timeout)
                .timeout(opts.timeout)
                .dns_resolver(Arc::new(PinnedOnlyResolver {
                    host: host.clone(),
                    addrs,
                }))
                .build()
                .map_err(|e| MediaHttpError::transport(format!("build HTTP client: {e}")))?;

            let mut req = client
                .get(parsed.as_str())
                .header(USER_AGENT, MEDIA_USER_AGENT)
                .header(ACCEPT_ENCODING, "gzip, deflate, identity");
            if hops == 0 {
                if let Some(ref etag) = opts.etag {
                    let et = etag.trim();
                    if !et.is_empty() {
                        req = req.header(IF_NONE_MATCH, et);
                    }
                }
                if let Some(ref lm) = opts.last_modified {
                    let lm_t = lm.trim();
                    if !lm_t.is_empty() {
                        req = req.header(IF_MODIFIED_SINCE, lm_t);
                    }
                }
            }

            let mut resp = req
                .send()
                .await
                .map_err(|e| MediaHttpError::transport(format!("GET '{current}' failed: {e}")))?;
            let status = resp.status();

            if is_redirect_status(status) {
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MediaHttpError::http_status(
                            status.as_u16(),
                            None,
                            format!("redirect {status} missing Location header on '{current}'"),
                        )
                    })?;
                if hops >= self.cfg.max_redirects {
                    return Err(MediaHttpError::policy(format!(
                        "exceeded max redirect hops ({}) from '{url}'",
                        self.cfg.max_redirects
                    )));
                }
                let next_url = parsed.join(loc).map_err(|e| {
                    MediaHttpError::policy(format!("invalid redirect Location '{loc}': {e}"))
                })?;
                current = next_url.to_string();
                hops += 1;
                continue;
            }

            if status == StatusCode::NOT_MODIFIED {
                return Ok(MediaHttpResponse::NotModified);
            }

            if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
                let retry_after = resp
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_retry_after_secs);
                return Err(MediaHttpError::http_status(
                    status.as_u16(),
                    retry_after,
                    format!("HTTP {} from '{current}'", status.as_u16()),
                ));
            }

            if !status.is_success() {
                return Err(MediaHttpError::http_status(
                    status.as_u16(),
                    None,
                    format!("HTTP {} from '{current}'", status.as_u16()),
                ));
            }

            if let Some(cl) = resp
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                if cl > opts.max_bytes as u64 {
                    return Err(MediaHttpError::size_limit(format!(
                        "response Content-Length ({cl} bytes) exceeds cap ({} bytes) for '{current}'",
                        opts.max_bytes
                    )));
                }
            }

            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string());
            let content_encoding = resp
                .headers()
                .get(CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_ascii_lowercase());
            let etag = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string());
            let last_modified = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string());

            let mut raw = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| MediaHttpError::transport(format!("stream read '{current}': {e}")))?
            {
                if raw.len().saturating_add(chunk.len()) > opts.max_bytes {
                    return Err(MediaHttpError::size_limit(format!(
                        "response body exceeded {} byte cap for '{current}'",
                        opts.max_bytes
                    )));
                }
                raw.extend_from_slice(&chunk);
            }

            let body = decode_bounded_encoding(
                &raw,
                content_encoding.as_deref(),
                opts.max_bytes,
                &current,
            )?;

            return Ok(MediaHttpResponse::Ok {
                final_url: current,
                status: status.as_u16(),
                content_type,
                etag,
                last_modified,
                body,
            });
        }
    }

    pub async fn get_text(
        &self,
        url: &str,
        opts: &MediaFetchOpts,
    ) -> Result<Option<(String, MediaHttpResponse)>, MediaHttpError> {
        match self.get_bytes(url, opts).await? {
            MediaHttpResponse::NotModified => Ok(None),
            resp @ MediaHttpResponse::Ok { .. } => {
                let text = match &resp {
                    MediaHttpResponse::Ok { body, .. } => {
                        String::from_utf8_lossy(body).into_owned()
                    }
                    MediaHttpResponse::NotModified => unreachable!(),
                };
                Ok(Some((text, resp)))
            }
        }
    }
}

fn is_plain_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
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

pub fn parse_retry_after_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.clamp(1, 21_600));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let now = chrono::Utc::now().timestamp();
        let diff = dt.timestamp().saturating_sub(now);
        if diff > 0 {
            return Some((diff as u64).clamp(1, 21_600));
        }
        return Some(60);
    }
    None
}

pub fn decode_bounded_encoding(
    raw: &[u8],
    encoding: Option<&str>,
    max_bytes: usize,
    url: &str,
) -> Result<Vec<u8>, MediaHttpError> {
    let enc = encoding.unwrap_or("").trim();
    if enc.is_empty() || enc == "identity" {
        if raw.len() > max_bytes {
            return Err(MediaHttpError::size_limit(format!(
                "response body exceeded {max_bytes} byte cap for '{url}'"
            )));
        }
        return Ok(raw.to_vec());
    }
    let cap = (max_bytes as u64).saturating_add(1);
    let mut out = Vec::new();
    match enc {
        "gzip" | "x-gzip" => {
            let mut dec = GzDecoder::new(raw).take(cap);
            dec.read_to_end(&mut out)
                .map_err(|e| MediaHttpError::transport(format!("gzip decode '{url}': {e}")))?;
        }
        "deflate" => {
            let mut dec = ZlibDecoder::new(raw).take(cap);
            if dec.read_to_end(&mut out).is_err() {
                out.clear();
                let mut raw_dec = DeflateDecoder::new(raw).take(cap);
                raw_dec.read_to_end(&mut out).map_err(|e| {
                    MediaHttpError::transport(format!("deflate decode '{url}': {e}"))
                })?;
            }
        }
        other => {
            return Err(MediaHttpError::transport(format!(
                "unsupported Content-Encoding '{other}' for '{url}'"
            )));
        }
    }
    if out.len() > max_bytes {
        return Err(MediaHttpError::size_limit(format!(
            "decompressed body exceeded {} byte cap (zip bomb protection) for '{url}'",
            max_bytes
        )));
    }
    Ok(out)
}
