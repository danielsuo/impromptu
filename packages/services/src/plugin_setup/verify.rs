//! SSRF-hardened, zero-echo live connection verification for declarative `plugin.toml [setup]`
//! (`http_get`, `auth_probe`, and `rpc`), plus shared builtin `[setup]` entry discovery.
//!
//! Security invariants enforced on every probe:
//! - `validate_manifest_setup` and `validate_setup_onboarding` (including `extra_headers <= 16`)
//!   run before resolving any secret or touching DNS/network.
//! - `http_get` allows only strict `https://` URLs without userinfo or fragments, blocks
//!   loopback/private/link-local/CGNAT/reserved/metadata/single-label hosts and IPv6 transition
//!   addresses both before and after DNS resolution (failing closed on mixed DNS answers), pins
//!   resolved `SocketAddr`s via `PinnedOnlyResolver`, sets `no_proxy()`, `https_only(true)`, and
//!   `redirect::Policy::none()`, marks the auth header sensitive, enforces a `<= 8 s` total
//!   deadline, and inspects only the HTTP status code (never reading the response body).
//! - Raw secrets are never logged or echoed in any response field or error message.

use super::onboarding::{
    validate_setup_onboarding, verify_auth_binary_identity, AuthBinaryIdentityError,
    MAX_PROBE_EXTRA_HEADERS,
};
use super::{
    evaluate_plugin_setup, evaluate_rpc_probe_value, find_plugin_entry, require_trusted_http,
    resolve_auth_decl, AuthProbeOutcome, BinaryProbeOutcome,
    PluginSetupReport, SetupApiEnv, SetupApiError, SetupProbe,
};
use crate::secrets::{validate_secret_key, SecretBackend, SecretStore};
use crate::local_io::config::load_config_json;
use crate::local_io::plugin_fs::{
    apply_host_config_and_groups_with_overlay, load_spec_from_path_with_overlay,
};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::plugin::{
    is_spec_enabled_in_config, is_strict_https_url, plugin_spec_from_manifest_toml,
    registered_builtin_plugins, validate_manifest_setup, HostContext, ManifestSetup,
    PluginPolicyConfig, PluginSpec, SetupAuthDecl, SetupBinaryDecl, SetupSecretDecl,
    SetupValidateKind, SetupValidateSpec,
};
use impromptu_core::redact::{redact_exact_literals, redact_secrets, REDACTED};
use impromptu_core::BoxFut;
use impromptu_core::state::epoch_now_ms;
use reqwest::dns::{Addrs as DnsAddrs, Name as DnsName, Resolve as DnsResolve, Resolving};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Hard upper bound on total live verification duration (DNS + connect + probe).
pub const MAX_VERIFY_TIMEOUT: Duration = Duration::from_secs(8);

/// Default total live verification timeout.
pub const DEFAULT_VERIFY_TIMEOUT: Duration = MAX_VERIFY_TIMEOUT;

/// Default TCP/TLS connect timeout for `http_get` verification probes.
pub const DEFAULT_VERIFY_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

const MIN_VERIFY_TIMEOUT: Duration = Duration::from_millis(1);
const VERIFY_USER_AGENT: &str = "impromptu-setup-verify/1";
const KEY_REJECTED_MSG: &str = "Key rejected — double-check or generate a new key.";

/// Outcome category for a single live `[setup]` verification probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupVerifyStatus {
    Verified,
    KeyRejected,
    RateLimited,
    RedirectBlocked,
    Blocked,
    Timeout,
    NetworkError,
    UpstreamError,
    MissingSecret,
    InvalidSecretFormat,
    Unauthenticated,
    Unavailable,
    Unsupported,
}

impl SetupVerifyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::KeyRejected => "key_rejected",
            Self::RateLimited => "rate_limited",
            Self::RedirectBlocked => "redirect_blocked",
            Self::Blocked => "blocked",
            Self::Timeout => "timeout",
            Self::NetworkError => "network_error",
            Self::UpstreamError => "upstream_error",
            Self::MissingSecret => "missing_secret",
            Self::InvalidSecretFormat => "invalid_secret_format",
            Self::Unauthenticated => "unauthenticated",
            Self::Unavailable => "unavailable",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Target track selector for `POST /api/plugins/{name}/setup/verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupVerifyTarget {
    Auth,
    Secret,
    Both,
}

impl SetupVerifyTarget {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Secret => "secret",
            Self::Both => "both",
        }
    }
}

/// Access track label attached to each individual [`SetupVerifyCheck`] receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupVerifyTrack {
    Cli,
    Api,
}

impl SetupVerifyTrack {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Api => "api",
        }
    }
}

/// Optional JSON body for `POST /api/plugins/{name}/setup/verify`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupVerifyBody {
    /// Optional declared `[[setup.secrets]].key` to probe. When omitted, probes all configured
    /// secrets carrying a `validate` spec, or falls back to `[setup.auth]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    /// Optional track selector (`"auth" | "secret" | "both"`). When omitted, preserves legacy
    /// single-call behavior (configured secrets with `validate`, else `[setup.auth]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SetupVerifyTarget>,
}

/// Inputs for [`execute_setup_verify`].
pub struct SetupVerifyRequest<'a> {
    pub spec: &'a PluginSpec,
    pub enabled: bool,
    pub secret_key: Option<&'a str>,
    pub secret_store: &'a SecretStore,
    pub probe: Arc<dyn SetupProbe>,
}

/// Receipt for a single executed verification check (never contains secret bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupVerifyCheck {
    pub ok: bool,
    pub status: SetupVerifyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<SetupVerifyTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SetupValidateKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<SecretBackend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
}

/// Response payload for `POST /api/plugins/{name}/setup/verify` and `imp plugin setup --verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupVerifyResponse {
    pub ok: bool,
    pub plugin: String,
    pub status: SetupVerifyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SetupVerifyTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SetupValidateKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    pub checks: Vec<SetupVerifyCheck>,
    pub checked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<PluginSetupReport>,
}

/// DNS lookup seam used by `http_get` verification so tests can inject deterministic answers.
pub trait VerifyDnsResolver: Send + Sync {
    fn resolve(&self, host: &str, port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>>;
}

/// Production DNS resolver backed by [`tokio::net::lookup_host`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

impl VerifyDnsResolver for SystemDnsResolver {
    fn resolve(&self, host: &str, port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>> {
        let host = host.to_string();
        Box::pin(async move {
            tokio::net::lookup_host((host.as_str(), port))
                .await
                .map(Iterator::collect)
                .map_err(|_| "DNS lookup failed".to_string())
        })
    }
}

/// Validated, DNS-pinned `http_get` probe request. Auth header values are marked sensitive.
pub struct VerifyHttpRequest {
    pub url: Url,
    pub host: String,
    pub pinned_addrs: Vec<SocketAddr>,
    pub headers: HeaderMap,
    pub timeout: Duration,
}

impl std::fmt::Debug for VerifyHttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifyHttpRequest")
            .field("url", &self.url.as_str())
            .field("host", &self.host)
            .field("pinned_addrs", &self.pinned_addrs)
            .field("headers", &REDACTED)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Sanitized transport error category for `http_get` verification probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyHttpError {
    Timeout,
    RedirectBlocked,
    Connect,
    Transport(String),
}

/// HTTP transport seam returning only the upstream status code (never reading response bodies).
pub trait VerifyHttpTransport: Send + Sync {
    fn get_status(&self, req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>>;
}

/// Production `reqwest` transport with `https_only(true)`, `redirect::Policy::none()`,
/// `no_proxy()`, pinned DNS resolution, and status-only reads.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestVerifyTransport;

impl VerifyHttpTransport for ReqwestVerifyTransport {
    fn get_status(&self, req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>> {
        Box::pin(async move {
            let timeout = req.timeout.clamp(MIN_VERIFY_TIMEOUT, MAX_VERIFY_TIMEOUT);
            let client = build_pinned_probe_client(&req.host, req.pinned_addrs, timeout)?;
            let resp = client
                .get(req.url)
                .headers(req.headers)
                .send()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        VerifyHttpError::Timeout
                    } else if err.is_redirect() {
                        VerifyHttpError::RedirectBlocked
                    } else if err.is_connect() {
                        VerifyHttpError::Connect
                    } else {
                        VerifyHttpError::Transport("request failed".into())
                    }
                })?;
            Ok(resp.status().as_u16())
        })
    }
}

pub(super) fn build_pinned_probe_client(
    host: &str,
    addrs: Vec<SocketAddr>,
    timeout: Duration,
) -> Result<reqwest::Client, VerifyHttpError> {
    let connect_timeout = timeout.min(DEFAULT_VERIFY_CONNECT_TIMEOUT);
    reqwest::Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .dns_resolver(Arc::new(PinnedOnlyResolver { host: host.to_string(), addrs }))
        .build()
        .map_err(|_| VerifyHttpError::Transport("failed to initialize HTTP client".into()))
}

pub(super) struct PinnedOnlyResolver {
    pub(super) host: String,
    pub(super) addrs: Vec<SocketAddr>,
}

impl DnsResolve for PinnedOnlyResolver {
    fn resolve(&self, name: DnsName) -> Resolving {
        let candidate = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        let matched = candidate == self.host;
        let addrs = self.addrs.clone();
        Box::pin(async move {
            if matched {
                let iter: DnsAddrs = Box::new(addrs.into_iter());
                Ok(iter)
            } else {
                Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "unpinned DNS lookup blocked",
                )) as Box<dyn std::error::Error + Send + Sync>)
            }
        })
    }
}

/// Optional async callback invoking a plugin RPC method `(plugin, method, timeout)`.
pub type VerifyRpcFn =
    Arc<dyn Fn(String, String, Duration) -> BoxFut<Result<Value, String>> + Send + Sync>;

/// Transport, track-target, and timeout configuration for [`execute_setup_verify`].
#[derive(Clone)]
pub struct SetupVerifyOptions {
    pub dns: Arc<dyn VerifyDnsResolver>,
    pub http: Arc<dyn VerifyHttpTransport>,
    pub rpc: Option<VerifyRpcFn>,
    pub target: Option<SetupVerifyTarget>,
    timeout: Duration,
}

impl Default for SetupVerifyOptions {
    fn default() -> Self {
        Self {
            dns: Arc::new(SystemDnsResolver),
            http: Arc::new(ReqwestVerifyTransport),
            rpc: None,
            target: None,
            timeout: DEFAULT_VERIFY_TIMEOUT,
        }
    }
}

impl SetupVerifyOptions {
    /// Sets the total probe deadline, strictly clamped to `1 ms..=MAX_VERIFY_TIMEOUT` (`8 s`).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.clamp(MIN_VERIFY_TIMEOUT, MAX_VERIFY_TIMEOUT);
        self
    }

    pub fn with_rpc(mut self, rpc: VerifyRpcFn) -> Self {
        self.rpc = Some(rpc);
        self
    }

    pub fn with_dns(mut self, dns: Arc<dyn VerifyDnsResolver>) -> Self {
        self.dns = dns;
        self
    }

    pub fn with_http(mut self, http: Arc<dyn VerifyHttpTransport>) -> Self {
        self.http = http;
        self
    }

    pub fn with_target(mut self, target: SetupVerifyTarget) -> Self {
        self.target = Some(target);
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout.clamp(MIN_VERIFY_TIMEOUT, MAX_VERIFY_TIMEOUT)
    }
}

fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let segs = v6.segments();
    // Deprecated IPv4-compatible (::a.b.c.d), NAT64 well-known (64:ff9b::/96),
    // and IPv4-translated (::ffff:0:0:0/96).
    if (segs[..6] == [0, 0, 0, 0, 0, 0] && (segs[6] != 0 || segs[7] > 1))
        || segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
        || segs[..6] == [0, 0, 0, 0, 0xffff, 0]
    {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    // 6to4 (2002::/16).
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    None
}

/// Returns `true` when `ip` is non-public (loopback, RFC 1918 private, link-local, CGNAT,
/// multicast, unspecified, broadcast, reserved, documentation, benchmarking, cloud metadata, or
/// an IPv6 transition address embedding one).
pub fn is_blocked_probe_ip(ip: IpAddr) -> bool {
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

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Returns `true` when `host` is a loopback, local, internal, single-label, cloud-metadata, or
/// blocked-IP hostname disallowed for outbound `http_get` setup verification probes.
pub fn is_blocked_probe_host(host: &str) -> bool {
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

/// Parses and validates an `http_get` probe URL, returning `(url, normalized_host, port)`.
pub fn parse_and_validate_probe_url(raw: &str) -> Result<(Url, String, u16), String> {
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

fn sanitize(text: &str, secrets: &[&str]) -> String {
    let stripped = if secrets.is_empty() {
        text.to_string()
    } else {
        redact_exact_literals(text, secrets)
    };
    redact_secrets(&stripped)
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn remaining_budget(deadline: Instant) -> Option<Duration> {
    let rem = deadline.saturating_duration_since(Instant::now());
    (!rem.is_zero()).then_some(rem)
}

fn format_timeout_label(timeout: Duration) -> String {
    if timeout.as_secs() >= 1 && timeout.subsec_millis() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis().max(1))
    }
}

struct CheckMeta {
    track: Option<SetupVerifyTrack>,
    kind: Option<SetupValidateKind>,
    secret_key: Option<String>,
    backend: Option<SecretBackend>,
    help_url: Option<String>,
    started: Instant,
}

impl CheckMeta {
    fn finish(
        self,
        status: SetupVerifyStatus,
        http_status: Option<u16>,
        message: impl AsRef<str>,
        recovery: Option<&str>,
        secrets: &[&str],
    ) -> SetupVerifyCheck {
        SetupVerifyCheck {
            ok: status == SetupVerifyStatus::Verified,
            status,
            track: self.track,
            kind: self.kind,
            secret_key: self.secret_key,
            backend: self.backend,
            http_status,
            latency_ms: elapsed_ms(self.started),
            message: sanitize(message.as_ref(), secrets),
            recovery: recovery.map(|r| sanitize(r, secrets)),
            help_url: self.help_url,
        }
    }
}

pub(super) fn build_probe_headers(
    spec: &SetupValidateSpec,
    secret_value: &str,
) -> Result<HeaderMap, SetupVerifyStatus> {
    if spec.extra_headers.len() > MAX_PROBE_EXTRA_HEADERS {
        return Err(SetupVerifyStatus::Blocked);
    }
    if secret_value.is_empty() || !secret_value.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(SetupVerifyStatus::InvalidSecretFormat);
    }
    let raw_header = spec.header.as_deref().ok_or(SetupVerifyStatus::Blocked)?;
    let (name_str, formatted) = match raw_header.split_once(':') {
        None => (raw_header, Zeroizing::new(secret_value.to_string())),
        Some((name, rest)) => {
            let scheme = rest.strip_prefix(' ').ok_or(SetupVerifyStatus::Blocked)?;
            (name, Zeroizing::new(format!("{scheme} {secret_value}")))
        }
    };
    let name = HeaderName::from_bytes(name_str.as_bytes()).map_err(|_| SetupVerifyStatus::Blocked)?;
    let mut val = HeaderValue::from_str(formatted.as_str())
        .map_err(|_| SetupVerifyStatus::InvalidSecretFormat)?;
    val.set_sensitive(true);

    let mut headers = HeaderMap::new();
    headers.insert(name, val);
    for (ek, ev) in &spec.extra_headers {
        let hn = HeaderName::from_bytes(ek.as_bytes()).map_err(|_| SetupVerifyStatus::Blocked)?;
        let hv = HeaderValue::from_str(ev).map_err(|_| SetupVerifyStatus::Blocked)?;
        headers.insert(hn, hv);
    }
    headers
        .entry(USER_AGENT)
        .or_insert_with(|| HeaderValue::from_static(VERIFY_USER_AGENT));
    headers.entry(ACCEPT).or_insert_with(|| HeaderValue::from_static("application/json"));
    Ok(headers)
}

fn map_http_status(code: u16, key: &str) -> (SetupVerifyStatus, String, Option<&'static str>) {
    match code {
        200..=299 => (
            SetupVerifyStatus::Verified,
            format!("Connection verified for {key} (HTTP {code})."),
            None,
        ),
        300..=399 => (
            SetupVerifyStatus::RedirectBlocked,
            format!("Verification blocked: endpoint returned a redirect (HTTP {code})."),
            Some("Redirects are never followed during key verification to protect credentials."),
        ),
        401 | 403 => (
            SetupVerifyStatus::KeyRejected,
            KEY_REJECTED_MSG.to_string(),
            Some("Open the provider console to check permissions or create a replacement key, then save and retry."),
        ),
        400 => (
            SetupVerifyStatus::UpstreamError,
            "Provider rejected the verification request (HTTP 400).".to_string(),
            Some("Double-check the key format or generate a new key in the provider console."),
        ),
        429 => (
            SetupVerifyStatus::RateLimited,
            "Rate limited by provider (HTTP 429).".to_string(),
            Some("The endpoint is reachable. Wait a moment and click Verify connection again."),
        ),
        _ => (
            SetupVerifyStatus::UpstreamError,
            format!("Provider returned HTTP {code}."),
            Some("Check the provider service status or documentation, then retry."),
        ),
    }
}

struct VerifyCtx<'a> {
    plugin: &'a str,
    spec: &'a PluginSpec,
    setup: &'a ManifestSetup,
    secret_store: &'a SecretStore,
    probe: Arc<dyn SetupProbe>,
    opts: &'a SetupVerifyOptions,
    deadline: Instant,
    total_timeout: Duration,
    cached_auth: Mutex<Option<AuthProbeOutcome>>,
}

struct CachedAuthProbe {
    inner: Arc<dyn SetupProbe>,
    auth: AuthProbeOutcome,
}

impl SetupProbe for CachedAuthProbe {
    fn target_os(&self) -> &'static str {
        self.inner.target_os()
    }
    fn has_binary(&self, binary: &str) -> bool {
        self.inner.has_binary(binary)
    }
    fn probe_binary(&self, decl: &SetupBinaryDecl, override_path: Option<&str>) -> BinaryProbeOutcome {
        self.inner.probe_binary(decl, override_path)
    }
    fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
        self.auth.clone()
    }
    fn has_rpc_auth_probe(&self) -> bool {
        self.inner.has_rpc_auth_probe()
    }
}

async fn resolve_secret_blocking(
    ctx: &VerifyCtx<'_>,
    decl: &SetupSecretDecl,
) -> Result<Option<(Zeroizing<String>, SecretBackend)>, String> {
    let store = ctx.secret_store.clone();
    let plugin = ctx.plugin.to_string();
    let decl = decl.clone();
    tokio::task::spawn_blocking(move || store.resolve_plugin_secret_for_probe(&plugin, &decl))
        .await
        .map_err(|_| "secret lookup worker terminated".to_string())?
}

pub(super) async fn resolve_public_addrs(
    host: &str,
    port: u16,
    opts: &SetupVerifyOptions,
    rem: Duration,
) -> Result<Vec<SocketAddr>, (SetupVerifyStatus, &'static str, &'static str)> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_probe_ip(ip) {
            return Err((
                SetupVerifyStatus::Blocked,
                "Verification blocked: target IP is loopback, private, or reserved.",
                "Update the plugin manifest to use a public https:// verification endpoint.",
            ));
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let resolved = match tokio::time::timeout(rem, opts.dns.resolve(host, port)).await {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(_)) => {
            return Err((
                SetupVerifyStatus::NetworkError,
                "Could not resolve provider endpoint.",
                "Check your internet connection or DNS settings and retry.",
            ));
        }
        Err(_) => {
            return Err((
                SetupVerifyStatus::Timeout,
                "Verification timed out during DNS lookup.",
                "Check your network connection and retry.",
            ));
        }
    };
    if resolved.is_empty() {
        return Err((
            SetupVerifyStatus::NetworkError,
            "Provider endpoint resolved to no addresses.",
            "Check your internet connection or DNS settings and retry.",
        ));
    }
    if resolved.iter().any(|a| is_blocked_probe_ip(a.ip())) {
        return Err((
            SetupVerifyStatus::Blocked,
            "Verification blocked: target resolved to a loopback, private, or metadata IP.",
            "Check DNS/network routing and ensure the manifest points to a public https:// host.",
        ));
    }
    Ok(resolved.into_iter().map(|a| SocketAddr::new(a.ip(), port)).collect())
}

async fn run_http_get_probe(
    ctx: &VerifyCtx<'_>,
    decl: &SetupSecretDecl,
    vspec: &SetupValidateSpec,
) -> SetupVerifyCheck {
    let help_url = decl.help_url.clone().or_else(|| ctx.setup.docs_url.clone());
    let mut meta = CheckMeta {
        track: Some(SetupVerifyTrack::Api),
        kind: Some(SetupValidateKind::HttpGet),
        secret_key: Some(decl.key.clone()),
        backend: None,
        help_url,
        started: Instant::now(),
    };
    let (url, host, port) = match parse_and_validate_probe_url(vspec.url.as_deref().unwrap_or("")) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return meta.finish(
                SetupVerifyStatus::Blocked,
                None,
                format!("Verification blocked: {reason}."),
                Some("Update the plugin manifest to use a public https:// verification endpoint."),
                &[],
            );
        }
    };
    let (secret, backend) = match resolve_secret_blocking(ctx, decl).await
    {
        Ok(Some(found)) => found,
        Ok(None) => {
            return meta.finish(
                SetupVerifyStatus::MissingSecret,
                None,
                format!("No {} is saved yet.", decl.key),
                Some("Save an API key above (or grant an existing shared key), then verify again."),
                &[],
            );
        }
        Err(_) => {
            return meta.finish(
                SetupVerifyStatus::Unavailable,
                None,
                format!("Could not read {} from the secret store.", decl.key),
                Some("Run `imp status --check` to inspect keychain or vault permissions."),
                &[],
            );
        }
    };
    meta.backend = Some(backend);
    let secrets = [secret.as_str()];
    let headers = match build_probe_headers(vspec, secret.as_str()) {
        Ok(h) => h,
        Err(SetupVerifyStatus::InvalidSecretFormat) => {
            return meta.finish(
                SetupVerifyStatus::InvalidSecretFormat,
                None,
                format!(
                    "{} contains whitespace or non-printable characters and cannot be sent.",
                    decl.key
                ),
                Some("Update the key without extra spaces, quotes, or newlines, then retry."),
                &secrets,
            );
        }
        Err(st) => {
            return meta.finish(
                st,
                None,
                "Verification blocked: invalid probe header configuration.",
                Some("Check [setup.secrets.validate] headers in the plugin manifest."),
                &secrets,
            );
        }
    };
    let timeout_msg = format!(
        "Verification timed out after {}.",
        format_timeout_label(ctx.total_timeout)
    );
    let Some(dns_rem) = remaining_budget(ctx.deadline) else {
        return meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            timeout_msg,
            Some("Check your network connection and retry."),
            &secrets,
        );
    };
    let pinned_addrs = match resolve_public_addrs(&host, port, ctx.opts, dns_rem).await {
        Ok(addrs) => addrs,
        Err((st, msg, rec)) => return meta.finish(st, None, msg, Some(rec), &secrets),
    };
    let Some(http_rem) = remaining_budget(ctx.deadline) else {
        return meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            timeout_msg,
            Some("Check your network connection and retry."),
            &secrets,
        );
    };
    let req = VerifyHttpRequest {
        url,
        host,
        pinned_addrs,
        headers,
        timeout: http_rem.min(MAX_VERIFY_TIMEOUT),
    };
    match tokio::time::timeout(http_rem, ctx.opts.http.get_status(req)).await {
        Ok(Ok(code)) => {
            let (st, msg, rec) = map_http_status(code, &decl.key);
            meta.finish(st, Some(code), msg, rec, &secrets)
        }
        Ok(Err(VerifyHttpError::RedirectBlocked)) => meta.finish(
            SetupVerifyStatus::RedirectBlocked,
            None,
            "Verification blocked: endpoint attempted an HTTP redirect.",
            Some("Redirects are never followed during key verification to protect credentials."),
            &secrets,
        ),
        Ok(Err(VerifyHttpError::Timeout)) | Err(_) => meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            timeout_msg,
            Some("Check your network connection and retry."),
            &secrets,
        ),
        Ok(Err(VerifyHttpError::Connect | VerifyHttpError::Transport(_))) => meta.finish(
            SetupVerifyStatus::NetworkError,
            None,
            "Could not reach provider endpoint.",
            Some("Check your internet connection, TLS/firewall settings, and retry."),
            &secrets,
        ),
    }
}

async fn run_rpc_probe(
    ctx: &VerifyCtx<'_>,
    method: &str,
    ok_json_path: Option<&str>,
    meta: CheckMeta,
    secrets: &[&str],
) -> SetupVerifyCheck {
    let Some(ref rpc_fn) = ctx.opts.rpc else {
        return meta.finish(
            SetupVerifyStatus::Unavailable,
            None,
            format!("Live RPC probe '{method}' requires a running plugin host."),
            Some("Enable the provider in the running Impromptu UI and retry verification."),
            secrets,
        );
    };
    let Some(rem) = remaining_budget(ctx.deadline) else {
        return meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            format!(
                "Verification timed out after {}.",
                format_timeout_label(ctx.total_timeout)
            ),
            Some("Retry once the provider plugin finishes starting."),
            secrets,
        );
    };
    let call = rpc_fn(ctx.plugin.to_string(), method.to_string(), rem);
    let cli_track = meta.track == Some(SetupVerifyTrack::Cli);
    match tokio::time::timeout(rem, call).await {
        Ok(Ok(val)) => match evaluate_rpc_probe_value(&val, ok_json_path, cli_track) {
            AuthProbeOutcome::Authenticated { .. } => meta.finish(
                SetupVerifyStatus::Verified,
                None,
                format!("Connection verified via '{method}'."),
                None,
                secrets,
            ),
            AuthProbeOutcome::Unauthenticated { detail } => {
                let probe_rem = extract_probe_remediation(&val);
                let msg = match (
                    probe_rem,
                    detail.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    (Some(_), Some(d)) => format!("Setup check '{method}' is not ready ({d})."),
                    (Some(_), None) => format!("Setup check '{method}' is not ready."),
                    (None, Some(d)) => {
                        format!("Provider is not authenticated via '{method}' ({d}).")
                    }
                    (None, None) => {
                        format!("Provider is not authenticated (checked via '{method}').")
                    }
                };
                let rec = probe_rem.unwrap_or(if cli_track {
                    "Sign in with the provider CLI, then retry."
                } else {
                    "Sign in with the provider CLI or save a valid API key, then retry."
                });
                meta.finish(
                    SetupVerifyStatus::Unauthenticated,
                    None,
                    msg,
                    Some(rec),
                    secrets,
                )
            }
            AuthProbeOutcome::Error(_) => meta.finish(
                SetupVerifyStatus::UpstreamError,
                None,
                format!("RPC probe '{method}' returned an unexpected response shape."),
                Some("Check the plugin logs or documentation and retry."),
                secrets,
            ),
        },
        Ok(Err(err)) => {
            let status = if err.contains("not running") {
                SetupVerifyStatus::Unavailable
            } else {
                SetupVerifyStatus::UpstreamError
            };
            let msg = if status == SetupVerifyStatus::Unavailable {
                format!("Plugin '{}' is not running yet for RPC probe '{method}'.", ctx.plugin)
            } else {
                format!("RPC probe '{method}' failed: {err}")
            };
            meta.finish(
                status,
                None,
                msg,
                Some("Ensure the provider plugin is enabled and its CLI is installed, then retry."),
                secrets,
            )
        }
        Err(_) => meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            format!(
                "RPC probe '{method}' timed out after {}.",
                format_timeout_label(ctx.total_timeout)
            ),
            Some("Retry once the provider plugin responds."),
            secrets,
        ),
    }
}

async fn run_auth_probe(
    ctx: &VerifyCtx<'_>,
    auth: &SetupAuthDecl,
    track: SetupVerifyTrack,
    secret_key: Option<String>,
    backend: Option<SecretBackend>,
    help_url: Option<String>,
    secrets: &[&str],
) -> SetupVerifyCheck {
    let resolved_auth = resolve_auth_decl(auth, ctx.spec, &ctx.setup.requires_binaries);
    let meta = CheckMeta {
        track: Some(track),
        kind: Some(SetupValidateKind::AuthProbe),
        secret_key,
        backend,
        help_url: help_url
            .or_else(|| resolved_auth.docs_url.clone())
            .or_else(|| ctx.setup.docs_url.clone()),
        started: Instant::now(),
    };
    if let Some(ref method) = resolved_auth.probe_rpc {
        if ctx.opts.rpc.is_some() {
            let check = run_rpc_probe(
                ctx,
                method,
                resolved_auth.ok_json_path.as_deref(),
                meta,
                secrets,
            )
            .await;
            if check.secret_key.is_none() {
                let cached = match check.status {
                    SetupVerifyStatus::Verified => AuthProbeOutcome::Authenticated { detail: None },
                    SetupVerifyStatus::Unauthenticated | SetupVerifyStatus::Unavailable => {
                        AuthProbeOutcome::Unauthenticated { detail: Some(check.message.clone()) }
                    }
                    _ => AuthProbeOutcome::Error(check.message.clone()),
                };
                *ctx.cached_auth.lock().unwrap_or_else(|e| e.into_inner()) = Some(cached);
            }
            return check;
        }
    }
    let Some(rem) = remaining_budget(ctx.deadline) else {
        return meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            format!(
                "Auth probe timed out after {}.",
                format_timeout_label(ctx.total_timeout)
            ),
            Some("Retry verification in a moment."),
            secrets,
        );
    };
    let probe = Arc::clone(&ctx.probe);
    let plugin = ctx.plugin.to_string();
    let auth_clone = resolved_auth.into_owned();
    let login_hint = if !auth_clone.login_cmd.is_empty() {
        Some(format!(
            "Run `{}` or save a valid API key, then retry.",
            auth_clone.login_cmd.join(" ")
        ))
    } else {
        auth_clone.help.clone()
    };
    let raw_prog = auth.probe_cmd.first().cloned();
    let id_spec = ctx.spec.clone();
    let id_bins = ctx.setup.requires_binaries.clone();
    let joined = tokio::time::timeout(
        rem,
        tokio::task::spawn_blocking(move || {
            if auth_clone.probe_rpc.is_none() {
                match verify_auth_binary_identity(
                    raw_prog.as_deref(),
                    &id_spec,
                    &id_bins,
                    probe.as_ref(),
                ) {
                    Ok(()) => {}
                    Err(AuthBinaryIdentityError::Missing { prog, recovery, .. }) => {
                        let detail = if std::path::Path::new(&prog).components().count() > 1 {
                            format!("auth probe binary '{prog}' not found")
                        } else {
                            format!("auth probe binary '{prog}' not found on PATH")
                        };
                        return (
                            AuthProbeOutcome::Unauthenticated { detail: Some(detail) },
                            Some(recovery),
                        );
                    }
                    Err(AuthBinaryIdentityError::Failed { message, recovery }) => {
                        return (AuthProbeOutcome::Error(message), Some(recovery));
                    }
                }
            }
            (probe.probe_auth(&plugin, &auth_clone), None)
        }),
    )
    .await;
    if let Ok(Ok((ref outcome, _))) = joined {
        *ctx.cached_auth.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome.clone());
    }
    match joined {
        Ok(Ok((AuthProbeOutcome::Authenticated { .. }, _))) => meta.finish(
            SetupVerifyStatus::Verified,
            None,
            "Authenticated via provider sign-in check.",
            None,
            secrets,
        ),
        Ok(Ok((AuthProbeOutcome::Unauthenticated { detail }, hint))) => {
            let msg = match detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(d) => format!("Not signed in yet ({d})."),
                None => "Not signed in yet.".to_string(),
            };
            meta.finish(
                SetupVerifyStatus::Unauthenticated,
                None,
                msg,
                hint.as_deref().or(login_hint.as_deref()),
                secrets,
            )
        }
        Ok(Ok((AuthProbeOutcome::Error(err), hint))) => meta.finish(
            SetupVerifyStatus::UpstreamError,
            None,
            format!("Auth check failed: {err}"),
            hint.as_deref().or(login_hint.as_deref()),
            secrets,
        ),
        Ok(Err(_)) => meta.finish(
            SetupVerifyStatus::UpstreamError,
            None,
            "Auth check worker terminated unexpectedly.",
            Some("Retry verification."),
            secrets,
        ),
        Err(_) => meta.finish(
            SetupVerifyStatus::Timeout,
            None,
            format!(
                "Auth probe timed out after {}.",
                format_timeout_label(ctx.total_timeout)
            ),
            Some("Check that the provider CLI is responsive and retry."),
            secrets,
        ),
    }
}

async fn run_secret_probe(ctx: &VerifyCtx<'_>, decl: &SetupSecretDecl) -> SetupVerifyCheck {
    let help_url = decl.help_url.clone().or_else(|| ctx.setup.docs_url.clone());
    let Some(ref vspec) = decl.validate else {
        return CheckMeta {
            track: Some(SetupVerifyTrack::Api),
            kind: None,
            secret_key: Some(decl.key.clone()),
            backend: None,
            help_url,
            started: Instant::now(),
        }
        .finish(
            SetupVerifyStatus::Unsupported,
            None,
            format!("No live verification probe is declared for {}.", decl.key),
            Some("Check the provider documentation to test this credential."),
            &[],
        );
    };
    match vspec.kind {
        SetupValidateKind::HttpGet => run_http_get_probe(ctx, decl, vspec).await,
        SetupValidateKind::AuthProbe => {
            let resolved = resolve_secret_blocking(ctx, decl).await.ok().flatten();
            if resolved.is_none()
                && matches!(
                    ctx.opts.target,
                    Some(SetupVerifyTarget::Secret | SetupVerifyTarget::Both)
                )
            {
                return CheckMeta {
                    track: Some(SetupVerifyTrack::Api),
                    kind: Some(SetupValidateKind::AuthProbe),
                    secret_key: Some(decl.key.clone()),
                    backend: None,
                    help_url,
                    started: Instant::now(),
                }
                .finish(
                    SetupVerifyStatus::MissingSecret,
                    None,
                    format!("No {} is saved yet.", decl.key),
                    Some("Save an API key above (or grant an existing shared key), then verify again."),
                    &[],
                );
            }
            let backend = resolved.as_ref().map(|(_, b)| *b);
            let lits: Vec<&str> = resolved.iter().map(|(v, _)| v.as_str()).collect();
            let Some(ref auth) = ctx.setup.auth else {
                return CheckMeta {
                    track: Some(SetupVerifyTrack::Api),
                    kind: Some(SetupValidateKind::AuthProbe),
                    secret_key: Some(decl.key.clone()),
                    backend,
                    help_url,
                    started: Instant::now(),
                }
                .finish(
                    SetupVerifyStatus::Unsupported,
                    None,
                    "Plugin manifest is missing [setup.auth] for auth_probe.",
                    None,
                    &lits,
                );
            };
            run_auth_probe(
                ctx,
                auth,
                SetupVerifyTrack::Api,
                Some(decl.key.clone()),
                backend,
                help_url,
                &lits,
            )
            .await
        }
        SetupValidateKind::Rpc => {
            let resolved = resolve_secret_blocking(ctx, decl).await.ok().flatten();
            let backend = resolved.as_ref().map(|(_, b)| *b);
            let lits: Vec<&str> = resolved.iter().map(|(v, _)| v.as_str()).collect();
            let method = vspec.method.as_deref().unwrap_or("");
            let ok_path = ctx
                .setup
                .auth
                .as_ref()
                .filter(|a| a.probe_rpc.as_deref() == Some(method))
                .and_then(|a| a.ok_json_path.as_deref());
            let meta = CheckMeta {
                track: Some(SetupVerifyTrack::Api),
                kind: Some(SetupValidateKind::Rpc),
                secret_key: Some(decl.key.clone()),
                backend,
                help_url,
                started: Instant::now(),
            };
            run_rpc_probe(ctx, method, ok_path, meta, &lits).await
        }
    }
}

async fn inspect_present_secret_decls<'a>(
    ctx: &VerifyCtx<'a>,
) -> Result<Vec<&'a SetupSecretDecl>, SetupApiError> {
    let inspect_store = ctx.secret_store.clone();
    let inspect_plugin = ctx.plugin.to_string();
    let inspect_setup = ctx.setup.clone();
    let statuses = tokio::task::spawn_blocking(move || {
        inspect_store.inspect_plugin_secrets(&inspect_plugin, &inspect_setup)
    })
    .await
    .map_err(|_| SetupApiError::Internal("secret inspection worker terminated".into()))?
    .map_err(SetupApiError::classify)?;
    let present_keys: BTreeSet<&str> = statuses
        .iter()
        .filter(|s| s.present)
        .map(|s| s.key.as_str())
        .collect();
    Ok(ctx
        .setup
        .secrets
        .iter()
        .filter(|d| d.validate.is_some() && present_keys.contains(d.key.as_str()))
        .collect())
}

fn find_declared_secret<'a>(
    plugin: &str,
    setup: &'a ManifestSetup,
    raw_key: &str,
) -> Result<&'a SetupSecretDecl, SetupApiError> {
    let key = validate_secret_key(raw_key).map_err(SetupApiError::BadRequest)?;
    setup.secrets.iter().find(|d| d.key == key).ok_or_else(|| {
        SetupApiError::BadRequest(format!(
            "plugin '{plugin}' does not declare setup secret '{key}'"
        ))
    })
}

fn first_validatable_secret(setup: &ManifestSetup) -> Option<&SetupSecretDecl> {
    setup
        .secrets
        .iter()
        .find(|d| !d.optional && d.validate.is_some())
        .or_else(|| setup.secrets.iter().find(|d| d.validate.is_some()))
}

/// Executes a plugin's declarative `[setup]` live verification probe(s) and returns a
/// plaintext-free receipt alongside a freshly evaluated [`PluginSetupReport`].
pub async fn execute_setup_verify(
    req: SetupVerifyRequest<'_>,
    opts: &SetupVerifyOptions,
) -> Result<SetupVerifyResponse, SetupApiError> {
    let plugin = req.spec.name.as_str();
    let setup = req
        .spec
        .setup
        .as_ref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            SetupApiError::BadRequest(format!("plugin '{plugin}' does not declare [setup]"))
        })?;
    validate_manifest_setup(plugin, setup, &req.spec.cmd, &req.spec.env)
        .map_err(|e| SetupApiError::BadRequest(redact_secrets(&e)))?;
    validate_setup_onboarding(plugin, setup)
        .map_err(|e| SetupApiError::BadRequest(redact_secrets(&e)))?;

    if opts.target == Some(SetupVerifyTarget::Auth) && req.secret_key.is_some() {
        return Err(SetupApiError::BadRequest(
            "target='auth' cannot be combined with secret_key".into(),
        ));
    }

    let total_timeout = opts.timeout();
    let started = Instant::now();
    let ctx = VerifyCtx {
        plugin,
        spec: req.spec,
        setup,
        secret_store: req.secret_store,
        probe: Arc::clone(&req.probe),
        opts,
        deadline: started + total_timeout,
        total_timeout,
        cached_auth: Mutex::new(None),
    };

    let mut checks = Vec::new();
    match opts.target {
        Some(SetupVerifyTarget::Auth) => {
            if let Some(ref auth) = setup.auth {
                checks.push(
                    run_auth_probe(&ctx, auth, SetupVerifyTrack::Cli, None, None, None, &[]).await,
                );
            } else {
                checks.push(
                    CheckMeta {
                        track: Some(SetupVerifyTrack::Cli),
                        kind: None,
                        secret_key: None,
                        backend: None,
                        help_url: setup.docs_url.clone(),
                        started: Instant::now(),
                    }
                    .finish(
                        SetupVerifyStatus::Unsupported,
                        None,
                        format!(
                            "Plugin '{plugin}' is API-key only and does not declare CLI [setup.auth]."
                        ),
                        Some("Use target='secret' to verify the configured API key."),
                        &[],
                    ),
                );
            }
        }
        Some(SetupVerifyTarget::Secret) => {
            if let Some(raw_key) = req.secret_key {
                let decl = find_declared_secret(plugin, setup, raw_key)?;
                checks.push(run_secret_probe(&ctx, decl).await);
            } else {
                let present_decls = inspect_present_secret_decls(&ctx).await?;
                if !present_decls.is_empty() {
                    for decl in present_decls {
                        checks.push(run_secret_probe(&ctx, decl).await);
                    }
                } else if let Some(first) = first_validatable_secret(setup) {
                    checks.push(run_secret_probe(&ctx, first).await);
                } else {
                    checks.push(
                        CheckMeta {
                            track: Some(SetupVerifyTrack::Api),
                            kind: None,
                            secret_key: None,
                            backend: None,
                            help_url: setup.docs_url.clone(),
                            started: Instant::now(),
                        }
                        .finish(
                            SetupVerifyStatus::Unsupported,
                            None,
                            format!(
                                "Plugin '{plugin}' does not declare live API-key verification probes."
                            ),
                            None,
                            &[],
                        ),
                    );
                }
            }
        }
        Some(SetupVerifyTarget::Both) => {
            if let Some(ref auth) = setup.auth {
                checks.push(
                    run_auth_probe(&ctx, auth, SetupVerifyTrack::Cli, None, None, None, &[]).await,
                );
            }
            if let Some(raw_key) = req.secret_key {
                let decl = find_declared_secret(plugin, setup, raw_key)?;
                checks.push(run_secret_probe(&ctx, decl).await);
            } else {
                let present_decls = inspect_present_secret_decls(&ctx).await?;
                if !present_decls.is_empty() {
                    for decl in present_decls {
                        checks.push(run_secret_probe(&ctx, decl).await);
                    }
                } else if let Some(first) = first_validatable_secret(setup) {
                    checks.push(run_secret_probe(&ctx, first).await);
                }
            }
            if checks.is_empty() {
                checks.push(
                    CheckMeta {
                        track: None,
                        kind: None,
                        secret_key: None,
                        backend: None,
                        help_url: setup.docs_url.clone(),
                        started: Instant::now(),
                    }
                    .finish(
                        SetupVerifyStatus::Unsupported,
                        None,
                        format!("Plugin '{plugin}' does not declare a live verification probe."),
                        None,
                        &[],
                    ),
                );
            }
        }
        None => {
            if let Some(raw_key) = req.secret_key {
                let decl = find_declared_secret(plugin, setup, raw_key)?;
                checks.push(run_secret_probe(&ctx, decl).await);
            } else {
                let present_decls = inspect_present_secret_decls(&ctx).await?;
                if !present_decls.is_empty() {
                    for decl in present_decls {
                        checks.push(run_secret_probe(&ctx, decl).await);
                    }
                } else if let Some(ref auth) = setup.auth {
                    checks.push(
                        run_auth_probe(&ctx, auth, SetupVerifyTrack::Cli, None, None, None, &[])
                            .await,
                    );
                } else if let Some(first) = first_validatable_secret(setup) {
                    checks.push(run_secret_probe(&ctx, first).await);
                } else {
                    checks.push(
                        CheckMeta {
                            track: None,
                            kind: None,
                            secret_key: None,
                            backend: None,
                            help_url: setup.docs_url.clone(),
                            started: Instant::now(),
                        }
                        .finish(
                            SetupVerifyStatus::Unsupported,
                            None,
                            format!(
                                "Plugin '{plugin}' does not declare a live verification probe."
                            ),
                            None,
                            &[],
                        ),
                    );
                }
            }
        }
    }

    let latency_ms = elapsed_ms(started);
    let ok = !checks.is_empty() && checks.iter().all(|c| c.ok);
    let primary = checks.iter().find(|c| !c.ok).unwrap_or(&checks[0]).clone();
    let cached_auth = ctx.cached_auth.lock().unwrap_or_else(|e| e.into_inner()).take();
    let report = if let Some(rem) = remaining_budget(ctx.deadline) {
        let spec_clone = req.spec.clone();
        let enabled = req.enabled;
        let store_clone = req.secret_store.clone();
        let probe_clone: Arc<dyn SetupProbe> = match cached_auth {
            Some(auth) => Arc::new(CachedAuthProbe { inner: Arc::clone(&req.probe), auth }),
            None => Arc::clone(&req.probe),
        };
        tokio::time::timeout(
            rem,
            tokio::task::spawn_blocking(move || {
                evaluate_plugin_setup(&spec_clone, enabled, &store_clone, probe_clone.as_ref())
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
    } else {
        None
    };
    Ok(SetupVerifyResponse {
        ok,
        plugin: plugin.to_string(),
        status: primary.status,
        target: opts.target,
        kind: primary.kind,
        secret_key: primary.secret_key,
        http_status: primary.http_status,
        latency_ms,
        message: primary.message,
        recovery: primary.recovery,
        help_url: primary.help_url,
        checks,
        checked_at_ms: epoch_now_ms(),
        setup: report,
    })
}

/// Handles `POST /api/plugins/{name}/setup/verify` (untrusted-HTTP fail-closed, zero secret echo).
pub async fn api_verify_plugin_setup(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    plugin_id: &str,
    body: HttpSetupVerifyBody,
    opts: &SetupVerifyOptions,
) -> Result<SetupVerifyResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "POST /api/plugins/:id/setup/verify")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let mut eff_opts = opts.clone();
    if let Some(target) = body.target {
        eff_opts = eff_opts.with_target(target);
    }
    let res = execute_setup_verify(
        SetupVerifyRequest {
            spec,
            enabled: *enabled,
            secret_key: body.secret_key.as_deref(),
            secret_store: env.secret_store,
            probe,
        },
        &eff_opts,
    )
    .await?;
    if let (Some((st, caller)), Some(ref report)) = (env.store, &res.setup) {
        crate::plugin_setup::sync_plugin_setup_inbox_blocking(st, report, caller);
    }
    Ok(res)
}

fn merge_json_maps(dst: &mut Map<String, Value>, src: Map<String, Value>) {
    for (k, v) in src {
        match (dst.get_mut(&k), v) {
            (Some(Value::Object(d)), Value::Object(s)) => merge_json_maps(d, s),
            (_, v) => {
                dst.insert(k, v);
            }
        }
    }
}

/// Loads and deep-merges existing `cfg_path` and optional `user_cfg_path` TOML config roots.
/// Missing files are skipped; a malformed existing file returns `Err` so callers fail closed.
pub fn load_merged_config_root(
    cfg_path: Option<&Path>,
    user_cfg_path: Option<&Path>,
) -> Result<Option<Map<String, Value>>, String> {
    let mut merged = Map::new();
    let mut loaded = false;
    for path in [cfg_path, user_cfg_path].into_iter().flatten() {
        if !path.is_file() {
            continue;
        }
        if let Value::Object(obj) = load_config_json(path)? {
            merge_json_maps(&mut merged, obj);
            loaded = true;
        }
    }
    Ok(loaded.then_some(merged))
}

fn registered_builtin_setup_specs() -> Vec<PluginSpec> {
    let default_policy = PluginPolicyConfig::default();
    let mut out = Vec::new();
    for entry in registered_builtin_plugins() {
        let Some(toml) = entry.manifest_toml else { continue };
        if let Ok(spec) =
            plugin_spec_from_manifest_toml(&entry.name, toml, PathBuf::new(), &default_policy)
        {
            if spec.setup.as_ref().is_some_and(|s| !s.is_empty()) {
                out.push(spec);
            }
        }
    }
    out
}

/// Inserts registered built-in plugins declaring a non-empty `[setup]` stanza into `by_name`
/// without overwriting existing `builtin_plugin_roots`, config, or `PluginHost` entries.
pub fn insert_registered_builtin_setup_specs(by_name: &mut BTreeMap<String, PluginSpec>) {
    for spec in registered_builtin_setup_specs() {
        by_name.entry(spec.name.clone()).or_insert(spec);
    }
}

fn apply_setup_overlay_enabled(
    spec: &mut PluginSpec,
    entry_enabled: bool,
    cfg_path: Option<&Path>,
    user_cfg_path: Option<&Path>,
) -> bool {
    let manifest_default_enabled = spec.default_enabled;
    if entry_enabled && spec.groups.is_empty() && spec.default_enabled == Some(false) {
        spec.default_enabled = Some(true);
    }
    let host_ctx = HostContext {
        config_path: cfg_path.map(Path::to_path_buf),
        ..spec.host.clone()
    };
    let empty_cfgs = BTreeMap::new();
    let empty_groups = BTreeMap::new();
    apply_host_config_and_groups_with_overlay(
        std::slice::from_mut(spec),
        &host_ctx,
        user_cfg_path,
        &empty_cfgs,
        &empty_groups,
    );
    let enabled = entry_enabled && spec.has_any_enabled_group();
    spec.default_enabled = manifest_default_enabled;
    enabled
}

/// Re-evaluates `enabled` for existing `PluginHost` setup entries against the merged
/// `(cfg_path, user_cfg_path)` config when an explicit `user_cfg_path` overlay file exists,
/// while honoring Store-level `store_enabled` flags (so `/api/plugins/{name}/toggle` disables
/// stay effective) and failing closed on malformed config files.
pub fn reconcile_setup_entries_with_overlay(
    entries: &mut [(PluginSpec, bool)],
    cfg_path: Option<&Path>,
    user_cfg_path: Option<&Path>,
    store_enabled: &BTreeMap<String, bool>,
) {
    if !user_cfg_path.is_some_and(Path::is_file) {
        return;
    }
    let merged_res = load_merged_config_root(cfg_path, user_cfg_path);
    for (spec, enabled) in entries.iter_mut() {
        let Ok(ref merged_root) = merged_res else {
            *enabled = false;
            continue;
        };
        let store_ok = store_enabled.get(&spec.name).copied().unwrap_or(*enabled);
        let mut check_spec = spec.clone();
        if check_spec.default_enabled == Some(false) {
            check_spec.default_enabled = Some(true);
            if check_spec.groups.is_empty() {
                check_spec.group_configs.remove(&check_spec.name);
            }
        }
        let cfg_ok = match merged_root.as_ref() {
            Some(root) => is_spec_enabled_in_config(&check_spec, Some(root), None, None),
            None => true,
        };
        *enabled = apply_setup_overlay_enabled(spec, store_ok && cfg_ok, cfg_path, user_cfg_path);
    }
}

fn load_builtin_root_specs(
    root: &Path,
    cfg_path: Option<&Path>,
    user_cfg_path: Option<&Path>,
) -> Vec<PluginSpec> {
    if root.is_file() || (root.is_dir() && root.join("plugin.toml").is_file()) {
        return load_spec_from_path_with_overlay(root, cfg_path, user_cfg_path, true)
            .into_iter()
            .collect();
    }
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|d| d.path())).collect();
    subdirs.sort();
    subdirs
        .into_iter()
        .filter(|sub| sub.is_dir() && sub.join("plugin.toml").is_file())
        .filter_map(|sub| load_spec_from_path_with_overlay(&sub, cfg_path, user_cfg_path, true).ok())
        .collect()
}

/// Appends built-in plugins that declare a non-empty `[setup]` stanza (from `builtin_roots`,
/// scanning one subdirectory level for container directories, and `registered_builtin_plugins()`)
/// when not already present in `entries` or listed in `removed`. Existing `PluginHost` /
/// config-referenced entries always win, manifest `default_enabled` is preserved after applying
/// explicit config overrides, and malformed existing config files fail closed (`enabled = false`).
pub fn append_builtin_setup_entries(
    entries: &mut Vec<(PluginSpec, bool)>,
    builtin_roots: &[PathBuf],
    cfg_path: Option<&Path>,
    user_cfg_path: Option<&Path>,
    removed: &BTreeSet<String>,
) {
    let mut seen: BTreeSet<String> = entries.iter().map(|(s, _)| s.name.clone()).collect();
    let merged_res = load_merged_config_root(cfg_path, user_cfg_path);
    let mut extra: BTreeMap<String, (PluginSpec, bool)> = BTreeMap::new();

    let mut consider = |mut spec: PluginSpec| {
        if seen.contains(&spec.name) || removed.contains(&spec.name) {
            return;
        }
        if spec.setup.as_ref().is_none_or(|s| s.is_empty()) {
            return;
        }
        let entry_enabled = match merged_res {
            Ok(ref merged_root) => {
                is_spec_enabled_in_config(&spec, merged_root.as_ref(), None, None)
            }
            Err(_) => false,
        };
        let enabled = apply_setup_overlay_enabled(&mut spec, entry_enabled, cfg_path, user_cfg_path);
        seen.insert(spec.name.clone());
        extra.insert(spec.name.clone(), (spec, enabled));
    };

    for root in builtin_roots {
        for spec in load_builtin_root_specs(root, cfg_path, user_cfg_path) {
            consider(spec);
        }
    }
    for spec in registered_builtin_setup_specs() {
        consider(spec);
    }
    drop(consider);
    entries.extend(extra.into_values());

    if !removed.contains("acp") {
        let acp_source = entries
            .iter()
            .find(|(s, _)| s.name == "acp")
            .map(|(s, _)| s.clone());
        if let Some(ref acp_spec) = acp_source {
            let derived = super::providers::derive_acp_provider_specs(acp_spec);
            if !derived.is_empty() {
                for mut spec in derived {
                    if seen.contains(&spec.name) || removed.contains(&spec.name) {
                        continue;
                    }
                    let entry_enabled = match merged_res {
                        Ok(ref merged_root) => {
                            is_spec_enabled_in_config(&spec, merged_root.as_ref(), None, None)
                        }
                        Err(_) => false,
                    };
                    let enabled = apply_setup_overlay_enabled(
                        &mut spec,
                        entry_enabled,
                        cfg_path,
                        user_cfg_path,
                    );
                    seen.insert(spec.name.clone());
                    entries.push((spec, enabled));
                }
                if let Some((acp_mut, _)) = entries.iter_mut().find(|(s, _)| s.name == "acp") {
                    super::providers::shape_generic_acp_spec(acp_mut);
                }
            }
        }
    }
}

fn extract_probe_remediation(val: &Value) -> Option<&str> {
    [val.get("remediation"), val.pointer("/host/remediation")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[tokio::test]
    async fn pinned_resolver_blocks_unpinned_host_and_returns_pinned_addr() {
        let addr: SocketAddr = "93.184.216.34:443".parse().expect("addr");
        let resolver = PinnedOnlyResolver { host: "api.example.com".into(), addrs: vec![addr] };
        let ok_name = DnsName::from_str("API.EXAMPLE.COM.").expect("name");
        let got: Vec<SocketAddr> = resolver.resolve(ok_name).await.expect("pinned").collect();
        assert_eq!(got, vec![addr]);

        let bad_name = DnsName::from_str("evil.example.com").expect("name");
        assert!(resolver.resolve(bad_name).await.is_err());
    }

    #[test]
    fn reqwest_probe_client_builds_with_https_only_and_clamped_timeout() {
        let addr: SocketAddr = "93.184.216.34:443".parse().expect("addr");
        assert!(build_pinned_probe_client("api.example.com", vec![addr], MAX_VERIFY_TIMEOUT).is_ok());
        assert_eq!(
            SetupVerifyOptions::default().with_timeout(Duration::from_secs(60)).timeout(),
            MAX_VERIFY_TIMEOUT
        );
        assert_eq!(
            SetupVerifyOptions::default().with_timeout(Duration::ZERO).timeout(),
            MIN_VERIFY_TIMEOUT
        );
    }

    #[tokio::test]
    async fn reqwest_probe_client_rejects_plain_http_when_https_only() {
        let addr: SocketAddr = "93.184.216.34:80".parse().expect("addr");
        let client = build_pinned_probe_client("api.example.com", vec![addr], Duration::from_secs(1))
            .expect("client");
        let err = client.get("http://api.example.com/v1/models").send().await.expect_err("http blocked");
        assert!(err.is_builder() || err.is_request(), "unexpected err: {err}");
    }

    #[test]
    fn extract_probe_remediation_skips_null_and_blank_before_host_fallback() {
        use serde_json::json;
        assert_eq!(
            extract_probe_remediation(&json!({ "remediation": "  Install Chromium  ", "host": { "remediation": "Grant access" } })),
            Some("Install Chromium")
        );
        for empty in [json!(null), json!(""), json!("   "), json!(42)] {
            assert_eq!(
                extract_probe_remediation(&json!({ "remediation": empty, "host": { "remediation": " Grant Accessibility " } })),
                Some("Grant Accessibility")
            );
        }
        assert_eq!(
            extract_probe_remediation(&json!({ "remediation": "", "host": { "remediation": "  " } })),
            None
        );
        assert_eq!(extract_probe_remediation(&json!({})), None);
    }
}
