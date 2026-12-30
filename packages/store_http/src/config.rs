//! Server configuration, discovery handshake (`HelloResponse` v2), origin/path
//! validation, and typed HTTP error mapping.

use axum::http::{header, uri::Authority, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{CommitError, MAX_STORE_FILE_ACTION_BYTES};
use crate::scopes::{redact_scope_tokens_in_text, SCOPED_STATE_CAPABILITY};
use impromptu_store::{redact_uri_passwords_in_text, ScopeError};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::time::Duration;

/// Current discovery and HTTP/SSE protocol major version.
pub const DISCOVERY_PROTOCOL_VERSION: u32 = 2;
/// Minimum compatible client protocol major version.
pub const DISCOVERY_MIN_PROTOCOL_VERSION: u32 = 1;
/// Minimum compatible client Store schema version.
pub const MIN_CLIENT_SCHEMA_VERSION: u64 = 1;
/// Canonical versioned HTTP/SSE API prefix.
pub const STORE_API_PREFIX: &str = "/api/v1";
/// Non-empty sentinel sent for `ui_version` and `asset_manifest_hash` so v1
/// discovery parsers reach protocol-version negotiation instead of failing.
pub const HELLO_NONE_SENTINEL: &str = "none";
/// Header carrying the negotiated protocol major version.
pub const PROTOCOL_VERSION_HEADER: &str = "x-imp-protocol-version";
/// Default loopback listener address.
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:7710";
/// Default inline blob upload ceiling (2 MiB).
pub const DEFAULT_MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
/// Default JSON request body ceiling (4 MiB).
pub const DEFAULT_MAX_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Minimum JSON request body ceiling (1 KiB).
pub const MIN_REQUEST_BODY_BYTES: usize = 1024;
/// Default SSE ring buffer capacity and max replay gap.
pub const DEFAULT_SSE_RESYNC_MAX_GAP: u64 = 2_000;
/// Hard ceiling on SSE ring capacity and max replay gap.
pub const MAX_SSE_RING_CAPACITY: usize = 100_000;
/// Default fixed-interval SSE heartbeat cadence (15 s).
pub const DEFAULT_SSE_HEARTBEAT_MS: u64 = 15_000;
/// Default open-SSE credential revocation poll interval (2 s).
pub const DEFAULT_SSE_REVOCATION_POLL_MS: u64 = 2_000;
/// Default safety-net backend catch-up poll interval (5 s).
pub const DEFAULT_SSE_CATCHUP_POLL_MS: u64 = 5_000;
/// Timeout for `/readyz` and `/api/hello` backend probes.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Built-in mobile WebView origins permitted by strict Bearer-only CORS.
pub const BUILTIN_MOBILE_CORS_ORIGINS: &[&str] = &[
    "capacitor://localhost",
    "https://appassets.androidplatform.net",
];
/// Static base capabilities advertised by `HelloResponse` v2 (never leaking
/// installed plugin inventory or dynamic state).
pub(crate) const BASE_DISCOVERY_CAPABILITIES: &[&str] = &[
    "store.http_v1",
    "store.events_page_v1",
    "store.incoming_trees_v1",
    SCOPED_STATE_CAPABILITY,
    "ops.dedupe_v1",
    "blobs.v1",
    "auth.exchange_v1",
    "traces.v1",
    "relay.v1",
];
/// Capability advertised in `HelloResponse` v2 when the underlying
/// `StoreBackend` supports `O(1)` `table_revs` revision tracking.
pub const TABLE_REVS_CAPABILITY: &str = "store.table_revs_v1";

const MAX_BASE_PATH_BYTES: usize = 128;
const MAX_BASE_URL_BYTES: usize = 512;
const MAX_CORS_ORIGIN_BYTES: usize = 256;
const MAX_SERVER_ROLE_BYTES: usize = 32;

/// Validated service role advertised in [`HelloResponse::role`].
///
/// Defaults to `"store"` and matches `^[a-z][a-z0-9_-]{0,31}$`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerRole(String);

impl ServerRole {
    /// Default neutral Store server role (`"store"`).
    pub fn store() -> Self {
        Self("store".to_string())
    }

    /// Parses and validates a role identifier (`[a-z][a-z0-9_-]{0,31}`).
    pub fn new(raw: impl AsRef<str>) -> Result<Self, String> {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() || trimmed.len() > MAX_SERVER_ROLE_BYTES {
            return Err(format!(
                "server role length must be 1..={MAX_SERVER_ROLE_BYTES} bytes"
            ));
        }
        let mut bytes = trimmed.bytes();
        let Some(first) = bytes.next() else {
            return Err("server role must not be empty".into());
        };
        if !first.is_ascii_lowercase()
            || !bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            return Err(format!(
                "invalid server role '{trimmed}': expected [a-z][a-z0-9_-]{{0,31}}"
            ));
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Returns the canonical role string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ServerRole {
    fn default() -> Self {
        Self::store()
    }
}

impl fmt::Display for ServerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for ServerRole {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ServerRole> for String {
    fn from(role: ServerRole) -> Self {
        role.0
    }
}

/// Canonical IPv4 or IPv6 CIDR block used by `store.http.trusted_proxies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IpCidr {
    V4 { network: Ipv4Addr, prefix_len: u8 },
    V6 { network: Ipv6Addr, prefix_len: u8 },
}

impl IpCidr {
    /// Returns `true` if `ip` falls inside this CIDR block. IPv4-mapped IPv6 addresses
    /// (`::ffff:a.b.c.d`) also match IPv4 CIDR entries.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { network, prefix_len }, IpAddr::V4(addr)) => {
                let mask = ipv4_mask(prefix_len);
                (u32::from(addr) & mask) == (u32::from(network) & mask)
            }
            (Self::V4 { network, prefix_len }, IpAddr::V6(addr)) => {
                addr.to_ipv4_mapped().is_some_and(|v4| {
                    let mask = ipv4_mask(prefix_len);
                    (u32::from(v4) & mask) == (u32::from(network) & mask)
                })
            }
            (Self::V6 { network, prefix_len }, IpAddr::V6(addr)) => {
                let mask = ipv6_mask(prefix_len);
                (u128::from(addr) & mask) == (u128::from(network) & mask)
            }
            (Self::V6 { .. }, IpAddr::V4(_)) => false,
        }
    }
}

fn ipv4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else if prefix_len >= 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix_len)
    }
}

fn ipv6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else if prefix_len >= 128 {
        u128::MAX
    } else {
        u128::MAX << (128 - prefix_len)
    }
}

impl FromStr for IpCidr {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("trusted proxy CIDR must not be empty".into());
        }
        let (ip_str, prefix_opt) = match trimmed.split_once('/') {
            Some((ip_part, pfx_part)) => {
                if pfx_part.is_empty() || !pfx_part.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!("invalid CIDR prefix length in '{trimmed}'"));
                }
                let pfx = pfx_part
                    .parse::<u8>()
                    .map_err(|_| format!("invalid CIDR prefix length in '{trimmed}'"))?;
                (ip_part, Some(pfx))
            }
            None => (trimmed, None),
        };
        let ip = ip_str
            .parse::<IpAddr>()
            .map_err(|_| format!("invalid IP address in trusted proxy CIDR '{trimmed}'"))?;
        match ip {
            IpAddr::V4(v4) => {
                let prefix_len = prefix_opt.unwrap_or(32);
                if prefix_len > 32 {
                    return Err(format!(
                        "IPv4 CIDR prefix length {prefix_len} out of range (0..=32) in '{trimmed}'"
                    ));
                }
                let network = Ipv4Addr::from(u32::from(v4) & ipv4_mask(prefix_len));
                Ok(Self::V4 { network, prefix_len })
            }
            IpAddr::V6(v6) => {
                let prefix_len = prefix_opt.unwrap_or(128);
                if prefix_len > 128 {
                    return Err(format!(
                        "IPv6 CIDR prefix length {prefix_len} out of range (0..=128) in '{trimmed}'"
                    ));
                }
                let network = Ipv6Addr::from(u128::from(v6) & ipv6_mask(prefix_len));
                Ok(Self::V6 { network, prefix_len })
            }
        }
    }
}

impl fmt::Display for IpCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4 { network, prefix_len } => write!(f, "{network}/{prefix_len}"),
            Self::V6 { network, prefix_len } => write!(f, "{network}/{prefix_len}"),
        }
    }
}

impl Serialize for IpCidr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for IpCidr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

/// Default mobile custom-scheme OIDC redirect URI (`ASWebAuthenticationSession` / Custom Tabs).
pub const DEFAULT_MOBILE_OIDC_REDIRECT_URI: &str = "impromptu://auth/callback";
/// Default Linux `tailscaled` LocalAPI Unix socket path.
pub const DEFAULT_TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";

const MAX_OIDC_CLIENT_ID_BYTES: usize = 256;
const MAX_OIDC_CLAIM_BYTES: usize = 128;
const MAX_OIDC_REDIRECT_URI_BYTES: usize = 512;

fn default_oidc_scopes() -> Vec<String> {
    vec![
        "openid".to_string(),
        "profile".to_string(),
        "email".to_string(),
    ]
}

fn default_oidc_claim_handle() -> String {
    "preferred_username".to_string()
}

fn default_proxy_header() -> String {
    "x-auth-request-email".to_string()
}

fn default_proxy_scope() -> crate::device_auth::DeviceScope {
    crate::device_auth::DeviceScope::Full
}

fn default_tailscaled_socket() -> String {
    DEFAULT_TAILSCALED_SOCKET.to_string()
}

/// Validates an OIDC endpoint/issuer URL (`https://`, or loopback `http://` unless
/// `allow_insecure_http` is set).
pub fn validate_oidc_http_url(raw: &str, allow_insecure_http: bool) -> Result<String, String> {
    let norm = validate_http_base_url(raw)?;
    let (scheme, rest) = norm
        .split_once("://")
        .ok_or_else(|| "invalid OIDC URL".to_string())?;
    if scheme == "http" && !allow_insecure_http {
        let auth = rest.split('/').next().unwrap_or("");
        let (host, _) = split_host_port(auth)?;
        if !impromptu_core::pkg::runtime::is_loopback_host(&host) {
            return Err("non-loopback OIDC URL must use https://".into());
        }
    }
    Ok(norm)
}

/// Validates an explicit OIDC `redirect_uri` allowlist entry (`https://`, loopback
/// `http://`, or `impromptu://auth/callback`).
pub fn validate_oidc_redirect_uri(raw: &str, allow_insecure_http: bool) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("OIDC redirect_uri must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_OIDC_REDIRECT_URI_BYTES {
        return Err(format!(
            "OIDC redirect_uri length must be 1..={MAX_OIDC_REDIRECT_URI_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('*')
        || trimmed.contains('#')
        || trimmed.contains('\\')
    {
        return Err("OIDC redirect_uri must not contain whitespace, '*', '#', or '\\'".into());
    }
    if trimmed == DEFAULT_MOBILE_OIDC_REDIRECT_URI {
        return Ok(trimmed.to_string());
    }
    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err("OIDC redirect_uri must include a valid scheme".into());
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err("OIDC redirect_uri must use https://, http://, or impromptu://auth/callback".into());
    }
    let (raw_auth, raw_path_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if raw_auth.is_empty() || raw_auth.contains('@') {
        return Err("OIDC redirect_uri must include host without userinfo".into());
    }
    let (host, port) = split_host_port(raw_auth)?;
    if scheme == "http"
        && !allow_insecure_http
        && !impromptu_core::pkg::runtime::is_loopback_host(&host)
    {
        return Err("non-loopback OIDC redirect_uri must use https://".into());
    }
    let (raw_path, raw_query) = match raw_path_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_path_query, None),
    };
    let path = normalize_base_path(raw_path)?;
    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443))
    );
    let auth = match port.filter(|_| !is_default_port) {
        Some(p) => format!("{host}:{p}"),
        None => host,
    };
    match raw_query {
        Some(q) => Ok(format!("{scheme}://{auth}{path}?{q}")),
        None => Ok(format!("{scheme}://{auth}{path}")),
    }
}

/// OIDC Authorization Code + PKCE (`S256`) configuration (`[store.http.auth.oidc]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcAuthConfig {
    pub enabled: bool,
    pub issuer_url: String,
    pub authorization_endpoint: String,
    pub client_id: String,
    pub client_secret: String,
    pub scopes: Vec<String>,
    pub allowed_domains: Vec<String>,
    pub allowed_groups: Vec<String>,
    pub claim_handle: String,
    pub allowed_redirect_uris: Vec<String>,
    pub allow_mobile_redirect: bool,
    pub allow_insecure_http: bool,
}

impl fmt::Debug for OidcAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcAuthConfig")
            .field("enabled", &self.enabled)
            .field("issuer_url", &self.issuer_url)
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("client_id", &self.client_id)
            .field("has_client_secret", &(!self.client_secret.trim().is_empty()))
            .field("scopes", &self.scopes)
            .field("allowed_domains", &self.allowed_domains)
            .field("allowed_groups", &self.allowed_groups)
            .field("claim_handle", &self.claim_handle)
            .field("allowed_redirect_uris", &self.allowed_redirect_uris)
            .field("allow_mobile_redirect", &self.allow_mobile_redirect)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

impl Default for OidcAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer_url: String::new(),
            authorization_endpoint: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            scopes: default_oidc_scopes(),
            allowed_domains: Vec::new(),
            allowed_groups: Vec::new(),
            claim_handle: default_oidc_claim_handle(),
            allowed_redirect_uris: Vec::new(),
            allow_mobile_redirect: true,
            allow_insecure_http: false,
        }
    }
}

impl OidcAuthConfig {
    pub fn validated(&self) -> Result<Self, String> {
        let mut out = self.clone();
        out.issuer_url = self.issuer_url.trim().to_string();
        out.authorization_endpoint = self.authorization_endpoint.trim().to_string();
        out.client_id = self.client_id.trim().to_string();
        out.claim_handle = self.claim_handle.trim().to_string();
        if out.claim_handle.is_empty() {
            out.claim_handle = default_oidc_claim_handle();
        }
        if out.claim_handle.len() > MAX_OIDC_CLAIM_BYTES
            || out.claim_handle.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("store.http.auth.oidc.claim_handle is invalid".into());
        }
        if out.client_secret.chars().any(char::is_control) {
            return Err("store.http.auth.oidc.client_secret must not contain control characters".into());
        }
        let mut scopes = Vec::new();
        for s in &self.scopes {
            let t = s.trim();
            if t.is_empty() || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err("store.http.auth.oidc.scopes entries must be non-empty tokens".into());
            }
            if !scopes.iter().any(|x| x == t) {
                scopes.push(t.to_string());
            }
        }
        if scopes.is_empty() {
            scopes = default_oidc_scopes();
        } else if !scopes.iter().any(|s| s == "openid") {
            scopes.insert(0, "openid".to_string());
        }
        out.scopes = scopes;

        let mut allowed_domains = Vec::new();
        for d in &self.allowed_domains {
            let norm = d.trim().to_ascii_lowercase();
            if norm.is_empty()
                || norm.contains('@')
                || norm.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err("store.http.auth.oidc.allowed_domains contains an invalid domain".into());
            }
            if !allowed_domains.contains(&norm) {
                allowed_domains.push(norm);
            }
        }
        out.allowed_domains = allowed_domains;

        let mut allowed_groups = Vec::new();
        for g in &self.allowed_groups {
            let t = g.trim();
            if t.is_empty() || t.chars().any(char::is_control) {
                return Err("store.http.auth.oidc.allowed_groups contains an invalid group".into());
            }
            if !allowed_groups.iter().any(|x| x == t) {
                allowed_groups.push(t.to_string());
            }
        }
        out.allowed_groups = allowed_groups;

        let mut redirects = Vec::new();
        for raw in &self.allowed_redirect_uris {
            let norm = validate_oidc_redirect_uri(raw, self.allow_insecure_http)?;
            if !redirects.contains(&norm) {
                redirects.push(norm);
            }
        }
        out.allowed_redirect_uris = redirects;

        if !out.authorization_endpoint.is_empty() {
            out.authorization_endpoint =
                validate_oidc_http_url(&out.authorization_endpoint, self.allow_insecure_http)?;
        }

        if self.enabled {
            out.issuer_url = validate_oidc_http_url(&out.issuer_url, self.allow_insecure_http)?;
            if out.client_id.is_empty()
                || out.client_id.len() > MAX_OIDC_CLIENT_ID_BYTES
                || out.client_id.chars().any(char::is_control)
            {
                return Err(format!(
                    "store.http.auth.oidc.client_id must be 1..={MAX_OIDC_CLIENT_ID_BYTES} bytes when enabled"
                ));
            }
        } else if !out.issuer_url.is_empty() {
            out.issuer_url = validate_oidc_http_url(&out.issuer_url, self.allow_insecure_http)?;
        }
        Ok(out)
    }
}

/// Opt-in trusted reverse-proxy identity header auth (`[store.http.auth.proxy]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyAuthConfig {
    pub enabled: bool,
    #[serde(default = "default_proxy_header")]
    pub header: String,
    pub allowed_domains: Vec<String>,
    #[serde(default = "default_proxy_scope")]
    pub default_scope: crate::device_auth::DeviceScope,
}

impl Default for ProxyAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            header: default_proxy_header(),
            allowed_domains: Vec::new(),
            default_scope: default_proxy_scope(),
        }
    }
}

impl ProxyAuthConfig {
    pub fn validated(&self, trusted_proxies: &[IpCidr]) -> Result<Self, String> {
        let header = self.header.trim().to_ascii_lowercase();
        if header.is_empty()
            || header.len() > 128
            || header
                .bytes()
                .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        {
            return Err("store.http.auth.proxy.header must be a valid HTTP header name".into());
        }
        if matches!(
            header.as_str(),
            "authorization" | "cookie" | "host" | "origin" | "x-forwarded-for"
        ) || header.starts_with("tailscale-")
        {
            return Err(format!(
                "store.http.auth.proxy.header cannot use reserved header '{header}'"
            ));
        }
        let mut allowed_domains = Vec::new();
        for d in &self.allowed_domains {
            let norm = d.trim().to_ascii_lowercase();
            if norm.is_empty()
                || norm.contains('@')
                || norm.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err("store.http.auth.proxy.allowed_domains contains an invalid domain".into());
            }
            if !allowed_domains.contains(&norm) {
                allowed_domains.push(norm);
            }
        }
        if self.enabled && trusted_proxies.is_empty() {
            return Err(
                "store.http.auth.proxy.enabled requires non-empty store.http.trusted_proxies"
                    .into(),
            );
        }
        Ok(Self {
            enabled: self.enabled,
            header,
            allowed_domains,
            default_scope: self.default_scope,
        })
    }
}

/// Opt-in Unix-socket `tailscaled` `whois` identity auth (`[store.http.auth.tailscale]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TailscaleIdentityConfig {
    pub identity_auth: bool,
    pub serve_socket: String,
    #[serde(default = "default_tailscaled_socket")]
    pub tailscaled_socket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_daemon_uid: Option<u32>,
    /// Optional exact `Tailscale-User-Login` (`TailscaleOwnerLogin`, matched
    /// case-insensitively) permitted to claim initial `Owner` access in Mode A.
    pub owner_login: String,
    /// Enable single-winner atomic CAS first-owner claim on an unowned Store
    /// when `owner_login` is empty (personal tailnet Mode A default).
    pub auto_claim_owner: bool,
    pub allow_users: Vec<String>,
    pub read_only_users: Vec<String>,
}

impl Default for TailscaleIdentityConfig {
    fn default() -> Self {
        Self {
            identity_auth: false,
            serve_socket: String::new(),
            tailscaled_socket: default_tailscaled_socket(),
            expected_daemon_uid: None,
            owner_login: String::new(),
            auto_claim_owner: false,
            allow_users: Vec::new(),
            read_only_users: Vec::new(),
        }
    }
}

impl TailscaleIdentityConfig {
    pub fn validated(&self) -> Result<Self, String> {
        let serve_socket = self.serve_socket.trim().to_string();
        if serve_socket.chars().any(char::is_control) {
            return Err("store.http.auth.tailscale.serve_socket must not contain control characters".into());
        }
        let tailscaled_socket = self.tailscaled_socket.trim().to_string();
        if tailscaled_socket.is_empty() || tailscaled_socket.chars().any(char::is_control) {
            return Err("store.http.auth.tailscale.tailscaled_socket must be a valid path".into());
        }
        let owner_login = if self.owner_login.trim().is_empty() {
            if self.owner_login.chars().any(char::is_control) {
                return Err(
                    "store.http.auth.tailscale.owner_login must not contain control characters"
                        .into(),
                );
            }
            String::new()
        } else {
            let clean =
                crate::tailscale::sanitize_tailscale_human_login(&self.owner_login).ok_or_else(
                    || {
                        format!(
                            "store.http.auth.tailscale.owner_login contains invalid or non-human login '{}'",
                            self.owner_login
                        )
                    },
                )?;
            clean.to_ascii_lowercase()
        };
        let mut allow_users = Vec::new();
        for u in &self.allow_users {
            let clean = crate::tailscale::sanitize_tailscale_human_login(u).ok_or_else(|| {
                format!("store.http.auth.tailscale.allow_users contains invalid login '{u}'")
            })?;
            let lc = clean.to_ascii_lowercase();
            if !allow_users.contains(&lc) {
                allow_users.push(lc);
            }
        }
        let mut read_only_users = Vec::new();
        for u in &self.read_only_users {
            let clean = crate::tailscale::sanitize_tailscale_human_login(u).ok_or_else(|| {
                format!("store.http.auth.tailscale.read_only_users contains invalid login '{u}'")
            })?;
            let lc = clean.to_ascii_lowercase();
            if !read_only_users.contains(&lc) {
                read_only_users.push(lc);
            }
        }
        if !owner_login.is_empty() && read_only_users.contains(&owner_login) {
            return Err(
                "store.http.auth.tailscale.owner_login must not also appear in read_only_users"
                    .into(),
            );
        }
        if self.identity_auth {
            if serve_socket.is_empty() {
                return Err(
                    "store.http.auth.tailscale.identity_auth requires non-empty serve_socket"
                        .into(),
                );
            }
            if allow_users.is_empty() && owner_login.is_empty() && !self.auto_claim_owner {
                return Err(
                    "store.http.auth.tailscale.identity_auth requires non-empty allow_users, owner_login, or auto_claim_owner = true"
                        .into(),
                );
            }
        }
        Ok(Self {
            identity_auth: self.identity_auth,
            serve_socket,
            tailscaled_socket,
            expected_daemon_uid: self.expected_daemon_uid,
            owner_login,
            auto_claim_owner: self.auto_claim_owner,
            allow_users,
            read_only_users,
        })
    }
}

/// Multi-provider human authentication settings (`[store.http.auth]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub oidc: OidcAuthConfig,
    pub proxy: ProxyAuthConfig,
    pub tailscale: TailscaleIdentityConfig,
}

impl AuthConfig {
    pub fn validated(&self, trusted_proxies: &[IpCidr]) -> Result<Self, String> {
        Ok(Self {
            oidc: self.oidc.validated()?,
            proxy: self.proxy.validated(trusted_proxies)?,
            tailscale: self.tailscale.validated()?,
        })
    }
}

/// Configuration for `packages/store_http`, matching `[config_schema]`
/// (`x-section = "store.http"`) in `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StoreHttpConfig {
    pub bind: String,
    pub base_path: String,
    pub cors_origins: Vec<String>,
    pub trusted_proxies: Vec<IpCidr>,
    pub allow_remote: bool,
    pub public_url: String,
    pub url: String,
    pub token_env: String,
    pub token_file: String,
    pub enable_tailscale_probe: bool,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub max_blob_bytes: usize,
    pub max_request_body_bytes: usize,
    pub sse_ring_capacity: usize,
    pub sse_max_gap: u64,
    pub sse_heartbeat_ms: u64,
    pub sse_revocation_poll_ms: u64,
    pub sse_catchup_poll_ms: u64,
    pub read_only: bool,
    pub auth: AuthConfig,
    pub traces: crate::traces::TraceConfig,
    pub push: crate::push::PushConfig,
}

impl Default for StoreHttpConfig {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND_ADDR.to_string(),
            base_path: String::new(),
            cors_origins: Vec::new(),
            trusted_proxies: Vec::new(),
            allow_remote: false,
            public_url: String::new(),
            url: String::new(),
            token_env: String::new(),
            token_file: String::new(),
            enable_tailscale_probe: false,
            allow_funnel: false,
            funnel_allow_paths: Vec::new(),
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            max_request_body_bytes: DEFAULT_MAX_REQUEST_BODY_BYTES,
            sse_ring_capacity: DEFAULT_SSE_RESYNC_MAX_GAP as usize,
            sse_max_gap: DEFAULT_SSE_RESYNC_MAX_GAP,
            sse_heartbeat_ms: DEFAULT_SSE_HEARTBEAT_MS,
            sse_revocation_poll_ms: DEFAULT_SSE_REVOCATION_POLL_MS,
            sse_catchup_poll_ms: DEFAULT_SSE_CATCHUP_POLL_MS,
            read_only: false,
            auth: AuthConfig::default(),
            traces: crate::traces::TraceConfig::default(),
            push: crate::push::PushConfig::default(),
        }
    }
}

impl StoreHttpConfig {
    /// Returns the configured non-empty `public_url` if set.
    pub fn public_url_opt(&self) -> Option<&str> {
        let t = self.public_url.trim();
        (!t.is_empty()).then_some(t)
    }

    /// Validates and normalizes all fields, returning a canonical copy.
    pub fn validated(&self) -> Result<Self, String> {
        self.validated_with_opts(false)
    }

    pub(crate) fn validated_with_opts(&self, allow_loopback_http_push: bool) -> Result<Self, String> {
        let bind = self.bind.trim().to_string();
        if bind.is_empty() || bind.chars().any(char::is_control) {
            return Err("store.http.bind must be a non-empty socket address".into());
        }
        let base_path = normalize_base_path(&self.base_path)?;
        let mut cors_origins = Vec::with_capacity(self.cors_origins.len());
        for raw in &self.cors_origins {
            let norm = validate_cors_origin(raw)?;
            if !cors_origins.contains(&norm) {
                cors_origins.push(norm);
            }
        }
        let mut trusted_proxies = Vec::with_capacity(self.trusted_proxies.len());
        for cidr in &self.trusted_proxies {
            if !trusted_proxies.contains(cidr) {
                trusted_proxies.push(*cidr);
            }
        }
        let public_url = if self.public_url.trim().is_empty() {
            if self.public_url.chars().any(char::is_control) {
                return Err("store.http.public_url must not contain control characters".into());
            }
            String::new()
        } else {
            validate_http_base_url(&self.public_url)?
        };
        let url = if self.url.trim().is_empty() {
            if self.url.chars().any(char::is_control) {
                return Err("store.http.url must not contain control characters".into());
            }
            String::new()
        } else {
            validate_http_base_url(&self.url)?
        };
        let token_env = self.token_env.trim().to_string();
        if !token_env.is_empty() {
            let b = token_env.as_bytes();
            if !(b[0].is_ascii_alphabetic() || b[0] == b'_')
                || !b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                return Err(
                    "store.http.token_env must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never a raw secret)"
                        .into(),
                );
            }
        }
        if self.token_file.chars().any(char::is_control) {
            return Err("store.http.token_file must not contain control characters".into());
        }
        let token_file = self.token_file.trim().to_string();
        if !token_env.is_empty() && !token_file.is_empty() {
            return Err("store.http.token_env and store.http.token_file are mutually exclusive".into());
        }
        let funnel_allow_paths =
            crate::tailscale::normalize_funnel_allow_paths(&self.funnel_allow_paths, &base_path)?;
        if !(1..=MAX_STORE_FILE_ACTION_BYTES).contains(&self.max_blob_bytes) {
            return Err(format!(
                "store.http.max_blob_bytes must be in 1..={MAX_STORE_FILE_ACTION_BYTES}"
            ));
        }
        if !(MIN_REQUEST_BODY_BYTES..=MAX_STORE_FILE_ACTION_BYTES)
            .contains(&self.max_request_body_bytes)
        {
            return Err(format!(
                "store.http.max_request_body_bytes must be in {MIN_REQUEST_BODY_BYTES}..={MAX_STORE_FILE_ACTION_BYTES}"
            ));
        }
        if !(1..=MAX_SSE_RING_CAPACITY).contains(&self.sse_ring_capacity) {
            return Err(format!(
                "store.http.sse_ring_capacity must be in 1..={MAX_SSE_RING_CAPACITY}"
            ));
        }
        if !(1..=MAX_SSE_RING_CAPACITY as u64).contains(&self.sse_max_gap) {
            return Err(format!(
                "store.http.sse_max_gap must be in 1..={MAX_SSE_RING_CAPACITY}"
            ));
        }
        if !(100..=300_000).contains(&self.sse_heartbeat_ms) {
            return Err("store.http.sse_heartbeat_ms must be in 100..=300000".into());
        }
        if !(50..=60_000).contains(&self.sse_revocation_poll_ms) {
            return Err("store.http.sse_revocation_poll_ms must be in 50..=60000".into());
        }
        if !(50..=300_000).contains(&self.sse_catchup_poll_ms) {
            return Err("store.http.sse_catchup_poll_ms must be in 50..=300000".into());
        }
        let auth = self.auth.validated(&trusted_proxies)?;
        let traces = self.traces.validated()?;
        let push = self.push.validated_with_opts(allow_loopback_http_push)?;
        Ok(Self {
            bind,
            base_path,
            cors_origins,
            trusted_proxies,
            allow_remote: self.allow_remote,
            public_url,
            url,
            token_env,
            token_file,
            enable_tailscale_probe: self.enable_tailscale_probe,
            allow_funnel: self.allow_funnel,
            funnel_allow_paths,
            max_blob_bytes: self.max_blob_bytes,
            max_request_body_bytes: self.max_request_body_bytes,
            sse_ring_capacity: self.sse_ring_capacity,
            sse_max_gap: self.sse_max_gap,
            sse_heartbeat_ms: self.sse_heartbeat_ms,
            sse_revocation_poll_ms: self.sse_revocation_poll_ms,
            sse_catchup_poll_ms: self.sse_catchup_poll_ms,
            read_only: self.read_only,
            auth,
            traces,
            push,
        })
    }
}

/// Normalizes an optional URL mount prefix (`""` or `"/a/b"`, no trailing `/`).
pub fn normalize_base_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("store.http.base_path must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(String::new());
    }
    if !trimmed.starts_with('/') {
        return Err(format!(
            "store.http.base_path '{trimmed}' must start with '/'"
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') || trimmed.contains("//") {
        return Err(format!(
            "store.http.base_path '{trimmed}' must not contain '?', '#', or '//'"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "store.http.base_path '{trimmed}' contains unsupported characters"
        ));
    }
    let stripped = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if stripped.len() > MAX_BASE_PATH_BYTES {
        return Err(format!(
            "store.http.base_path exceeds {MAX_BASE_PATH_BYTES} bytes"
        ));
    }
    for seg in stripped[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "store.http.base_path '{trimmed}' must not contain empty or dot segments"
            ));
        }
    }
    Ok(stripped.to_string())
}

/// Validates and normalizes an explicit CORS origin (`scheme://host[:port]`).
///
/// Rejects wildcards, opaque `null`, userinfo, paths, queries, and fragments,
/// and strips default `:80` (HTTP) and `:443` (HTTPS) ports.
pub fn validate_cors_origin(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("CORS origin must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CORS_ORIGIN_BYTES {
        return Err(format!(
            "CORS origin length must be 1..={MAX_CORS_ORIGIN_BYTES} bytes"
        ));
    }
    if trimmed.contains('*') {
        return Err("CORS origin must not contain wildcard '*'".into());
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Err("CORS origin must not allow opaque 'null' origin".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("CORS origin must not contain whitespace".into());
    }
    let Some((raw_scheme, raw_auth)) = trimmed.split_once("://") else {
        return Err("CORS origin must be <scheme>://<host>[:<port>]".into());
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "capacitor") {
        return Err("CORS origin must use http://, https://, or capacitor://".into());
    }
    if raw_auth.is_empty()
        || raw_auth
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@'))
    {
        return Err("CORS origin must not include userinfo, path, query, or fragment".into());
    }
    let (host, port) = split_host_port(raw_auth)?;
    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443))
    );
    match port.filter(|_| !is_default_port) {
        Some(p) => Ok(format!("{scheme}://{host}:{p}")),
        None => Ok(format!("{scheme}://{host}")),
    }
}

/// Validates and normalizes an outbound HTTP(S) Store base URL
/// (`http://` or `https://`, optional normalized `base_path`).
///
/// Rejects userinfo (`@`), queries (`?`), fragments (`#`), backslashes,
/// whitespace, control characters, and dot/empty path segments, and strips
/// default `:80` (HTTP) and `:443` (HTTPS) ports and trailing slashes. Never
/// echoes the raw input so embedded credentials cannot leak in error strings.
pub fn validate_http_base_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("store base URL must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BASE_URL_BYTES {
        return Err(format!(
            "store base URL length must be 1..={MAX_BASE_URL_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("store base URL must not contain whitespace".into());
    }
    if trimmed.bytes().any(|b| matches!(b, b'?' | b'#' | b'\\')) {
        return Err("store base URL must not include query, fragment, or backslash".into());
    }
    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err("store base URL must include http:// or https:// scheme".into());
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err("store base URL must use http:// or https://".into());
    }
    let (raw_auth, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if raw_auth.is_empty() {
        return Err("store base URL must include a host".into());
    }
    if raw_auth.contains('@') {
        return Err("store base URL must not include userinfo".into());
    }
    let (host, port) = split_host_port(raw_auth)?;
    let base_path = normalize_base_path(raw_path).map_err(|_| {
        "store base URL path is invalid (must not contain '//', dot segments, or unsupported characters)"
            .to_string()
    })?;
    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443))
    );
    match port.filter(|_| !is_default_port) {
        Some(p) => Ok(format!("{scheme}://{host}:{p}{base_path}")),
        None => Ok(format!("{scheme}://{host}{base_path}")),
    }
}

pub(crate) fn parse_strict_host_port(auth: &Authority) -> Option<(String, Option<u16>)> {
    let raw = auth.as_str();
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#') || b.is_ascii_control())
    {
        return None;
    }
    split_host_port(raw).ok()
}

pub(crate) fn authority_host(raw_auth: &str) -> Option<String> {
    let auth: Authority = raw_auth.trim().parse().ok()?;
    parse_strict_host_port(&auth).map(|(h, _)| h)
}

pub(crate) fn split_host_port(raw_auth: &str) -> Result<(String, Option<u16>), String> {
    let (raw_host, raw_port) = if let Some(rest) = raw_auth.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else {
            return Err("invalid IPv6 host in origin".into());
        };
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("invalid IPv6 address in origin".into());
        }
        let port_part = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err("unexpected suffix after IPv6 host in origin".into());
        };
        (format!("[{}]", addr.to_ascii_lowercase()), port_part)
    } else if let Some((h, p)) = raw_auth.rsplit_once(':') {
        if h.contains(':') {
            return Err("unbracketed IPv6 host in origin".into());
        }
        (validate_hostname(h)?, Some(p))
    } else {
        (validate_hostname(raw_auth)?, None)
    };
    let port = match raw_port {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid port in origin".into());
            }
            let parsed = p
                .parse::<u16>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| "origin port must be in 1..=65535".to_string())?;
            Some(parsed)
        }
    };
    Ok((raw_host, port))
}

fn validate_hostname(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        return Err("invalid host in origin".into());
    }
    Ok(raw.to_ascii_lowercase())
}

/// Discovery handshake limits advertised in [`HelloResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloLimits {
    pub max_blob_bytes: usize,
    pub sse_max_gap: u64,
}

/// Discovery push metadata advertised in [`HelloResponse`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloPush {
    pub enabled: bool,
    pub modes: Vec<String>,
    pub webpush_vapid_pubkey: Option<String>,
}

/// Unauthenticated protocol v2 discovery handshake (`GET /.well-known/impromptu`
/// and `GET /api/hello`).
///
/// Intentionally omits `store_uid`, filesystem paths, user handles, plugin
/// inventory, and `mutable_tag_prefixes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloResponse {
    pub service: String,
    pub role: ServerRole,
    pub instance_id: String,
    pub display_name: Option<String>,
    pub protocol_version: u32,
    pub min_protocol_version: u32,
    pub server_version: String,
    pub store_api_prefix: String,
    pub ui_version: String,
    pub asset_manifest_hash: String,
    pub schema_version: u64,
    pub min_client_schema: u64,
    pub base_path: String,
    pub auth_modes: Vec<String>,
    pub capabilities: Vec<String>,
    pub limits: HelloLimits,
    pub push: HelloPush,
    pub oidc: Option<Value>,
}

/// Structured machine-readable HTTP error code returned in JSON error bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    #[serde(rename = "E_UNAUTHORIZED")]
    Unauthorized,
    #[serde(rename = "E_PERMISSION_DENIED")]
    PermissionDenied,
    #[serde(rename = "E_EPOCH_REVOKED")]
    EpochRevoked,
    #[serde(rename = "E_VETOED")]
    Vetoed,
    #[serde(rename = "E_PRECONDITION_FAILED")]
    PreconditionFailed,
    #[serde(rename = "E_IDEMPOTENCY_MISMATCH")]
    IdempotencyMismatch,
    #[serde(rename = "E_OP_UNKNOWN")]
    OpUnknown,
    #[serde(rename = "E_VALIDATION")]
    Validation,
    #[serde(rename = "E_NOT_FOUND")]
    NotFound,
    #[serde(rename = "E_PAYLOAD_TOO_LARGE")]
    PayloadTooLarge,
    #[serde(rename = "E_UPGRADE_REQUIRED")]
    UpgradeRequired,
    #[serde(rename = "E_DEPTH_EXCEEDED")]
    DepthExceeded,
    #[serde(rename = "E_NOT_IMPLEMENTED")]
    NotImplemented,
    #[serde(rename = "E_UNAVAILABLE")]
    Unavailable,
    #[serde(rename = "E_INTERNAL")]
    Internal,
    #[serde(rename = "E_TAILSCALE_HUMAN_REQUIRED")]
    TailscaleHumanRequired,
    #[serde(rename = "E_TAILSCALE_OWNER_MISMATCH")]
    TailscaleOwnerMismatch,
    #[serde(rename = "E_TLS_REQUIRED")]
    TlsRequired,
    #[serde(rename = "E_PAIR_CODE_USED")]
    PairCodeUsed,
    #[serde(rename = "E_PAIR_CODE_EXPIRED")]
    PairCodeExpired,
    #[serde(rename = "E_PAIR_LOCKED_OUT")]
    PairLockedOut,
    #[serde(rename = "E_OWNER_ALREADY_PAIRED")]
    OwnerAlreadyPaired,
}

/// Structured HTTP error response with URI-password redaction and sanitized
/// `401`/`403`/`500` messages so internal details and node/table existence
/// never leak.
#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
    pub(crate) veto_func: Option<String>,
    pub(crate) www_authenticate: bool,
}

fn redact_api_error_text(raw: &str) -> String {
    redact_scope_tokens_in_text(&redact_uri_passwords_in_text(raw))
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: redact_api_error_text(&message.into()),
            veto_func: None,
            www_authenticate: false,
        }
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: ErrorCode::Unauthorized,
            message: redact_api_error_text(&message.into()),
            veto_func: None,
            www_authenticate: true,
        }
    }

    /// Sanitized `403 Forbidden` that never echoes restricted node/table IDs or
    /// existence details.
    pub(crate) fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ErrorCode::PermissionDenied,
            "permission denied",
        )
    }

    pub(crate) fn forbidden_reason(message: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, ErrorCode::PermissionDenied, message)
    }

    pub(crate) fn tailscale_human_required(message: &'static str) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ErrorCode::TailscaleHumanRequired,
            message,
        )
    }

    pub(crate) fn tailscale_owner_mismatch(message: &'static str) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ErrorCode::TailscaleOwnerMismatch,
            message,
        )
    }

    pub(crate) fn tls_required(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, ErrorCode::TlsRequired, message)
    }

    pub(crate) fn pair_code_used() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::PairCodeUsed,
            "pairing code already used",
        )
    }

    pub(crate) fn pair_code_expired() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::PairCodeExpired,
            "pairing code expired",
        )
    }

    pub(crate) fn pair_locked_out() -> Self {
        Self::new(
            StatusCode::LOCKED,
            ErrorCode::PairLockedOut,
            "cloud bootstrap pairing is locked out after too many failed attempts; run 'imp pair --cloud-bootstrap --regenerate'",
        )
    }

    pub(crate) fn owner_already_paired() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            ErrorCode::OwnerAlreadyPaired,
            "an active owner device is already paired; pass --add-device to authorize another device",
        )
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, ErrorCode::Validation, message)
    }

    pub(crate) fn unsupported_media_type(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ErrorCode::Validation,
            message,
        )
    }

    pub(crate) fn not_found(message: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, message)
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, ErrorCode::PreconditionFailed, message)
    }

    pub(crate) fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::PayloadTooLarge,
            message,
        )
    }

    pub(crate) fn unprocessable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            message,
        )
    }

    pub(crate) fn unavailable(message: &'static str) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Unavailable,
            message,
        )
    }

    /// Sanitized `500 Internal Server Error` that never leaks backend or
    /// authorizer internals.
    pub(crate) fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "internal server error",
        )
    }

    pub(crate) fn from_commit_error(err: CommitError) -> Self {
        match err {
            CommitError::PreconditionFailed(msg) => Self::conflict(msg),
            CommitError::IdempotencyConflict(msg) => {
                Self::new(StatusCode::CONFLICT, ErrorCode::IdempotencyMismatch, msg)
            }
            CommitError::PermissionDenied(_) => Self::forbidden(),
            CommitError::Vetoed { func, reason } => Self {
                status: StatusCode::FORBIDDEN,
                code: ErrorCode::Vetoed,
                message: redact_api_error_text(&format!("commit vetoed by '{func}': {reason}")),
                veto_func: Some(redact_api_error_text(&func)),
                www_authenticate: false,
            },
            CommitError::Validation(msg) => Self::bad_request(msg),
            CommitError::DepthExceeded { depth, max } => Self::new(
                StatusCode::LOOP_DETECTED,
                ErrorCode::DepthExceeded,
                format!("commit hook depth {depth} exceeded maximum {max}"),
            ),
            CommitError::Backend(_) => Self::internal(),
        }
    }

    /// Maps a [`ScopeError`] to a sanitized HTTP error without echoing raw
    /// `st1.*` tokens, signing secrets, or cross-scope existence details.
    pub(crate) fn from_scope_error(err: ScopeError) -> Self {
        match err {
            ScopeError::MalformedToken(_) => Self::unauthorized("malformed scope token"),
            ScopeError::InvalidSignature => Self::unauthorized("invalid scope token signature"),
            ScopeError::Expired { .. } => Self::unauthorized("scope token expired"),
            ScopeError::EpochRevoked { .. } => Self::new(
                StatusCode::FORBIDDEN,
                ErrorCode::EpochRevoked,
                "scope token epoch revoked",
            ),
            ScopeError::StoreUidMismatch { .. } => Self::forbidden_reason("store_uid mismatch"),
            ScopeError::ActorMismatch { .. } => {
                Self::forbidden_reason("scope token actor mismatch")
            }
            ScopeError::AttenuationViolation(_) => {
                Self::forbidden_reason("scope token attenuation violation")
            }
            ScopeError::EpochRegression { .. } => {
                Self::forbidden_reason("scope epoch regression denied")
            }
            ScopeError::WriteDenied { .. }
            | ScopeError::ScopeEscape(_)
            | ScopeError::OwnerRequired(_)
            | ScopeError::Unavailable => Self::forbidden(),
            ScopeError::InvalidScopeId(_)
            | ScopeError::InvalidClaims(_)
            | ScopeError::AmbiguousWriteScope
            | ScopeError::InvalidDescriptor(_) => Self::bad_request(err.to_string()),
            ScopeError::Backend(_) => Self::internal(),
        }
    }

    /// Maps a [`ScopeError`] raised while authenticating/binding a presented
    /// `ScopeToken`, keeping invalid token claims strictly `401`/`403`.
    pub(crate) fn from_scope_token_auth_error(err: ScopeError) -> Self {
        match err {
            ScopeError::InvalidScopeId(_) | ScopeError::InvalidClaims(_) => {
                Self::unauthorized("invalid scope token")
            }
            ScopeError::InvalidDescriptor(_) => Self::forbidden(),
            other => Self::from_scope_error(other),
        }
    }

    pub(crate) fn from_rpc_error(err: RpcError) -> Self {
        match RpcErrorCode::from_code(err.code) {
            Some(RpcErrorCode::Unauthorized) => Self::unauthorized("authentication required"),
            Some(RpcErrorCode::Forbidden) => Self::forbidden(),
            Some(RpcErrorCode::NotFound) => Self::not_found("not found"),
            Some(RpcErrorCode::PreconditionFailed) => Self::conflict(err.message),
            Some(
                RpcErrorCode::ParseError
                | RpcErrorCode::InvalidRequest
                | RpcErrorCode::InvalidParams,
            ) => Self::bad_request(err.message),
            Some(RpcErrorCode::Timeout | RpcErrorCode::Upstream | RpcErrorCode::Cancelled) => {
                Self::unavailable("store temporarily unavailable")
            }
            _ => Self::internal(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "ok": false,
            "code": self.code,
            "error": redact_api_error_text(&self.message),
        });
        if let Some(func) = self.veto_func {
            body["func"] = Value::String(redact_api_error_text(&func));
        }
        let mut resp = (self.status, Json(body)).into_response();
        let headers = resp.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            HeaderName::from_static(PROTOCOL_VERSION_HEADER),
            HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
        );
        if self.www_authenticate {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        resp
    }
}
