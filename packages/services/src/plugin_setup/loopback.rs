//! Path C 10-point fail-closed, zero-SSRF, zero-log headless loopback OAuth callback bridge and
//! out-of-band (`oob_code`) authorization-code validator (`specs/cloud.md` §4.3, `INV-CLOUD-07`).
//!
//! All scheme, authority-host, canonical-port, and raw-path checks execute strictly **before**
//! `reqwest::Url::parse` so WHATWG normalization cannot coerce integer/hex/octal IPs (such as
//! `2130706433`, `0x7f000001`, `0177.0.0.1`), backslashes, or dot-segments. Zero `callback_url`,
//! `code`, `state`, or listener response bytes are ever logged or echoed in errors or responses.

use super::verify::PinnedOnlyResolver;
use crate::secrets::{SealedEnvelopeError, SecretInput};
use impromptu_core::redact::redact_secrets;
use reqwest::header::{HeaderValue, CONNECTION, HOST};
use reqwest::redirect::Policy;
use reqwest::Url;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

/// Reserved local ports never eligible for loopback OAuth callback binding or replay
/// (Caddy admin `2019`, PostgreSQL `5432`, PgBouncer/pooler `6543`, `imp` triad `7700`/`7710`).
pub const RESERVED_LOOPBACK_PORTS: &[u16] = &[2019, 5432, 6543, 7700, 7710];
/// Maximum raw `callback_url` byte length (`1..=4096` visible ASCII bytes).
pub const MAX_CALLBACK_URL_BYTES: usize = 4096;
/// Maximum HTTP request body size for `POST /api/plugins/{name}/setup/auth/callback` (`8 KiB`).
pub const MAX_CALLBACK_BODY_BYTES: usize = 8 * 1024;
/// Maximum raw callback path byte length (`<= 128` ASCII bytes).
pub const MAX_CALLBACK_PATH_BYTES: usize = 128;
/// Minimum OAuth CSRF `state` length (`16` visible ASCII bytes).
pub const MIN_CALLBACK_STATE_BYTES: usize = 16;
/// Maximum OAuth CSRF `state` length (`512` visible ASCII bytes).
pub const MAX_CALLBACK_STATE_BYTES: usize = 512;
/// Maximum OAuth authorization `code` length (`2048` bytes).
pub const MAX_CALLBACK_CODE_BYTES: usize = 2048;
/// Maximum failed callback/OOB paste attempts before the session is locked and its PGID reaped.
pub const MAX_CALLBACK_ATTEMPTS: u8 = 3;
/// Maximum bytes drained and discarded from the CLI loopback listener's HTTP response (`16 KiB`).
pub const MAX_CALLBACK_RESPONSE_DRAIN_BYTES: usize = 16 * 1024;
/// Total timeout for the single zero-redirect loopback `GET` replay (`5 s`).
pub const CALLBACK_REPLAY_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum wait for the CLI to finish token exchange and exit after replay (`30 s`).
pub const CALLBACK_EXCHANGE_WAIT: Duration = Duration::from_secs(30);
/// Bounded retry window while waiting for the spawned CLI to bind its loopback listener (`1 s`).
pub const CALLBACK_BIND_RETRY_MAX: Duration = Duration::from_secs(1);
/// Minimum out-of-band authorization code length (`8` bytes).
pub const MIN_OOB_CODE_BYTES: usize = 8;
/// Maximum out-of-band authorization code length (`1024` bytes).
pub const MAX_OOB_CODE_BYTES: usize = 1024;

const MIN_UNPRIVILEGED_PORT: u16 = 1024;
#[cfg(target_os = "linux")]
const CALLBACK_BIND_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Closed OAuth callback query-parameter allowlist (`specs/cloud.md` §4.3 step 7).
const ALLOWED_CALLBACK_QUERY_KEYS: &[&str] = &[
    "code",
    "state",
    "scope",
    "iss",
    "session_state",
    "authuser",
    "prompt",
    "hd",
    "error",
    "error_description",
    "error_uri",
];

/// Closed set of standard RFC 6749 / OIDC `error` codes safe to echo verbatim without risking
/// reflection of arbitrary caller-supplied text.
const SAFE_OAUTH_ERROR_CODES: &[&str] = &[
    "access_denied",
    "invalid_request",
    "unauthorized_client",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
    "interaction_required",
    "login_required",
    "account_selection_required",
    "consent_required",
    "invalid_request_uri",
    "invalid_request_object",
    "request_not_supported",
    "request_uri_not_supported",
    "registration_not_supported",
];

pub const E_CALLBACK_MALFORMED: &str = "E_CALLBACK_MALFORMED";
pub const E_CALLBACK_SCHEME_DENIED: &str = "E_CALLBACK_SCHEME_DENIED";
pub const E_CALLBACK_HOST_DENIED: &str = "E_CALLBACK_HOST_DENIED";
pub const E_CALLBACK_PORT_MISMATCH: &str = "E_CALLBACK_PORT_MISMATCH";
pub const E_CALLBACK_PATH_MISMATCH: &str = "E_CALLBACK_PATH_MISMATCH";
pub const E_CALLBACK_STATE_MISMATCH: &str = "E_CALLBACK_STATE_MISMATCH";
pub const E_CALLBACK_PARAM_DENIED: &str = "E_CALLBACK_PARAM_DENIED";
pub const E_CALLBACK_OAUTH_ERROR: &str = "E_CALLBACK_OAUTH_ERROR";
pub const E_CALLBACK_FORBIDDEN: &str = "E_CALLBACK_FORBIDDEN";
pub const E_CALLBACK_NOT_FOUND: &str = "E_CALLBACK_NOT_FOUND";
pub const E_CALLBACK_ALREADY_REDEEMED: &str = "E_CALLBACK_ALREADY_REDEEMED";
pub const E_CALLBACK_INVALID_STATE: &str = "E_CALLBACK_INVALID_STATE";
pub const E_CALLBACK_LISTENER_GONE: &str = "E_CALLBACK_LISTENER_GONE";
pub const E_CALLBACK_EXPIRED: &str = "E_CALLBACK_EXPIRED";
pub const E_CALLBACK_LOCKED: &str = "E_CALLBACK_LOCKED";

/// Typed, secret-free rejection error for `POST /api/plugins/{name}/setup/auth/callback` and
/// `setup.auth_callback_sealed`. Never echoes `callback_url`, `code`, `state`, or listener output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupAuthCallbackError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub remaining_attempts: Option<u8>,
}

impl SetupAuthCallbackError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: redact_secrets(&message.into()),
            remaining_attempts: None,
        }
    }

    pub fn with_remaining_attempts(mut self, remaining: u8) -> Self {
        self.remaining_attempts = Some(remaining);
        self
    }

    pub fn locked() -> Self {
        Self::new(
            423,
            E_CALLBACK_LOCKED,
            "callback session is locked after too many invalid attempts; start a new sign-in",
        )
        .with_remaining_attempts(0)
    }

    pub fn already_redeemed() -> Self {
        Self::new(
            409,
            E_CALLBACK_ALREADY_REDEEMED,
            "callback has already been submitted for this auth session",
        )
    }

    pub fn listener_gone() -> Self {
        Self::new(
            410,
            E_CALLBACK_LISTENER_GONE,
            "loopback OAuth listener is no longer owned by the active CLI process group",
        )
    }
}

impl std::fmt::Display for SetupAuthCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SetupAuthCallbackError {}

impl From<SealedEnvelopeError> for SetupAuthCallbackError {
    fn from(err: SealedEnvelopeError) -> Self {
        Self::new(err.status, err.code, err.message)
    }
}

/// Candidate loopback `redirect_uri` + `state` extracted from a strict-`https://` consent URL
/// before verifying PGID socket ownership.
pub(super) struct LoopbackCandidate {
    /// Exact lowercase `"localhost"` or `"127.0.0.1"` recorded from `redirect_uri`.
    pub(super) expected_host: String,
    pub(super) expected_port: u16,
    pub(super) expected_path: String,
    pub(super) expected_state: SecretInput,
}

/// In-memory-only ephemeral binding pinned to a single active CLI auth session
/// (`specs/cloud.md` §4.3 step 2). `expected_state` is zeroized on drop and never serialized.
pub struct LoopbackCallbackBinding {
    pub expected_host: String,
    pub bound_loopback_ip: IpAddr,
    pub expected_port: u16,
    pub expected_path: String,
    pub expected_state: SecretInput,
    pub child_pgid: u32,
    pub redeemed: bool,
    pub failed_attempts: u8,
    pub max_attempts: u8,
}

impl std::fmt::Debug for LoopbackCallbackBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackCallbackBinding")
            .field("expected_host", &self.expected_host)
            .field("bound_loopback_ip", &self.bound_loopback_ip)
            .field("expected_port", &self.expected_port)
            .field("expected_path", &self.expected_path)
            .field("child_pgid", &self.child_pgid)
            .field("redeemed", &self.redeemed)
            .field("failed_attempts", &self.failed_attempts)
            .field("max_attempts", &self.max_attempts)
            .finish_non_exhaustive()
    }
}

impl LoopbackCallbackBinding {
    pub fn remaining_attempts(&self) -> u8 {
        self.max_attempts.saturating_sub(self.failed_attempts)
    }

    pub fn clear_state(&mut self) {
        self.expected_state = Zeroizing::new(String::new());
    }
}

/// Snapshot of the pinned socket target used for zero-DNS loopback replay.
#[derive(Debug, Clone)]
pub(super) struct ReplayTarget {
    pub(super) expected_host: String,
    pub(super) bound_loopback_ip: IpAddr,
    pub(super) expected_port: u16,
    pub(super) expected_path: String,
}

/// Outcome of pure callback URL validation (checks 2–7).
pub enum ValidatedCallback {
    /// Valid authorization-code callback ready for pre-connect PGID re-check and replay.
    Replay {
        canonical_query: Zeroizing<String>,
        code: SecretInput,
    },
    /// Valid-`state` OAuth error callback; caller must cancel & reap with zero loopback replay.
    OAuthError(&'static str),
}

impl std::fmt::Debug for ValidatedCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Replay { .. } => f.debug_struct("Replay").finish_non_exhaustive(),
            Self::OAuthError(code) => f.debug_tuple("OAuthError").field(code).finish(),
        }
    }
}

struct RawLoopbackParts<'a> {
    raw_host: &'a str,
    port: u16,
    raw_path: &'a str,
}

/// Returns `true` when `port` is in the fixed reserved denylist or caller-supplied live triad set.
pub fn is_reserved_loopback_port(port: u16, extra_reserved: &BTreeSet<u16>) -> bool {
    RESERVED_LOOPBACK_PORTS.contains(&port) || extra_reserved.contains(&port)
}

fn is_visible_ascii(s: &str) -> bool {
    s.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

fn is_allowed_raw_loopback_host(raw_host: &str) -> bool {
    raw_host.eq_ignore_ascii_case("localhost") || raw_host == "127.0.0.1"
}

fn parse_canonical_port(raw_port: &str) -> Option<u16> {
    if raw_port.is_empty()
        || raw_port.len() > 5
        || raw_port.starts_with('0')
        || !raw_port.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    raw_port.parse::<u16>().ok()
}

fn validate_raw_path(raw_path: &str) -> Result<(), SetupAuthCallbackError> {
    if !raw_path.starts_with('/') || raw_path.len() > MAX_CALLBACK_PATH_BYTES {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PATH_MISMATCH,
            "callback path must start with '/' and be at most 128 ASCII bytes",
        ));
    }
    if raw_path.contains('\\')
        || raw_path.contains("//")
        || raw_path.contains("/./")
        || raw_path.contains("/../")
        || raw_path.ends_with("/.")
        || raw_path.ends_with("/..")
    {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PATH_MISMATCH,
            "callback path contains forbidden backslash, double slash, or dot-segment",
        ));
    }
    let low = raw_path.to_ascii_lowercase();
    if low.contains("%2f") || low.contains("%2e") || low.contains("%5c") || low.contains("%00") {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PATH_MISMATCH,
            "callback path contains forbidden percent-encoded separator, dot, or NUL",
        ));
    }
    Ok(())
}

/// Executes checks 2–6 strictly on the raw string **before** `reqwest::Url::parse`.
fn parse_raw_loopback_target<'a>(
    raw: &'a str,
    extra_reserved: &BTreeSet<u16>,
    allow_query: bool,
) -> Result<RawLoopbackParts<'a>, SetupAuthCallbackError> {
    // Check 2: byte hygiene (1..=4096 visible ASCII, zero control/NUL/whitespace, zero #fragment).
    if !(1..=MAX_CALLBACK_URL_BYTES).contains(&raw.len()) || !is_visible_ascii(raw) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "callback URL must be 1..=4096 visible ASCII bytes with no whitespace or control bytes",
        ));
    }
    if raw.contains('#') {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "callback URL must not contain a fragment",
        ));
    }

    // Check 3: raw exact lowercase `http://` scheme pin.
    let Some(after_scheme) = raw.strip_prefix("http://") else {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_SCHEME_DENIED,
            "callback URL must use exact lowercase http:// scheme",
        ));
    };

    // Check 4: raw literal loopback host pin strictly before WHATWG URL normalization.
    let Some(slash_idx) = after_scheme.find('/') else {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_HOST_DENIED,
            "callback URL must include an explicit '/' path after authority",
        ));
    };
    let authority = &after_scheme[..slash_idx];
    if authority.contains('@') {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "callback URL must not contain userinfo",
        ));
    }
    if authority.bytes().any(|b| matches!(b, b'?' | b'#' | b'\\')) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_HOST_DENIED,
            "callback URL authority contains forbidden delimiter",
        ));
    }
    let Some((raw_host, raw_port)) = authority.split_once(':') else {
        if is_allowed_raw_loopback_host(authority) {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_PORT_MISMATCH,
                "callback URL must specify an explicit port",
            ));
        }
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_HOST_DENIED,
            "callback URL host must be literal localhost or 127.0.0.1",
        ));
    };
    if !is_allowed_raw_loopback_host(raw_host) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_HOST_DENIED,
            "callback URL host must be literal localhost or 127.0.0.1",
        ));
    }

    // Check 5: canonical base-10 unprivileged non-reserved port.
    let Some(port) = parse_canonical_port(raw_port) else {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PORT_MISMATCH,
            "callback URL port must be canonical base-10 digits without leading zeros",
        ));
    };
    if port < MIN_UNPRIVILEGED_PORT || is_reserved_loopback_port(port, extra_reserved) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PORT_MISMATCH,
            "callback URL port is privileged or reserved",
        ));
    }

    // Check 6: raw path hygiene strictly before WHATWG backslash/dot-segment normalization.
    let path_and_query = &after_scheme[slash_idx..];
    let raw_path = match path_and_query.find('?') {
        Some(q) if allow_query => &path_and_query[..q],
        Some(_) => {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_PATH_MISMATCH,
                "loopback redirect_uri must not contain a query string",
            ));
        }
        None => path_and_query,
    };
    validate_raw_path(raw_path)?;

    Ok(RawLoopbackParts { raw_host, port, raw_path })
}

/// Extracts a validated loopback `redirect_uri` + `state` candidate from an already-validated
/// strict-`https://` OAuth consent URL (pure parsing, zero outbound fetch).
pub(super) fn extract_loopback_candidate(
    verification_url: &str,
    extra_reserved: &BTreeSet<u16>,
) -> Option<LoopbackCandidate> {
    let parsed = Url::parse(verification_url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let mut redirect_uri: Option<String> = None;
    let mut state: Option<SecretInput> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "redirect_uri" => {
                if redirect_uri.is_some() {
                    return None;
                }
                redirect_uri = Some(v.into_owned());
            }
            "state" => {
                if state.is_some() {
                    return None;
                }
                state = Some(Zeroizing::new(v.into_owned()));
            }
            _ => {}
        }
    }
    let raw_redirect = redirect_uri?;
    let expected_state = state?;
    if !(MIN_CALLBACK_STATE_BYTES..=MAX_CALLBACK_STATE_BYTES).contains(&expected_state.len())
        || !is_visible_ascii(&expected_state)
    {
        return None;
    }
    let parts = parse_raw_loopback_target(&raw_redirect, extra_reserved, false).ok()?;
    // `specs/cloud.md` (INV-CLOUD-07): `expected_host` is strictly `"localhost"` or `"127.0.0.1"`.
    if parts.raw_host != "localhost" && parts.raw_host != "127.0.0.1" {
        return None;
    }
    if parts.raw_path.contains("..") {
        return None;
    }
    let check = Url::parse(&raw_redirect).ok()?;
    if check.scheme() != "http"
        || !check.username().is_empty()
        || check.password().is_some()
        || check.fragment().is_some()
        || check.query().is_some()
        || check.host_str() != Some(parts.raw_host)
        || check.port() != Some(parts.port)
        || check.path() != parts.raw_path
    {
        return None;
    }
    Some(LoopbackCandidate {
        expected_host: parts.raw_host.to_string(),
        expected_port: parts.port,
        expected_path: parts.raw_path.to_string(),
        expected_state,
    })
}

/// Validates a pasted `callback_url` against `binding` using checks 2–7 of the 10-point guard
/// (`specs/cloud.md` §4.3). Never touches any socket and never echoes input bytes on error.
pub fn validate_callback_url(
    raw_callback_url: &str,
    binding: &LoopbackCallbackBinding,
    extra_reserved: &BTreeSet<u16>,
) -> Result<ValidatedCallback, SetupAuthCallbackError> {
    let parts = parse_raw_loopback_target(raw_callback_url, extra_reserved, true)?;
    if parts.port != binding.expected_port
        || is_reserved_loopback_port(binding.expected_port, extra_reserved)
    {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PORT_MISMATCH,
            "callback URL port does not match the active session listener port",
        ));
    }
    if parts.raw_path != binding.expected_path {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PATH_MISMATCH,
            "callback URL path does not match the expected callback path",
        ));
    }

    // Only invoke WHATWG `Url::parse` after raw scheme, authority, port, and path are pinned.
    let url = Url::parse(raw_callback_url).map_err(|_| {
        SetupAuthCallbackError::new(400, E_CALLBACK_MALFORMED, "callback URL failed to parse")
    })?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "callback URL must not contain userinfo or fragment",
        ));
    }
    if url.scheme() != "http" {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_SCHEME_DENIED,
            "callback URL must use http:// scheme",
        ));
    }
    if !url.host_str().is_some_and(|h| h == "localhost" || h == "127.0.0.1") {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_HOST_DENIED,
            "callback URL host must be literal localhost or 127.0.0.1",
        ));
    }
    if url.port() != Some(binding.expected_port) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PORT_MISMATCH,
            "callback URL port does not match the active session listener port",
        ));
    }
    if url.path() != binding.expected_path {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PATH_MISMATCH,
            "callback URL path does not match the expected callback path",
        ));
    }

    // Check 7: constant-time `state` match & closed OAuth query-key allowlist.
    let mut state_val: Option<SecretInput> = None;
    let mut code_val: Option<SecretInput> = None;
    let mut error_val: Option<String> = None;
    let mut pairs: Vec<(String, Zeroizing<String>)> = Vec::new();
    for (k, v) in url.query_pairs() {
        let key = k.as_ref();
        if !ALLOWED_CALLBACK_QUERY_KEYS.contains(&key) {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_PARAM_DENIED,
                "callback URL contains a disallowed query parameter",
            ));
        }
        let val = Zeroizing::new(v.into_owned());
        match key {
            "state" => {
                if state_val.is_some() {
                    return Err(SetupAuthCallbackError::new(
                        400,
                        E_CALLBACK_PARAM_DENIED,
                        "callback URL contains duplicate state parameter",
                    ));
                }
                state_val = Some(val.clone());
            }
            "code" => {
                if code_val.is_some() {
                    return Err(SetupAuthCallbackError::new(
                        400,
                        E_CALLBACK_PARAM_DENIED,
                        "callback URL contains duplicate code parameter",
                    ));
                }
                code_val = Some(val.clone());
            }
            "error" => {
                if error_val.is_some() {
                    return Err(SetupAuthCallbackError::new(
                        400,
                        E_CALLBACK_PARAM_DENIED,
                        "callback URL contains duplicate error parameter",
                    ));
                }
                error_val = Some(val.as_str().to_string());
            }
            _ => {}
        }
        pairs.push((key.to_string(), val));
    }

    let Some(got_state) = state_val else {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_STATE_MISMATCH,
            "callback URL is missing required state parameter",
        ));
    };
    if binding.expected_state.is_empty()
        || got_state.as_bytes().ct_eq(binding.expected_state.as_bytes()).unwrap_u8() != 1
    {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_STATE_MISMATCH,
            "callback URL state does not match the active auth session",
        ));
    }

    if let Some(raw_err) = error_val {
        if code_val.is_some() {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_PARAM_DENIED,
                "callback URL cannot contain both code and error parameters",
            ));
        }
        let sanitized = SAFE_OAUTH_ERROR_CODES
            .iter()
            .copied()
            .find(|&c| c == raw_err)
            .unwrap_or("oauth_error");
        return Ok(ValidatedCallback::OAuthError(sanitized));
    }

    let Some(code) = code_val else {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PARAM_DENIED,
            "callback URL is missing required code parameter",
        ));
    };
    if !(1..=MAX_CALLBACK_CODE_BYTES).contains(&code.len()) {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_PARAM_DENIED,
            "callback URL code parameter must be 1..=2048 bytes",
        ));
    }

    let mut encoder = Url::parse("http://127.0.0.1/").map_err(|_| {
        SetupAuthCallbackError::new(400, E_CALLBACK_MALFORMED, "failed to encode callback query")
    })?;
    {
        let mut qp = encoder.query_pairs_mut();
        for (k, v) in &pairs {
            qp.append_pair(k, v.as_str());
        }
    }
    let canonical_query = Zeroizing::new(
        encoder
            .query()
            .ok_or_else(|| {
                SetupAuthCallbackError::new(
                    400,
                    E_CALLBACK_MALFORMED,
                    "failed to encode callback query",
                )
            })?
            .to_string(),
    );
    Ok(ValidatedCallback::Replay { canonical_query, code })
}

/// Validates an out-of-band authorization code against `^[A-Za-z0-9._~+/=#:-]{8,1024}$`
/// (zero CR/LF/whitespace/control bytes).
pub fn validate_oob_code(raw: &str) -> Result<(), SetupAuthCallbackError> {
    let ok = (MIN_OOB_CODE_BYTES..=MAX_OOB_CODE_BYTES).contains(&raw.len())
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'#' | b':' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "authorization_code must be 8..=1024 allowed single-line ASCII characters",
        ))
    }
}

/// Single `TCP_LISTEN` socket entry parsed from Linux `/proc/net/tcp` or `/proc/net/tcp6`.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProcListenSocket {
    pub(super) local_ip: IpAddr,
    pub(super) uid: u32,
    pub(super) inode: u64,
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_ipv4(hex_ip: &str) -> Option<Ipv4Addr> {
    if hex_ip.len() != 8 {
        return None;
    }
    // Linux formats `__be32` with `%08X` in host byte order.
    let word = u32::from_str_radix(hex_ip, 16).ok()?;
    Some(Ipv4Addr::from(word.to_ne_bytes()))
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_ipv6(hex_ip: &str) -> Option<Ipv6Addr> {
    if hex_ip.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for i in 0..4 {
        let word = u32::from_str_radix(&hex_ip[i * 8..(i + 1) * 8], 16).ok()?;
        bytes[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
    }
    Some(Ipv6Addr::from(bytes))
}

/// Parses `TCP_LISTEN` (`st == "0A"`) entries bound to `port` from `/proc/net/tcp{,6}`.
#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_proc_net_tcp_listeners(
    content: &str,
    port: u16,
    is_v6: bool,
) -> Vec<ProcListenSocket> {
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(_sl) = fields.next() else { continue };
        let Some(local_addr) = fields.next() else { continue };
        let Some(_rem_addr) = fields.next() else { continue };
        let Some(state) = fields.next() else { continue };
        if !state.eq_ignore_ascii_case("0A") {
            continue;
        }
        // Skip tx_queue:rx_queue (4), tr:tm->when (5), retrnsmt (6).
        let Some(uid_str) = fields.nth(3) else { continue };
        let Some(_timeout) = fields.next() else { continue };
        let Some(inode_str) = fields.next() else { continue };
        let Some((hex_ip, hex_port)) = local_addr.split_once(':') else { continue };
        let Ok(entry_port) = u16::from_str_radix(hex_port, 16) else { continue };
        if entry_port != port {
            continue;
        }
        let local_ip = if is_v6 {
            parse_proc_ipv6(hex_ip).map(IpAddr::V6)
        } else {
            parse_proc_ipv4(hex_ip).map(IpAddr::V4)
        };
        let (Some(local_ip), Ok(uid), Ok(inode)) =
            (local_ip, uid_str.parse::<u32>(), inode_str.parse::<u64>())
        else {
            continue;
        };
        if inode == 0 {
            continue;
        }
        out.push(ProcListenSocket { local_ip, uid, inode });
    }
    out
}

/// Parses `(state, pgrp)` from a Linux `/proc/<pid>/stat` line, splitting after the final `')'`
/// so process names containing spaces or parentheses cannot spoof field offsets.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat_live_pgrp(stat: &str) -> Option<u32> {
    let rparen = stat.rfind(')')?;
    let mut rest = stat[rparen + 1..].split_whitespace();
    let state = rest.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    let _ppid = rest.next()?;
    rest.next()?.parse::<u32>().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListenerProbe {
    Owned(IpAddr),
    #[cfg(target_os = "linux")]
    NotListening,
    ForeignOwner,
}

#[cfg(target_os = "linux")]
fn collect_pgid_socket_inodes(child_pgid: u32) -> BTreeSet<u64> {
    let mut inodes = BTreeSet::new();
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return inodes;
    };
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else { continue };
        if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid_path = entry.path();
        let Ok(stat) = std::fs::read_to_string(pid_path.join("stat")) else {
            continue;
        };
        if parse_proc_stat_live_pgrp(&stat) != Some(child_pgid) {
            continue;
        }
        let Ok(fd_dir) = std::fs::read_dir(pid_path.join("fd")) else {
            continue;
        };
        for fd in fd_dir.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(s) = target.to_str() else { continue };
            if let Some(ino) = s
                .strip_prefix("socket:[")
                .and_then(|t| t.strip_suffix(']'))
                .and_then(|t| t.parse::<u64>().ok())
            {
                inodes.insert(ino);
            }
        }
    }
    inodes
}

#[cfg(target_os = "linux")]
fn probe_loopback_listener(port: u16, child_pgid: u32, pinned_ip: Option<IpAddr>) -> ListenerProbe {
    if child_pgid <= 1 {
        return ListenerProbe::ForeignOwner;
    }
    // Never allow `imp`'s own process group to satisfy a child-owned loopback listener check.
    let self_pgid = nix::unistd::getpgrp().as_raw();
    if u32::try_from(self_pgid).ok() == Some(child_pgid) {
        return ListenerProbe::ForeignOwner;
    }
    let euid = nix::unistd::geteuid().as_raw();

    let v4_entries = match std::fs::read_to_string("/proc/net/tcp") {
        Ok(s) => parse_proc_net_tcp_listeners(&s, port, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return ListenerProbe::ForeignOwner,
    };
    let v6_entries = match std::fs::read_to_string("/proc/net/tcp6") {
        Ok(s) => parse_proc_net_tcp_listeners(&s, port, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return ListenerProbe::ForeignOwner,
    };

    let v4_loop: Vec<&ProcListenSocket> = v4_entries
        .iter()
        .filter(|e| e.local_ip == IpAddr::V4(Ipv4Addr::LOCALHOST))
        .collect();
    let v4_any: Vec<&ProcListenSocket> = v4_entries
        .iter()
        .filter(|e| e.local_ip == IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .collect();
    let v6_loop: Vec<&ProcListenSocket> = v6_entries
        .iter()
        .filter(|e| {
            e.local_ip == IpAddr::V6(Ipv6Addr::LOCALHOST)
                || e.local_ip == IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        })
        .collect();

    if v4_loop.is_empty() && v4_any.is_empty() && v6_loop.is_empty() {
        return ListenerProbe::NotListening;
    }

    let pgid_inodes = collect_pgid_socket_inodes(child_pgid);
    let all_owned = |list: &[&ProcListenSocket]| {
        list.iter().all(|e| e.uid == euid && pgid_inodes.contains(&e.inode))
    };

    // Fail closed if any foreign socket owns 127.0.0.1:<port>, 0.0.0.0:<port>, [::1]:<port>, or
    // [::]:<port> (defeats SO_REUSEPORT sharing and wildcard interception).
    let check_v4 = || -> ListenerProbe {
        if !v4_loop.is_empty() {
            if all_owned(&v4_loop) && all_owned(&v4_any) {
                ListenerProbe::Owned(IpAddr::V4(Ipv4Addr::LOCALHOST))
            } else {
                ListenerProbe::ForeignOwner
            }
        } else if !v4_any.is_empty() && !all_owned(&v4_any) {
            ListenerProbe::ForeignOwner
        } else {
            ListenerProbe::NotListening
        }
    };
    let check_v6 = || -> ListenerProbe {
        if !v6_loop.is_empty() {
            if all_owned(&v6_loop) {
                ListenerProbe::Owned(IpAddr::V6(Ipv6Addr::LOCALHOST))
            } else {
                ListenerProbe::ForeignOwner
            }
        } else {
            ListenerProbe::NotListening
        }
    };

    match pinned_ip {
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST)) => check_v4(),
        Some(IpAddr::V6(Ipv6Addr::LOCALHOST)) => check_v6(),
        Some(_) => ListenerProbe::ForeignOwner,
        None => match check_v4() {
            ListenerProbe::Owned(ip) => ListenerProbe::Owned(ip),
            ListenerProbe::ForeignOwner => ListenerProbe::ForeignOwner,
            ListenerProbe::NotListening => check_v6(),
        },
    }
}

#[cfg(not(target_os = "linux"))]
fn probe_loopback_listener(
    _port: u16,
    _child_pgid: u32,
    _pinned_ip: Option<IpAddr>,
) -> ListenerProbe {
    ListenerProbe::ForeignOwner
}

/// Verifies immediately before connect (check 8, anti-TOCTOU) that
/// `SocketAddr(bound_ip, port)` is still in `TCP_LISTEN` owned exclusively by a live PID inside
/// `child_pgid` with the current effective UID.
pub fn verify_bound_listener_owner(bound_ip: IpAddr, port: u16, child_pgid: u32) -> bool {
    probe_loopback_listener(port, child_pgid, Some(bound_ip)) == ListenerProbe::Owned(bound_ip)
}

/// Polls up to `max_wait` (capped at [`CALLBACK_BIND_RETRY_MAX`]) for a live PID in `child_pgid`
/// to bind `127.0.0.1:<port>` (preferred) or `[::1]`/`[::]:<port>`, aborting immediately if a
/// foreign PID/UID owns the port.
#[cfg(target_os = "linux")]
pub(super) async fn wait_for_loopback_listener_owner(
    port: u16,
    child_pgid: u32,
    max_wait: Duration,
) -> Option<IpAddr> {
    let deadline = tokio::time::Instant::now() + max_wait.min(CALLBACK_BIND_RETRY_MAX);
    loop {
        let probe = tokio::task::spawn_blocking(move || {
            probe_loopback_listener(port, child_pgid, None)
        })
        .await
        .unwrap_or(ListenerProbe::ForeignOwner);
        match probe {
            ListenerProbe::Owned(ip) => return Some(ip),
            ListenerProbe::ForeignOwner => return None,
            ListenerProbe::NotListening => {}
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        tokio::time::sleep((deadline - now).min(CALLBACK_BIND_POLL_INTERVAL)).await;
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn wait_for_loopback_listener_owner(
    _port: u16,
    _child_pgid: u32,
    _max_wait: Duration,
) -> Option<IpAddr> {
    None
}

/// Executes check 9: single zero-DNS, zero-redirect, zero-proxy, cookie-free `GET` directly to
/// `SocketAddr(bound_loopback_ip, expected_port)` with `Host: <expected_host>:<expected_port>`
/// and `Connection: close`, draining and discarding at most `16 KiB` of the response body.
pub(super) async fn replay_loopback_callback(
    target: &ReplayTarget,
    canonical_query: &Zeroizing<String>,
) -> Result<(), SetupAuthCallbackError> {
    let sock_addr = match target.bound_loopback_ip {
        IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST) => {
            SocketAddr::new(target.bound_loopback_ip, target.expected_port)
        }
        _ => return Err(SetupAuthCallbackError::listener_gone()),
    };
    let host_header_str = format!("{}:{}", target.expected_host, target.expected_port);
    let host_header = HeaderValue::from_str(&host_header_str).map_err(|_| {
        SetupAuthCallbackError::new(400, E_CALLBACK_HOST_DENIED, "invalid pinned Host header")
    })?;

    // Connect strictly to the literal loopback SocketAddr (zero DNS); attach PinnedOnlyResolver
    // as belt-and-suspenders so no hostname lookup can ever reach the system resolver.
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(CALLBACK_REPLAY_TIMEOUT)
        .timeout(CALLBACK_REPLAY_TIMEOUT)
        .pool_max_idle_per_host(0)
        .dns_resolver(Arc::new(PinnedOnlyResolver {
            host: target.expected_host.clone(),
            addrs: vec![sock_addr],
        }))
        .build()
        .map_err(|_| SetupAuthCallbackError::listener_gone())?;

    let mut req_url = Url::parse(&format!("http://{sock_addr}{}", target.expected_path))
        .map_err(|_| SetupAuthCallbackError::listener_gone())?;
    req_url.set_query(Some(canonical_query.as_str()));

    // Never inspect or format `reqwest::Error` because it may embed the URL (`code` / `state`).
    let mut resp = client
        .get(req_url)
        .header(HOST, host_header)
        .header(CONNECTION, HeaderValue::from_static("close"))
        .send()
        .await
        .map_err(|_| SetupAuthCallbackError::listener_gone())?;

    let mut drained = 0usize;
    while drained < MAX_CALLBACK_RESPONSE_DRAIN_BYTES {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                drained = drained.saturating_add(chunk.len());
            }
            Ok(None) | Err(_) => break,
        }
    }
    drop(resp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_parser_handles_parens_spaces_and_rejects_zombies() {
        assert_eq!(parse_proc_stat_live_pgrp("123 (my (weird) cli) S 1 456 456"), Some(456));
        assert_eq!(parse_proc_stat_live_pgrp("123 (dead) Z 1 456 456"), None);
        assert_eq!(parse_proc_stat_live_pgrp("123 (dead) X 1 456 456"), None);
        assert_eq!(parse_proc_stat_live_pgrp("malformed"), None);
    }

    #[test]
    fn proc_net_tcp_parser_extracts_listen_only() {
        let v4_hex = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let sample = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: {v4_hex}:D511 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 98765 1\n\
             1: {v4_hex}:D511 00000000:0000 01 00000000:00000000 00:00000000 00000000  1000        0 99999 1\n\
             2: {v4_hex}:D512 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11111 1\n"
        );
        let got = parse_proc_net_tcp_listeners(&sample, 0xD511, false);
        assert_eq!(
            got,
            vec![ProcListenSocket {
                local_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                uid: 1000,
                inode: 98765,
            }]
        );

        let v6_tail = format!("{:08X}", u32::from_ne_bytes([0, 0, 0, 1]));
        let sample_v6 = format!(
            "  sl  local_address rem_address st tx:rx tr:tm ret uid to inode\n\
             0: 000000000000000000000000{v6_tail}:05AF 00000000000000000000000000000000:0000 0A 0:0 0:0 0 1000 0 54321\n"
        );
        let got_v6 = parse_proc_net_tcp_listeners(&sample_v6, 1455, true);
        assert_eq!(
            got_v6,
            vec![ProcListenSocket {
                local_ip: IpAddr::V6(Ipv6Addr::LOCALHOST),
                uid: 1000,
                inode: 54321,
            }]
        );
    }
}
