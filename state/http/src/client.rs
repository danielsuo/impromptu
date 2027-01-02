//! Outbound-only [`HttpStoreBackend`] (`impl StoreBackend`) over
//! `StoreHttpServer`'s `/api/hello`, `/api/auth/status`, and `/api/v1/*`
//! HTTP/SSE protocol.

use crate::client_sse::{
    percent_encode, run_sse_loop, HttpEventStream, HttpSseStats, HttpWatchOptions, JitterRng,
    ReconnectBackoff, SseSink, EVENT_STREAM_CHANNEL_CAPACITY,
};
use crate::config::{
    normalize_base_path, validate_http_base_url, ErrorCode, HelloResponse,
    DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, TABLE_REVS_CAPABILITY,
};
use crate::handlers::{
    AuthStatusResponse, CommitRequest, EnsureTablesRequest, OpBootRequest, OpCompleteRequest,
    OpReserveRequest, PruneEventsRequest, QueryRequest, ReadProjectionOpts, ReadRequest,
    ScratchRequest, TableRevsRequest,
};
use crate::leases_blobs::{
    sha256_hex, validate_sha256_hex, BlobMetadata, LeaseAcquireRequest, LeaseReleaseRequest,
    LeaseRenewRequest, LeaseResponse,
};
use crate::scoped_tokens::{
    parse_uid_bound_token, SCOPED_ACCESS_PREFIX, SCOPED_CHILD_PREFIX, STORE_UID_HEADER,
};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    canonical_caller_principal, validate_boot_id, validate_client_op_id, validate_request_hash,
    validate_table_revs_request, CommitError, CommitMeta, CommitOp, CommitResult, Handle,
    IncomingTreeQuery, IncomingTreeResult, Node, OpCompletion, OpReserveResult, OpStatusRecord,
    Precondition, ScratchCommitRequest, ScratchCommitResponse, StoreBackend, StoreExportRequest,
    StoreExportResult, StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    TaggedPageQuery, TaggedPageResult, WatchFilter, MAX_STORE_FILE_ACTION_BYTES,
};
use impromptu_store::conformance::BackendCapabilities;
use impromptu_store::pubsub::PublishHub;
use impromptu_store::{generate_store_secret, redact_uri_passwords_in_text, StoreError};
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::runtime::{Handle as RtHandle, RuntimeFlavor};
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Default TCP connect timeout for outbound HTTP/SSE requests (5 s).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default total timeout for unary HTTP requests (30 s).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Default idle timeout between SSE chunks before reconnecting (45 s).
pub const DEFAULT_SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// Default maximum retries for transient transport failures.
pub const DEFAULT_MAX_RETRIES: usize = 3;
/// Hard ceiling on configured retry attempts.
pub const MAX_CLIENT_RETRIES: usize = 32;

const MIN_TIMEOUT: Duration = Duration::from_millis(1);
const MAX_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const MIN_SSE_IDLE_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_FAILOVER_URLS: usize = 16;
const REDACTED_TOKEN: &str = "<redacted>";

/// Zeroized Bearer credential for [`HttpStoreClientConfig`].
///
/// Never exposes the raw token in `Debug` output or validation errors, and
/// compares equality in constant time.
#[derive(Clone)]
pub struct BearerToken(Zeroizing<String>);

impl BearerToken {
    /// Validates and wraps a non-empty Bearer token suitable for an HTTP
    /// `Authorization: Bearer <token>` header.
    pub fn new(raw: impl Into<String>) -> Result<Self, HttpStoreError> {
        let owned = Zeroizing::new(raw.into());
        let trimmed = owned.trim();
        if trimmed.is_empty()
            || !trimmed.is_ascii()
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(HttpStoreError::Config(
                "bearer token must be non-empty printable ASCII without whitespace".into(),
            ));
        }
        let header_probe = Zeroizing::new(format!("Bearer {trimmed}"));
        if HeaderValue::from_str(header_probe.as_str()).is_err() {
            return Err(HttpStoreError::Config(
                "bearer token contains invalid HTTP header characters".into(),
            ));
        }
        Ok(Self(Zeroizing::new(trimmed.to_string())))
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn pinned_store_uid(&self) -> Option<&str> {
        let s = self.0.as_str();
        parse_uid_bound_token(s, SCOPED_ACCESS_PREFIX)
            .or_else(|| parse_uid_bound_token(s, SCOPED_CHILD_PREFIX))
            .map(|(uid, _)| uid)
    }

    fn to_sensitive_header(&self) -> Result<HeaderValue, HttpStoreError> {
        let raw = Zeroizing::new(format!("Bearer {}", self.0.as_str()));
        let mut hv = HeaderValue::from_str(raw.as_str()).map_err(|_| {
            HttpStoreError::Config("bearer token contains invalid HTTP header characters".into())
        })?;
        hv.set_sensitive(true);
        Ok(hv)
    }

    fn to_sensitive_scope_header(&self) -> Result<HeaderValue, HttpStoreError> {
        if !self.0.starts_with(impromptu_store::SCOPE_TOKEN_PREFIX) {
            return Err(HttpStoreError::Config(
                "scope token must carry the 'st1.' prefix".into(),
            ));
        }
        let mut hv = HeaderValue::from_str(self.0.as_str()).map_err(|_| {
            HttpStoreError::Config("scope token contains invalid HTTP header characters".into())
        })?;
        hv.set_sensitive(true);
        Ok(hv)
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BearerToken").field(&REDACTED_TOKEN).finish()
    }
}

impl PartialEq for BearerToken {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.0.as_bytes()))
    }
}

impl Eq for BearerToken {}

fn redact_client_text(raw: &str, token: &str) -> String {
    let scrubbed = redact_uri_passwords_in_text(raw);
    let scrubbed = if token.is_empty() {
        scrubbed
    } else {
        scrubbed.replace(token, REDACTED_TOKEN)
    };
    crate::scopes::redact_scope_tokens_in_text(&scrubbed)
}

/// Configuration for an outbound-only [`HttpStoreBackend`].
#[derive(Clone, PartialEq)]
pub struct HttpStoreClientConfig {
    /// Primary Store HTTP(S) base URL (optional `base_path`; no userinfo,
    /// query, or fragment).
    pub base_url: String,
    /// Optional ordered failover replica base URLs sharing the same Store.
    pub failover_urls: Vec<String>,
    /// Zeroized Bearer token (always redacted in `Debug` and errors).
    pub auth: BearerToken,
    /// Optional zeroized signed `st1.*` `ScopeToken` sent in
    /// `x-impromptu-scope-token` on every authenticated HTTP request and SSE
    /// subscription (always redacted in `Debug` and errors). Callers may also
    /// pass a signed `st1.*` token directly as `auth`.
    pub scope_token: Option<BearerToken>,
    /// Protocol major version sent in `x-imp-protocol-version` and negotiated
    /// against `/api/hello`.
    pub protocol_version: u32,
    /// Bounded TCP connect timeout.
    pub connect_timeout: Duration,
    /// Bounded total timeout for unary HTTP requests and SSE response headers.
    pub request_timeout: Duration,
    /// Bounded idle timeout between SSE chunks before reconnecting.
    pub sse_idle_timeout: Duration,
    /// Maximum retry attempts on transient transport errors.
    pub max_retries: usize,
    /// `max_body_bytes` requested on `StoreBackend` reads and queries so nodes
    /// larger than the default inline preview are not silently truncated.
    pub max_read_body_bytes: usize,
    /// When `true`, synthesizes a fresh `client_op_id` for commits that omit
    /// one so bare `commit()` calls also retry idempotently after ambiguous
    /// transport drops. Defaults to `false` to preserve `client_op_id: None`
    /// on emitted `StoreEvent`s.
    pub auto_client_op_id: bool,
    /// Bounded jittered backoff for retries and SSE reconnects.
    pub backoff: ReconnectBackoff,
}

impl HttpStoreClientConfig {
    /// Creates a configuration with safe bounded defaults.
    pub fn new(base_url: impl Into<String>, auth: BearerToken) -> Self {
        Self {
            base_url: base_url.into(),
            failover_urls: Vec::new(),
            auth,
            scope_token: None,
            protocol_version: DISCOVERY_PROTOCOL_VERSION,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            sse_idle_timeout: DEFAULT_SSE_IDLE_TIMEOUT,
            max_retries: DEFAULT_MAX_RETRIES,
            max_read_body_bytes: MAX_STORE_FILE_ACTION_BYTES,
            auto_client_op_id: false,
            backoff: ReconnectBackoff::default(),
        }
    }

    /// Attaches a signed `st1.*` `ScopeToken` carried in
    /// `x-impromptu-scope-token` on all authenticated HTTP requests and SSE
    /// subscriptions.
    pub fn with_scope_token(mut self, scope_token: BearerToken) -> Self {
        self.scope_token = Some(scope_token);
        self
    }

    /// Validates and normalizes all fields, returning a canonical copy.
    pub fn validated(&self) -> Result<Self, HttpStoreError> {
        let tok = self.auth.as_str();
        let base_url = validate_http_base_url(&self.base_url)
            .map_err(|e| HttpStoreError::Config(redact_client_text(&e, tok)))?;
        if self.failover_urls.len() > MAX_FAILOVER_URLS {
            return Err(HttpStoreError::Config(format!(
                "failover_urls exceeds maximum {MAX_FAILOVER_URLS} entries"
            )));
        }
        let mut failover_urls = Vec::with_capacity(self.failover_urls.len());
        for raw in &self.failover_urls {
            let norm = validate_http_base_url(raw)
                .map_err(|e| HttpStoreError::Config(redact_client_text(&e, tok)))?;
            if norm != base_url && !failover_urls.contains(&norm) {
                failover_urls.push(norm);
            }
        }
        if self.protocol_version == 0 {
            return Err(HttpStoreError::Config(
                "protocol_version must be >= 1".into(),
            ));
        }
        if !(MIN_TIMEOUT..=MAX_REQUEST_TIMEOUT).contains(&self.connect_timeout) {
            return Err(HttpStoreError::Config(
                "connect_timeout must be in 1ms..=300s".into(),
            ));
        }
        if !(MIN_TIMEOUT..=MAX_REQUEST_TIMEOUT).contains(&self.request_timeout) {
            return Err(HttpStoreError::Config(
                "request_timeout must be in 1ms..=300s".into(),
            ));
        }
        if !(MIN_SSE_IDLE_TIMEOUT..=MAX_SSE_IDLE_TIMEOUT).contains(&self.sse_idle_timeout) {
            return Err(HttpStoreError::Config(
                "sse_idle_timeout must be in 50ms..=600s".into(),
            ));
        }
        if self.max_retries > MAX_CLIENT_RETRIES {
            return Err(HttpStoreError::Config(format!(
                "max_retries must be in 0..={MAX_CLIENT_RETRIES}"
            )));
        }
        if self.max_read_body_bytes == 0 || self.max_read_body_bytes > MAX_STORE_FILE_ACTION_BYTES {
            return Err(HttpStoreError::Config(format!(
                "max_read_body_bytes must be in 1..={MAX_STORE_FILE_ACTION_BYTES}"
            )));
        }
        if let Some(ref st) = self.scope_token {
            st.to_sensitive_scope_header()?;
            if self.auth.as_str().starts_with(impromptu_store::SCOPE_TOKEN_PREFIX)
                && &self.auth != st
            {
                return Err(HttpStoreError::Config(
                    "auth and scope_token must not carry conflicting st1. tokens".into(),
                ));
            }
        }
        self.backoff.validate()?;
        Ok(Self {
            base_url,
            failover_urls,
            auth: self.auth.clone(),
            scope_token: self.scope_token.clone(),
            protocol_version: self.protocol_version,
            connect_timeout: self.connect_timeout,
            request_timeout: self.request_timeout,
            sse_idle_timeout: self.sse_idle_timeout,
            max_retries: self.max_retries,
            max_read_body_bytes: self.max_read_body_bytes,
            auto_client_op_id: self.auto_client_op_id,
            backoff: self.backoff,
        })
    }
}

impl fmt::Debug for HttpStoreClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tok = self.auth.as_str();
        let redacted_failovers: Vec<String> = self
            .failover_urls
            .iter()
            .map(|u| redact_client_text(u, tok))
            .collect();
        f.debug_struct("HttpStoreClientConfig")
            .field("base_url", &redact_client_text(&self.base_url, tok))
            .field("failover_urls", &redacted_failovers)
            .field("auth", &self.auth)
            .field("scope_token", &self.scope_token)
            .field("protocol_version", &self.protocol_version)
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("sse_idle_timeout", &self.sse_idle_timeout)
            .field("max_retries", &self.max_retries)
            .field("max_read_body_bytes", &self.max_read_body_bytes)
            .field("auto_client_op_id", &self.auto_client_op_id)
            .field("backoff", &self.backoff)
            .finish()
    }
}

/// Typed, secret-redacted error returned by [`HttpStoreBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpStoreError {
    Config(String),
    Unauthorized(String),
    Forbidden(String),
    Vetoed { func: String, reason: String },
    PreconditionFailed(String),
    IdempotencyConflict(String),
    OpUnknown(String),
    UpgradeRequired(String),
    Validation(String),
    NotFound(String),
    PayloadTooLarge(String),
    DepthExceeded { depth: u32, max: u32 },
    NotImplemented(String),
    Unavailable(String),
    Server { status: u16, message: String },
    Transport(String),
    Protocol(String),
}

impl HttpStoreError {
    /// Returns the corresponding wire [`ErrorCode`] when applicable.
    pub const fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::Unauthorized(_) => Some(ErrorCode::Unauthorized),
            Self::Forbidden(_) => Some(ErrorCode::PermissionDenied),
            Self::Vetoed { .. } => Some(ErrorCode::Vetoed),
            Self::PreconditionFailed(_) => Some(ErrorCode::PreconditionFailed),
            Self::IdempotencyConflict(_) => Some(ErrorCode::IdempotencyMismatch),
            Self::OpUnknown(_) => Some(ErrorCode::OpUnknown),
            Self::UpgradeRequired(_) => Some(ErrorCode::UpgradeRequired),
            Self::Validation(_) => Some(ErrorCode::Validation),
            Self::NotFound(_) => Some(ErrorCode::NotFound),
            Self::PayloadTooLarge(_) => Some(ErrorCode::PayloadTooLarge),
            Self::DepthExceeded { .. } => Some(ErrorCode::DepthExceeded),
            Self::NotImplemented(_) => Some(ErrorCode::NotImplemented),
            Self::Unavailable(_) => Some(ErrorCode::Unavailable),
            Self::Server { .. } => Some(ErrorCode::Internal),
            Self::Config(_) | Self::Transport(_) | Self::Protocol(_) => None,
        }
    }

    /// Returns `true` strictly for transient transport or `502`/`503`/`504`
    /// unavailability errors (never `400`/`401`/`403`/`409`/`426`/`500`).
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Transport(_) | Self::Unavailable(_))
    }

    /// Maps fail-closed into [`CommitError`].
    pub fn into_commit_error(self) -> CommitError {
        match self {
            Self::Unauthorized(m) => CommitError::PermissionDenied(format!("E_UNAUTHORIZED: {m}")),
            Self::Forbidden(m) => CommitError::PermissionDenied(m),
            Self::Vetoed { func, reason } => CommitError::Vetoed { func, reason },
            Self::PreconditionFailed(m) => CommitError::PreconditionFailed(m),
            Self::IdempotencyConflict(m) => CommitError::IdempotencyConflict(m),
            Self::OpUnknown(m) => CommitError::PreconditionFailed(format!("E_OP_UNKNOWN: {m}")),
            Self::Validation(m) | Self::PayloadTooLarge(m) => CommitError::Validation(m),
            Self::DepthExceeded { depth, max } => CommitError::DepthExceeded { depth, max },
            Self::UpgradeRequired(m) => CommitError::Backend(format!("E_UPGRADE_REQUIRED: {m}")),
            other => CommitError::Backend(other.to_string()),
        }
    }

    /// Maps fail-closed into [`StoreError`].
    pub fn into_store_error(self) -> StoreError {
        match self {
            Self::NotFound(m) => StoreError::NotFound(m),
            Self::Config(m) | Self::Validation(m) => StoreError::BadRequest(m),
            other @ (Self::PayloadTooLarge(_)
            | Self::PreconditionFailed(_)
            | Self::IdempotencyConflict(_)
            | Self::OpUnknown(_)
            | Self::Unauthorized(_)
            | Self::Forbidden(_)
            | Self::UpgradeRequired(_)
            | Self::Vetoed { .. }
            | Self::DepthExceeded { .. }) => StoreError::BadRequest(other.to_string()),
            other => StoreError::Internal(other.to_string()),
        }
    }
}

impl fmt::Display for HttpStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(m) => write!(f, "invalid store_http client config: {m}"),
            Self::Unauthorized(m) => write!(f, "E_UNAUTHORIZED: {m}"),
            Self::Forbidden(m) => write!(f, "E_PERMISSION_DENIED: {m}"),
            Self::Vetoed { func, reason } => write!(f, "commit vetoed by '{func}': {reason}"),
            Self::PreconditionFailed(m) => write!(f, "E_PRECONDITION_FAILED: {m}"),
            Self::IdempotencyConflict(m) => write!(f, "E_IDEMPOTENCY_MISMATCH: {m}"),
            Self::OpUnknown(m) => write!(f, "E_OP_UNKNOWN: {m}"),
            Self::UpgradeRequired(m) => write!(f, "E_UPGRADE_REQUIRED: {m}"),
            Self::Validation(m) => f.write_str(m),
            Self::NotFound(m) => write!(f, "E_NOT_FOUND: {m}"),
            Self::PayloadTooLarge(m) => write!(f, "E_PAYLOAD_TOO_LARGE: {m}"),
            Self::DepthExceeded { depth, max } => {
                write!(f, "commit hook depth {depth} exceeded maximum {max}")
            }
            Self::NotImplemented(m) => write!(f, "E_NOT_IMPLEMENTED: {m}"),
            Self::Unavailable(m) => write!(f, "E_UNAVAILABLE: {m}"),
            Self::Server { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Transport(m) => write!(f, "store_http transport error: {m}"),
            Self::Protocol(m) => write!(f, "store_http protocol error: {m}"),
        }
    }
}

impl std::error::Error for HttpStoreError {}

impl From<HttpStoreError> for CommitError {
    fn from(err: HttpStoreError) -> Self {
        err.into_commit_error()
    }
}

impl From<HttpStoreError> for StoreError {
    fn from(err: HttpStoreError) -> Self {
        err.into_store_error()
    }
}

impl From<HttpStoreError> for String {
    fn from(err: HttpStoreError) -> Self {
        err.to_string()
    }
}

/// Metadata returned by `HEAD /api/v1/blobs/{sha256}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobHead {
    pub sha256: String,
    pub mime_type: String,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct WireErrorBody {
    #[serde(default)]
    code: Option<ErrorCode>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    func: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResultEnvelope<T> {
    result: T,
    #[serde(default)]
    body_truncated: bool,
}

#[derive(Debug, Deserialize)]
struct TableRevsEnvelope {
    revs: Option<BTreeMap<String, u64>>,
}

#[derive(Debug, Deserialize)]
struct CommitDedupeEnvelope {
    commit: CommitResult,
}

#[derive(Debug, Deserialize)]
struct OpRecordEnvelope {
    #[serde(default)]
    code: Option<ErrorCode>,
    record: OpStatusRecord,
}

#[derive(Debug, Deserialize)]
struct OptOpRecordEnvelope {
    record: Option<OpStatusRecord>,
}

#[derive(Debug, Deserialize)]
struct PruneEventsEnvelope {
    deleted: u64,
}

fn parse_depth_exceeded(msg: &str) -> (u32, u32) {
    let parsed = msg
        .strip_prefix("commit hook depth ")
        .and_then(|rest| rest.split_once(" exceeded maximum "))
        .and_then(|(d, m)| Some((d.trim().parse::<u32>().ok()?, m.trim().parse::<u32>().ok()?)));
    parsed.unwrap_or((0, 0))
}

#[derive(Debug, Clone)]
pub(crate) struct HandshakeState {
    pub(crate) hello: HelloResponse,
    pub(crate) auth_status: AuthStatusResponse,
    pub(crate) api_prefix: String,
    pub(crate) initial_sync: Option<(String, u64)>,
}

#[derive(Default)]
struct EnsuredTablesCache {
    generation: u64,
    specs: HashMap<String, TableSpec>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RetryMode {
    Idempotent,
    ConnectOnly,
}

struct RequestSpec<'a> {
    method: Method,
    path: &'a str,
    authenticated: bool,
    content_type: Option<&'a str>,
    body: Option<&'a [u8]>,
    retry: RetryMode,
}

struct RawResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

pub(crate) struct ClientInner {
    pub(crate) config: HttpStoreClientConfig,
    pub(crate) endpoints: Vec<String>,
    active_endpoint: AtomicUsize,
    pub(crate) http: Client,
    pub(crate) auth_header: HeaderValue,
    pub(crate) scope_token_header: Option<HeaderValue>,
    pub(crate) rt_handle: RtHandle,
    pub(crate) stop: CancellationToken,
    pub(crate) reconnect_stop: CancellationToken,
    handshake_gate: AsyncMutex<()>,
    handshake: Mutex<Option<HandshakeState>>,
    ensured_tables: Mutex<EnsuredTablesCache>,
    last_seen_sync: Mutex<Option<(String, u64)>>,
    pub(crate) hub: Arc<PublishHub>,
    hub_stream_started: AtomicBool,
    pub(crate) sse_stats: Mutex<HttpSseStats>,
}

impl ClientInner {
    pub(crate) fn redact(&self, raw: &str) -> String {
        let scrubbed = redact_client_text(raw, self.config.auth.as_str());
        match self.config.scope_token.as_ref() {
            Some(st) => redact_client_text(&scrubbed, st.as_str()),
            None => scrubbed,
        }
    }

    pub(crate) fn active_endpoint(&self) -> usize {
        self.active_endpoint.load(Ordering::Acquire) % self.endpoints.len()
    }

    pub(crate) fn set_active_endpoint(&self, idx: usize) {
        self.active_endpoint
            .store(idx % self.endpoints.len(), Ordering::Release);
    }

    pub(crate) fn invalidate_ensured_tables(&self) {
        let mut cache = lock_or_recover(&self.ensured_tables);
        cache.generation = cache.generation.saturating_add(1);
        cache.specs.clear();
    }

    fn record_sync_headers(&self, headers: &HeaderMap) {
        let Some(seq) = headers
            .get("x-imp-store-seq")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        else {
            return;
        };
        let uid = headers
            .get("x-imp-store-uid")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        let mut store_changed = false;
        {
            let mut guard = lock_or_recover(&self.last_seen_sync);
            match guard.as_mut() {
                Some((prev_uid, prev_seq)) if prev_uid == uid => {
                    *prev_seq = (*prev_seq).max(seq);
                }
                Some(_) => {
                    *guard = Some((uid.to_string(), seq));
                    store_changed = true;
                }
                None => {
                    *guard = Some((uid.to_string(), seq));
                }
            }
        }
        if store_changed {
            self.invalidate_ensured_tables();
        }
    }

    pub(crate) fn map_http_error(&self, status: StatusCode, body: &[u8]) -> HttpStoreError {
        if status.is_redirection() {
            return HttpStoreError::Protocol(format!(
                "unexpected HTTP redirect ({}); redirects are disabled",
                status.as_u16()
            ));
        }
        let parsed = serde_json::from_slice::<WireErrorBody>(body).ok();
        let code = parsed.as_ref().and_then(|p| p.code);
        let raw_msg = parsed
            .as_ref()
            .and_then(|p| p.error.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let text = String::from_utf8_lossy(body);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("request failed")
                        .to_string()
                } else {
                    trimmed.chars().take(512).collect()
                }
            });
        let msg = self.redact(&raw_msg);

        match (status, code) {
            (StatusCode::UNAUTHORIZED, _) | (_, Some(ErrorCode::Unauthorized)) => {
                HttpStoreError::Unauthorized(msg)
            }
            (StatusCode::UPGRADE_REQUIRED, _) | (_, Some(ErrorCode::UpgradeRequired)) => {
                HttpStoreError::UpgradeRequired(msg)
            }
            (_, Some(ErrorCode::Vetoed)) => {
                let func = parsed
                    .as_ref()
                    .and_then(|p| p.func.as_deref())
                    .map(|s| self.redact(s))
                    .unwrap_or_else(|| "unknown".to_string());
                let prefix = format!("commit vetoed by '{func}': ");
                let reason = msg.strip_prefix(&prefix).unwrap_or(&msg).to_string();
                HttpStoreError::Vetoed { func, reason }
            }
            (StatusCode::FORBIDDEN, _)
            | (_, Some(ErrorCode::PermissionDenied | ErrorCode::EpochRevoked)) => {
                HttpStoreError::Forbidden(msg)
            }
            (_, Some(ErrorCode::IdempotencyMismatch)) => HttpStoreError::IdempotencyConflict(msg),
            (_, Some(ErrorCode::OpUnknown)) => HttpStoreError::OpUnknown(msg),
            (StatusCode::CONFLICT, _) | (_, Some(ErrorCode::PreconditionFailed)) => {
                HttpStoreError::PreconditionFailed(msg)
            }
            (StatusCode::PAYLOAD_TOO_LARGE, _) | (_, Some(ErrorCode::PayloadTooLarge)) => {
                HttpStoreError::PayloadTooLarge(msg)
            }
            (StatusCode::BAD_REQUEST, _) | (_, Some(ErrorCode::Validation)) => {
                HttpStoreError::Validation(msg)
            }
            (StatusCode::NOT_FOUND, _) | (_, Some(ErrorCode::NotFound)) => {
                HttpStoreError::NotFound(msg)
            }
            (StatusCode::LOOP_DETECTED, _) | (_, Some(ErrorCode::DepthExceeded)) => {
                let (depth, max) = parse_depth_exceeded(&msg);
                HttpStoreError::DepthExceeded { depth, max }
            }
            (StatusCode::NOT_IMPLEMENTED, _) | (_, Some(ErrorCode::NotImplemented)) => {
                HttpStoreError::NotImplemented(msg)
            }
            (
                StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT,
                _,
            )
            | (_, Some(ErrorCode::Unavailable)) => HttpStoreError::Unavailable(msg),
            _ => HttpStoreError::Server {
                status: status.as_u16(),
                message: msg,
            },
        }
    }

    async fn read_response_body(
        &self,
        mut resp: reqwest::Response,
    ) -> Result<Vec<u8>, HttpStoreError> {
        let mut out = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if out.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
                        return Err(HttpStoreError::PayloadTooLarge(format!(
                            "response body exceeds maximum {MAX_RESPONSE_BODY_BYTES} bytes"
                        )));
                    }
                    out.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(out),
                Err(e) => return Err(HttpStoreError::Transport(self.redact(&e.to_string()))),
            }
        }
    }

    async fn send_once(
        &self,
        endpoint_idx: usize,
        spec: &RequestSpec<'_>,
    ) -> Result<RawResponse, (HttpStoreError, bool)> {
        let url = format!("{}{}", self.endpoints[endpoint_idx], spec.path);
        let mut req = self
            .http
            .request(spec.method.clone(), &url)
            .timeout(self.config.request_timeout)
            .header(
                PROTOCOL_VERSION_HEADER,
                HeaderValue::from(self.config.protocol_version),
            );
        if spec.authenticated {
            req = req.header(header::AUTHORIZATION, self.auth_header.clone());
            if let Some(ref st_hdr) = self.scope_token_header {
                req = req.header(crate::scopes::SCOPE_TOKEN_HEADER, st_hdr.clone());
            }
            if let Some(uid) = self.config.auth.pinned_store_uid() {
                if let Ok(hv) = HeaderValue::from_str(uid) {
                    req = req.header(STORE_UID_HEADER, hv);
                }
            }
        }
        if let Some(ct) = spec.content_type {
            let hv = HeaderValue::from_str(ct).map_err(|_| {
                (
                    HttpStoreError::Validation("invalid Content-Type header".into()),
                    false,
                )
            })?;
            req = req.header(header::CONTENT_TYPE, hv);
        }
        if let Some(bytes) = spec.body {
            req = req.body(bytes.to_vec());
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let is_connect = e.is_connect();
                let err = HttpStoreError::Transport(self.redact(&e.to_string()));
                return Err((err, is_connect));
            }
        };
        let status = resp.status();
        let headers = resp.headers().clone();
        if let Some(expected_uid) = self.config.auth.pinned_store_uid() {
            if let Some(hdr_val) = headers.get(STORE_UID_HEADER) {
                let got_uid = hdr_val.to_str().map_err(|_| {
                    (
                        HttpStoreError::Forbidden("invalid x-imp-store-uid response header".into()),
                        false,
                    )
                })?;
                if got_uid.trim() != expected_uid {
                    return Err((
                        HttpStoreError::Forbidden(format!(
                            "store_uid mismatch: expected '{expected_uid}', got '{}'",
                            got_uid.trim()
                        )),
                        false,
                    ));
                }
            }
        }
        let body = if spec.method == Method::HEAD {
            Vec::new()
        } else {
            match self.read_response_body(resp).await {
                Ok(b) => b,
                Err(err) => return Err((err, false)),
            }
        };
        Ok(RawResponse {
            status,
            headers,
            body,
        })
    }

    async fn send_with_retry(&self, spec: RequestSpec<'_>) -> Result<RawResponse, HttpStoreError> {
        let mut endpoint_idx = self.active_endpoint();
        let endpoint_count = self.endpoints.len();
        let mut rng = JitterRng::from_entropy();
        let mut attempt = 0usize;

        loop {
            let outcome = self.send_once(endpoint_idx, &spec).await;
            let (err, can_retry) = match outcome {
                Ok(raw) => {
                    if matches!(
                        raw.status,
                        StatusCode::BAD_GATEWAY
                            | StatusCode::SERVICE_UNAVAILABLE
                            | StatusCode::GATEWAY_TIMEOUT
                    ) && spec.retry == RetryMode::Idempotent
                    {
                        (self.map_http_error(raw.status, &raw.body), true)
                    } else {
                        if raw.status.is_success() {
                            self.set_active_endpoint(endpoint_idx);
                            self.record_sync_headers(&raw.headers);
                        }
                        return Ok(raw);
                    }
                }
                Err((err, is_connect)) => {
                    let retryable = match spec.retry {
                        RetryMode::Idempotent => err.is_retryable(),
                        RetryMode::ConnectOnly => is_connect,
                    };
                    (err, retryable)
                }
            };

            if !can_retry
                || attempt >= self.config.max_retries
                || self.stop.is_cancelled()
                || self.reconnect_stop.is_cancelled()
            {
                return Err(err);
            }

            endpoint_idx = (endpoint_idx + 1) % endpoint_count;
            let immediate_failover = endpoint_count > 1 && attempt < endpoint_count - 1;
            if !immediate_failover {
                let delay = self
                    .config
                    .backoff
                    .delay_for(u32::try_from(attempt).unwrap_or(u32::MAX), &mut rng);
                tokio::select! {
                    biased;
                    () = self.stop.cancelled() => return Err(err),
                    () = self.reconnect_stop.cancelled() => return Err(err),
                    () = tokio::time::sleep(delay) => {}
                }
            }
            attempt += 1;
        }
    }

    fn decode_json<T: DeserializeOwned>(&self, body: &[u8]) -> Result<T, HttpStoreError> {
        serde_json::from_slice(body)
            .map_err(|e| HttpStoreError::Protocol(self.redact(&format!("invalid JSON body: {e}"))))
    }

    fn encode_json<T: Serialize>(&self, value: &T) -> Result<Vec<u8>, HttpStoreError> {
        serde_json::to_vec(value).map_err(|e| {
            HttpStoreError::Validation(self.redact(&format!("failed to encode request JSON: {e}")))
        })
    }

    async fn post_json_raw<B: Serialize>(
        &self,
        path: &str,
        payload: &B,
        retry: RetryMode,
    ) -> Result<RawResponse, HttpStoreError> {
        let bytes = self.encode_json(payload)?;
        self.send_with_retry(RequestSpec {
            method: Method::POST,
            path,
            authenticated: true,
            content_type: Some("application/json"),
            body: Some(&bytes),
            retry,
        })
        .await
    }

    async fn post_json<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        payload: &B,
        retry: RetryMode,
    ) -> Result<R, HttpStoreError> {
        let raw = self.post_json_raw(path, payload, retry).await?;
        if !raw.status.is_success() {
            return Err(self.map_http_error(raw.status, &raw.body));
        }
        self.decode_json(&raw.body)
    }

    pub(crate) async fn ensure_handshake(&self) -> Result<HandshakeState, HttpStoreError> {
        if let Some(cached) = lock_or_recover(&self.handshake).clone() {
            return Ok(cached);
        }
        let _guard = self.handshake_gate.lock().await;
        if let Some(cached) = lock_or_recover(&self.handshake).clone() {
            return Ok(cached);
        }

        // 1. Unauthenticated discovery handshake (never sends Bearer token).
        let hello_raw = self
            .send_with_retry(RequestSpec {
                method: Method::GET,
                path: "/api/hello",
                authenticated: false,
                content_type: None,
                body: None,
                retry: RetryMode::Idempotent,
            })
            .await?;
        if hello_raw.status != StatusCode::OK {
            return Err(self.map_http_error(hello_raw.status, &hello_raw.body));
        }
        let hello: HelloResponse = self.decode_json(&hello_raw.body)?;
        if hello.service != "impromptu" {
            return Err(HttpStoreError::Protocol(format!(
                "unexpected discovery service '{}'",
                self.redact(&hello.service)
            )));
        }
        if hello.min_protocol_version > hello.protocol_version {
            return Err(HttpStoreError::Protocol(format!(
                "invalid server protocol range {}..={}",
                hello.min_protocol_version, hello.protocol_version
            )));
        }
        let want = self.config.protocol_version;
        if !(hello.min_protocol_version..=hello.protocol_version).contains(&want) {
            return Err(HttpStoreError::UpgradeRequired(format!(
                "unsupported protocol version {want}; server supports {}..={}",
                hello.min_protocol_version, hello.protocol_version
            )));
        }
        if !hello.capabilities.iter().any(|c| c == "store.http_v1") {
            return Err(HttpStoreError::UpgradeRequired(
                "server does not advertise required capability 'store.http_v1'".into(),
            ));
        }
        let api_prefix = normalize_base_path(&hello.store_api_prefix).map_err(|_| {
            HttpStoreError::Protocol("server advertised invalid store_api_prefix".into())
        })?;
        if api_prefix.is_empty() {
            return Err(HttpStoreError::Protocol(
                "server advertised empty store_api_prefix".into(),
            ));
        }

        // 2. Authenticated identity + protocol-version verification.
        let auth_raw = self
            .send_with_retry(RequestSpec {
                method: Method::GET,
                path: "/api/auth/status",
                authenticated: true,
                content_type: None,
                body: None,
                retry: RetryMode::Idempotent,
            })
            .await?;
        if auth_raw.status != StatusCode::OK {
            return Err(self.map_http_error(auth_raw.status, &auth_raw.body));
        }
        let auth_status: AuthStatusResponse = self.decode_json(&auth_raw.body)?;
        if !auth_status.authenticated {
            return Err(HttpStoreError::Unauthorized(
                "server reported unauthenticated status".into(),
            ));
        }

        // 3. Seed `last_seen_sync` so an immediate `subscribe*()` never misses
        // commits racing against the initial SSE connection.
        let sync_path = format!("{api_prefix}/read");
        let sync_req = ReadRequest::Read {
            read: StoreRead::SyncMeta,
            opts: ReadProjectionOpts::default(),
        };
        let sync_env: ResultEnvelope<StoreReadResult> = self
            .post_json(&sync_path, &sync_req, RetryMode::Idempotent)
            .await?;
        let initial_sync = match sync_env.result {
            StoreReadResult::SyncMeta(meta) => {
                let pair = (meta.store_uid, meta.head_seq);
                let mut guard = lock_or_recover(&self.last_seen_sync);
                if guard.is_none() {
                    *guard = Some(pair.clone());
                }
                Some(pair)
            }
            _ => None,
        };

        let state = HandshakeState {
            hello,
            auth_status,
            api_prefix,
            initial_sync,
        };
        *lock_or_recover(&self.handshake) = Some(state.clone());
        Ok(state)
    }

    fn verify_bound_caller(&self, hs: &HandshakeState, caller: &str) -> Result<(), HttpStoreError> {
        let canon = canonical_caller_principal(caller)
            .map_err(|e| HttpStoreError::Validation(self.redact(&e)))?;
        if canon != hs.auth_status.principal.as_str() {
            return Err(HttpStoreError::Forbidden(
                "permission denied: caller does not match authenticated principal".into(),
            ));
        }
        Ok(())
    }

    fn read_opts(&self) -> ReadProjectionOpts {
        ReadProjectionOpts {
            fields: Vec::new(),
            max_body_bytes: Some(self.config.max_read_body_bytes),
        }
    }

    fn decode_op_record_response(
        &self,
        raw: RawResponse,
    ) -> Result<OpStatusRecord, HttpStoreError> {
        if raw.status == StatusCode::OK || raw.status == StatusCode::ACCEPTED {
            let env: OpRecordEnvelope = self.decode_json(&raw.body)?;
            return Ok(env.record);
        }
        if raw.status == StatusCode::CONFLICT {
            if let Ok(env) = serde_json::from_slice::<OpRecordEnvelope>(&raw.body) {
                if env.code == Some(ErrorCode::OpUnknown) {
                    return Ok(env.record);
                }
            }
        }
        Err(self.map_http_error(raw.status, &raw.body))
    }

    async fn do_commit(&self, mut req: CommitRequest) -> Result<CommitResult, HttpStoreError> {
        if let Some(ref raw_id) = req.client_op_id {
            let clean = validate_client_op_id(raw_id)
                .map_err(|e| HttpStoreError::Validation(self.redact(&e)))?;
            req.client_op_id = Some(clean);
        } else if self.config.auto_client_op_id {
            let bytes =
                generate_store_secret().map_err(|e| HttpStoreError::Transport(self.redact(&e)))?;
            req.client_op_id = Some(format!("http_{}", hex::encode(&bytes[..16])));
        }
        let retry = if req.client_op_id.is_some() {
            RetryMode::Idempotent
        } else {
            RetryMode::ConnectOnly
        };
        let hs = self.ensure_handshake().await?;
        let path = format!("{}/commit", hs.api_prefix);
        let res = self.post_json(&path, &req, retry).await;
        if let Err(ref err) = res {
            if is_missing_table_err(&err.to_string()) {
                self.invalidate_ensured_tables();
            }
        }
        res
    }

    async fn do_query<R: DeserializeOwned>(&self, req: QueryRequest) -> Result<R, HttpStoreError> {
        let hs = self.ensure_handshake().await?;
        let path = format!("{}/query", hs.api_prefix);
        let env: ResultEnvelope<R> = self.post_json(&path, &req, RetryMode::Idempotent).await?;
        if env.body_truncated {
            return Err(HttpStoreError::Protocol(format!(
                "server truncated node body exceeding max_read_body_bytes ({})",
                self.config.max_read_body_bytes
            )));
        }
        Ok(env.result)
    }

    async fn do_scratch(
        &self,
        known_tables: Vec<TableSpec>,
        req: ScratchCommitRequest,
        empty: bool,
    ) -> Result<ScratchCommitResponse, HttpStoreError> {
        let hs = self.ensure_handshake().await?;
        let path = format!("{}/scratch", hs.api_prefix);
        let body = ScratchRequest {
            req,
            known_tables,
            empty,
        };
        self.post_json(&path, &body, RetryMode::Idempotent).await
    }
}

fn is_missing_table_err(msg: &str) -> bool {
    msg.contains("is not registered") || msg.contains("no such table")
}

fn block_in_place_if_multi_thread<T>(f: impl FnOnce() -> T) -> T {
    match RtHandle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        Ok(_) | Err(_) => f(),
    }
}

fn recv_blocking<T>(rx: &std_mpsc::Receiver<T>) -> Result<T, std_mpsc::RecvError> {
    match rx.try_recv() {
        Ok(v) => Ok(v),
        Err(std_mpsc::TryRecvError::Disconnected) => Err(std_mpsc::RecvError),
        Err(std_mpsc::TryRecvError::Empty) => block_in_place_if_multi_thread(|| rx.recv()),
    }
}

struct DriverGuard {
    stop: CancellationToken,
    reconnect_stop: CancellationToken,
    hub: Arc<PublishHub>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        self.reconnect_stop.cancel();
        self.stop.cancel();
        self.hub.close();
        let handle = lock_or_recover(&self.join).take();
        if let Some(h) = handle {
            if std::thread::current().id() != h.thread().id() {
                let _ = h.join();
            }
        }
    }
}

/// Outbound-only [`StoreBackend`] client proxy speaking `StoreHttpServer`'s
/// `/api/hello` and `/api/v1/*` HTTP/SSE protocol (`is_remote_rpc() == true`).
///
/// Runs all HTTP I/O and SSE streaming on a dedicated `current_thread` Tokio
/// driver thread so synchronous `StoreBackend` calls work cleanly from plain OS
/// threads, `spawn_blocking`, and multi-thread Tokio runtimes.
#[derive(Clone)]
pub struct HttpStoreBackend {
    inner: Arc<ClientInner>,
    _driver: Arc<DriverGuard>,
}

impl fmt::Debug for HttpStoreBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active = self.active_base_url();
        let handshaken = lock_or_recover(&self.inner.handshake).is_some();
        f.debug_struct("HttpStoreBackend")
            .field("active_base_url", &active)
            .field("config", &self.inner.config)
            .field("handshaken", &handshaken)
            .finish()
    }
}

impl HttpStoreBackend {
    /// Constructs an [`HttpStoreBackend`] that performs its `/api/hello` and
    /// `/api/auth/status` handshake lazily on the first request.
    pub fn new(config: HttpStoreClientConfig) -> Result<Self, HttpStoreError> {
        let config = config.validated()?;
        let auth_header = config.auth.to_sensitive_header()?;
        let scope_token_header = config
            .scope_token
            .as_ref()
            .map(BearerToken::to_sensitive_scope_header)
            .transpose()?;
        let http = Client::builder()
            .no_proxy()
            .redirect(RedirectPolicy::none())
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|e| {
                HttpStoreError::Config(redact_client_text(&e.to_string(), config.auth.as_str()))
            })?;

        let mut endpoints = Vec::with_capacity(1 + config.failover_urls.len());
        endpoints.push(config.base_url.clone());
        endpoints.extend(config.failover_urls.iter().cloned());

        let stop = CancellationToken::new();
        let reconnect_stop = CancellationToken::new();
        let hub = Arc::new(PublishHub::default());
        let driver_stop = stop.clone();
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<RtHandle, String>>(1);
        let join = std::thread::Builder::new()
            .name("store-http-driver".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("build store_http runtime: {e}")));
                        return;
                    }
                };
                if ready_tx.send(Ok(rt.handle().clone())).is_err() {
                    return;
                }
                rt.block_on(driver_stop.cancelled());
            })
            .map_err(|e| HttpStoreError::Transport(format!("spawn store_http driver: {e}")))?;

        let rt_handle = match recv_blocking(&ready_rx) {
            Ok(Ok(h)) => h,
            Ok(Err(msg)) => {
                stop.cancel();
                let _ = join.join();
                return Err(HttpStoreError::Transport(msg));
            }
            Err(_) => {
                stop.cancel();
                let _ = join.join();
                return Err(HttpStoreError::Transport(
                    "store_http driver exited before ready".into(),
                ));
            }
        };

        let driver = Arc::new(DriverGuard {
            stop: stop.clone(),
            reconnect_stop: reconnect_stop.clone(),
            hub: Arc::clone(&hub),
            join: Mutex::new(Some(join)),
        });
        let inner = Arc::new(ClientInner {
            config,
            endpoints,
            active_endpoint: AtomicUsize::new(0),
            http,
            auth_header,
            scope_token_header,
            rt_handle,
            stop,
            reconnect_stop,
            handshake_gate: AsyncMutex::new(()),
            handshake: Mutex::new(None),
            ensured_tables: Mutex::new(EnsuredTablesCache::default()),
            last_seen_sync: Mutex::new(None),
            hub,
            hub_stream_started: AtomicBool::new(false),
            sse_stats: Mutex::new(HttpSseStats::default()),
        });
        Ok(Self {
            inner,
            _driver: driver,
        })
    }

    /// Constructs an [`HttpStoreBackend`] and eagerly negotiates `/api/hello`
    /// and `/api/auth/status`, failing fast on `401`, `403`, or `426`.
    pub fn connect(config: HttpStoreClientConfig) -> Result<Self, HttpStoreError> {
        let backend = Self::new(config)?;
        let inner = Arc::clone(&backend.inner);
        backend.run_sync(async move { inner.ensure_handshake().await })?;
        Ok(backend)
    }

    /// Returns the validated, redacted-`Debug` client configuration.
    pub fn config(&self) -> &HttpStoreClientConfig {
        &self.inner.config
    }

    /// Returns the currently selected (primary or failover) base URL.
    pub fn active_base_url(&self) -> String {
        self.inner.endpoints[self.inner.active_endpoint()].clone()
    }

    /// Returns the negotiated `/api/hello` discovery response (running the
    /// handshake lazily if needed).
    pub fn hello(&self) -> Result<HelloResponse, HttpStoreError> {
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move { inner.ensure_handshake().await.map(|h| h.hello) })
    }

    /// Returns the verified `/api/auth/status` identity response (running the
    /// handshake lazily if needed).
    pub fn auth_status(&self) -> Result<AuthStatusResponse, HttpStoreError> {
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move { inner.ensure_handshake().await.map(|h| h.auth_status) })
    }

    /// Derives [`BackendCapabilities`] from the negotiated `/api/hello`
    /// capabilities and `/api/auth/status` principal scope.
    pub fn backend_capabilities(&self) -> Result<BackendCapabilities, HttpStoreError> {
        let inner = Arc::clone(&self.inner);
        let hs = self.run_sync(async move { inner.ensure_handshake().await })?;
        let has_cap = |name: &str| hs.hello.capabilities.iter().any(|c| c == name);
        let is_human_owner = hs.auth_status.scope.is_owner() && hs.auth_status.principal.is_human();
        let has_dedupe = has_cap("ops.dedupe_v1");
        Ok(BackendCapabilities {
            persistent: true,
            has_path: false,
            is_distributed: false,
            is_remote_rpc: true,
            dynamic_table_ddl: !hs.auth_status.read_only,
            commit_dedupe: has_dedupe,
            op_reservation: has_dedupe,
            prune_events: is_human_owner && !hs.auth_status.read_only,
            deleted_node_tags: false,
            advance_after_cursor: false,
            simulate_scratch: true,
            file_action: false,
            open_sibling: false,
            drop_table: false,
            table_revs: has_cap(TABLE_REVS_CAPABILITY),
            export: is_human_owner,
            isolate_edge_kind: true,
            push_watch_filter: true,
        })
    }

    /// Returns connection, reconnect, and resync counters for the shared
    /// background SSE hub stream.
    pub fn sse_stats(&self) -> HttpSseStats {
        lock_or_recover(&self.inner.sse_stats).clone()
    }

    /// Opens a dedicated, auto-reconnecting SSE event stream over
    /// `GET /api/v1/events` with `Last-Event-ID` resume and explicit
    /// `SseMessage::Resync` propagation.
    pub fn watch_events(&self, opts: HttpWatchOptions) -> Result<HttpEventStream, HttpStoreError> {
        let clean = opts.validated()?;
        let (tx, rx) = mpsc::channel(EVENT_STREAM_CHANNEL_CAPACITY);
        let inner = Arc::clone(&self.inner);
        self.inner
            .rt_handle
            .spawn(run_sse_loop(inner, clean, SseSink::Channel(tx)));
        Ok(HttpEventStream::new(rx))
    }

    /// Acquires (or steals an expired) fenced lease via
    /// `POST /api/v1/leases/acquire`.
    pub fn acquire_lease(
        &self,
        req: &LeaseAcquireRequest,
    ) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/leases/acquire", hs.api_prefix);
            inner.post_json(&path, &req, RetryMode::ConnectOnly).await
        })
    }

    /// Renews an active fenced lease via `POST /api/v1/leases/renew`.
    pub fn renew_lease(&self, req: &LeaseRenewRequest) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/leases/renew", hs.api_prefix);
            inner.post_json(&path, &req, RetryMode::ConnectOnly).await
        })
    }

    /// Releases (or completes) a fenced lease via `POST /api/v1/leases/release`.
    pub fn release_lease(
        &self,
        req: &LeaseReleaseRequest,
    ) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/leases/release", hs.api_prefix);
            inner.post_json(&path, &req, RetryMode::ConnectOnly).await
        })
    }

    /// Uploads a content-addressed blob idempotently via
    /// `PUT /api/v1/blobs/{sha256}`.
    pub fn put_blob(
        &self,
        data: &[u8],
        mime_type: Option<&str>,
    ) -> Result<BlobMetadata, HttpStoreError> {
        if data.is_empty() {
            return Err(HttpStoreError::Validation(
                "blob body must not be empty".into(),
            ));
        }
        let digest = sha256_hex(data);
        let bytes = data.to_vec();
        let ct = mime_type.unwrap_or("application/octet-stream").to_string();
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            if bytes.len() > hs.hello.limits.max_blob_bytes {
                return Err(HttpStoreError::PayloadTooLarge(format!(
                    "blob exceeds server maximum {} bytes",
                    hs.hello.limits.max_blob_bytes
                )));
            }
            let path = format!("{}/blobs/{digest}", hs.api_prefix);
            let raw = inner
                .send_with_retry(RequestSpec {
                    method: Method::PUT,
                    path: &path,
                    authenticated: true,
                    content_type: Some(&ct),
                    body: Some(&bytes),
                    retry: RetryMode::Idempotent,
                })
                .await?;
            if raw.status != StatusCode::OK && raw.status != StatusCode::CREATED {
                return Err(inner.map_http_error(raw.status, &raw.body));
            }
            let meta: BlobMetadata = inner.decode_json(&raw.body)?;
            if meta.sha256 != digest {
                return Err(HttpStoreError::Protocol(
                    "server returned mismatched blob SHA-256 digest".into(),
                ));
            }
            Ok(meta)
        })
    }

    /// Fetches a content-addressed blob via `GET /api/v1/blobs/{sha256}` and
    /// verifies its SHA-256 digest (`Ok(None)` on `404`).
    pub fn get_blob(&self, sha256: &str) -> Result<Option<Vec<u8>>, HttpStoreError> {
        let digest =
            validate_sha256_hex(sha256).map_err(|e| HttpStoreError::Validation(e.message))?;
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/blobs/{digest}", hs.api_prefix);
            let raw = inner
                .send_with_retry(RequestSpec {
                    method: Method::GET,
                    path: &path,
                    authenticated: true,
                    content_type: None,
                    body: None,
                    retry: RetryMode::Idempotent,
                })
                .await?;
            if raw.status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if raw.status != StatusCode::OK {
                return Err(inner.map_http_error(raw.status, &raw.body));
            }
            if sha256_hex(&raw.body) != digest {
                return Err(HttpStoreError::Protocol(
                    "downloaded blob failed SHA-256 integrity check".into(),
                ));
            }
            Ok(Some(raw.body))
        })
    }

    /// Probes a content-addressed blob via `HEAD /api/v1/blobs/{sha256}`
    /// (`Ok(None)` on `404`).
    pub fn head_blob(&self, sha256: &str) -> Result<Option<BlobHead>, HttpStoreError> {
        let digest =
            validate_sha256_hex(sha256).map_err(|e| HttpStoreError::Validation(e.message))?;
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/blobs/{digest}", hs.api_prefix);
            let raw = inner
                .send_with_retry(RequestSpec {
                    method: Method::HEAD,
                    path: &path,
                    authenticated: true,
                    content_type: None,
                    body: None,
                    retry: RetryMode::Idempotent,
                })
                .await?;
            if raw.status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if raw.status != StatusCode::OK {
                return Err(inner.map_http_error(raw.status, &raw.body));
            }
            let mime_type = raw
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let size_bytes = raw
                .headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            Ok(Some(BlobHead {
                sha256: digest,
                mime_type,
                size_bytes,
            }))
        })
    }

    fn run_sync<T, F>(&self, fut: F) -> Result<T, HttpStoreError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, HttpStoreError>> + Send + 'static,
    {
        if self.inner.stop.is_cancelled() {
            return Err(HttpStoreError::Transport("store_http driver closed".into()));
        }
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.inner.rt_handle.spawn(async move {
            let _ = tx.send(fut.await);
        });
        recv_blocking(&rx)
            .map_err(|_| HttpStoreError::Transport("store_http driver dropped reply".into()))?
    }

    fn ensure_hub_stream(&self) {
        if self.inner.hub_stream_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let (store_uid, since_seq) = match lock_or_recover(&self.inner.last_seen_sync).as_ref() {
            Some((uid, seq)) => ((!uid.is_empty()).then(|| uid.clone()), Some(*seq)),
            None => (None, None),
        };
        let opts = HttpWatchOptions {
            since_seq,
            store_uid,
            ..Default::default()
        };
        let inner = Arc::clone(&self.inner);
        self.inner
            .rt_handle
            .spawn(run_sse_loop(inner, opts, SseSink::Hub));
    }
}

impl StoreBackend for HttpStoreBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        spec.validate()?;
        let seen_gen = {
            let cache = lock_or_recover(&self.inner.ensured_tables);
            if cache.specs.get(&spec.name) == Some(spec) {
                return Ok(());
            }
            cache.generation
        };
        let owned = spec.clone();
        let inner = Arc::clone(&self.inner);
        self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/tables/ensure", hs.api_prefix);
            let _: Value = inner
                .post_json(
                    &path,
                    &EnsureTablesRequest {
                        tables: vec![owned],
                    },
                    RetryMode::Idempotent,
                )
                .await?;
            Ok(())
        })?;
        let mut cache = lock_or_recover(&self.inner.ensured_tables);
        if cache.generation == seen_gen {
            cache.specs.insert(spec.name.clone(), spec.clone());
        }
        Ok(())
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let req = CommitRequest {
            preconditions: preconditions.to_vec(),
            ops: ops.to_vec(),
            ..Default::default()
        };
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move { inner.do_commit(req).await })?)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let req = CommitRequest {
            caller: Some(caller.to_string()),
            preconditions: preconditions.to_vec(),
            ops: ops.to_vec(),
            client_op_id: meta.client_op_id.clone(),
            request_hash: meta.request_hash.clone(),
            delegated_tags: meta.delegated_tags.clone(),
            initiating_principal: meta.initiating_principal.clone(),
            provenance: meta.provenance,
            wake_token: meta.wake_token.clone(),
            directive_token: None,
            caller_privilege: meta.caller_privilege,
        };
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move { inner.do_commit(req).await })?)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        let meta = CommitMeta {
            delegated_tags: delegated_tags.to_vec(),
            ..Default::default()
        };
        self.commit_with_meta(caller, preconditions, ops, &meta)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = format!(
                "{}/ops/{}?expected_request_hash={}",
                hs.api_prefix,
                percent_encode(&op_id),
                percent_encode(&req_hash),
            );
            let raw = inner
                .send_with_retry(RequestSpec {
                    method: Method::GET,
                    path: &path,
                    authenticated: true,
                    content_type: None,
                    body: None,
                    retry: RetryMode::Idempotent,
                })
                .await?;
            if raw.status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if raw.status != StatusCode::OK {
                return Err(inner.map_http_error(raw.status, &raw.body));
            }
            let env: CommitDedupeEnvelope = inner.decode_json(&raw.body)?;
            Ok(Some(env.commit))
        })?)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = format!("{}/ops/reserve", hs.api_prefix);
            let raw = inner
                .post_json_raw(
                    &path,
                    &OpReserveRequest {
                        client_op_id: op_id,
                        boot_id: boot,
                        request_hash: req_hash,
                    },
                    RetryMode::Idempotent,
                )
                .await?;
            if raw.status == StatusCode::OK {
                if let Ok(OpReserveResult::Reserved) =
                    serde_json::from_slice::<OpReserveResult>(&raw.body)
                {
                    return Ok(OpReserveResult::Reserved);
                }
            }
            let record = inner.decode_op_record_response(raw)?;
            Ok(OpReserveResult::Existing { record })
        })?)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = format!("{}/ops/renew", hs.api_prefix);
            let raw = inner
                .post_json_raw(
                    &path,
                    &OpBootRequest {
                        client_op_id: op_id,
                        boot_id: boot,
                    },
                    RetryMode::Idempotent,
                )
                .await?;
            inner.decode_op_record_response(raw)
        })?)
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = format!("{}/ops/complete", hs.api_prefix);
            let raw = inner
                .post_json_raw(
                    &path,
                    &OpCompleteRequest {
                        client_op_id: op_id,
                        boot_id: boot,
                        completion,
                    },
                    RetryMode::Idempotent,
                )
                .await?;
            inner.decode_op_record_response(raw)
        })?)
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = format!("{}/ops/fail-unknown", hs.api_prefix);
            let env: OptOpRecordEnvelope = inner
                .post_json(
                    &path,
                    &OpBootRequest {
                        client_op_id: op_id,
                        boot_id: boot,
                    },
                    RetryMode::Idempotent,
                )
                .await?;
            Ok(env.record)
        })?)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let op_id = validate_client_op_id(client_op_id)?;
        let boot = if current_boot_id.is_empty() {
            None
        } else {
            Some(validate_boot_id(current_boot_id)?)
        };
        let caller = caller.to_string();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            inner.verify_bound_caller(&hs, &caller)?;
            let path = match boot {
                Some(ref b) => format!(
                    "{}/ops/{}?boot_id={}",
                    hs.api_prefix,
                    percent_encode(&op_id),
                    percent_encode(b),
                ),
                None => format!("{}/ops/{}", hs.api_prefix, percent_encode(&op_id)),
            };
            let raw = inner
                .send_with_retry(RequestSpec {
                    method: Method::GET,
                    path: &path,
                    authenticated: true,
                    content_type: None,
                    body: None,
                    retry: RetryMode::Idempotent,
                })
                .await?;
            if raw.status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            inner.decode_op_record_response(raw).map(Some)
        })?)
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/admin/prune-events", hs.api_prefix);
            let env: PruneEventsEnvelope = inner
                .post_json(
                    &path,
                    &PruneEventsRequest { through_seq },
                    RetryMode::Idempotent,
                )
                .await?;
            Ok(env.deleted)
        })?)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let inner = Arc::clone(&self.inner);
        let opts = inner.read_opts();
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/read", hs.api_prefix);
            let env: ResultEnvelope<StoreReadResult> = inner
                .post_json(
                    &path,
                    &ReadRequest::Read { read: req, opts },
                    RetryMode::Idempotent,
                )
                .await?;
            if env.body_truncated {
                return Err(HttpStoreError::Protocol(format!(
                    "server truncated node body exceeding max_read_body_bytes ({})",
                    inner.config.max_read_body_bytes
                )));
            }
            Ok(env.result)
        })?)
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        let inner = Arc::clone(&self.inner);
        let req = QueryRequest::ActiveNodesPage {
            after_id: after_id.map(str::to_string),
            limit: Some(limit),
            opts: inner.read_opts(),
        };
        Ok(self.run_sync(async move { inner.do_query(req).await })?)
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        let inner = Arc::clone(&self.inner);
        let body = QueryRequest::TaggedPage {
            query: req.clone(),
            opts: inner.read_opts(),
        };
        Ok(self.run_sync(async move { inner.do_query(body).await })?)
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        let inner = Arc::clone(&self.inner);
        let body = QueryRequest::IncomingTree {
            query: req.clone(),
            opts: inner.read_opts(),
        };
        Ok(self.run_sync(async move { inner.do_query(body).await })?)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let body = ReadRequest::TryReadTable {
            spec: spec.clone(),
            read: req,
        };
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/read", hs.api_prefix);
            let env: ResultEnvelope<Option<StoreReadResult>> =
                inner.post_json(&path, &body, RetryMode::Idempotent).await?;
            Ok(env.result)
        })?)
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let clean = validate_table_revs_request(tables)?;
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/table_revs", hs.api_prefix);
            let env: TableRevsEnvelope = inner
                .post_json(
                    &path,
                    &TableRevsRequest { tables: clean },
                    RetryMode::Idempotent,
                )
                .await?;
            Ok(env.revs)
        })?)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        let sub = self.inner.hub.subscribe(handles, false);
        self.ensure_hub_stream();
        sub
    }

    fn subscribe_all(&self) -> StoreSubscription {
        let sub = self.inner.hub.subscribe(&[], true);
        self.ensure_hub_stream();
        sub
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        let sub = self.inner.hub.subscribe_filtered(
            handles.unwrap_or(&[]),
            handles.is_none(),
            Some(filter.clone()),
        );
        self.ensure_hub_stream();
        sub
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.inner.hub.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.inner.hub.isolated_edge_kinds()
    }

    fn is_remote_rpc(&self) -> bool {
        true
    }

    fn is_scope_bound(&self) -> bool {
        let cfg = &self.inner.config;
        cfg.scope_token.is_some() || cfg.auth.as_str().starts_with("st1.")
    }

    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let tables = known_tables.to_vec();
        let req = req.clone();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move { inner.do_scratch(tables, req, false).await })?)
    }

    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let tables = known_tables.to_vec();
        let req = req.clone();
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move { inner.do_scratch(tables, req, true).await })?)
    }

    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        let inner = Arc::clone(&self.inner);
        Ok(self.run_sync(async move {
            let hs = inner.ensure_handshake().await?;
            let path = format!("{}/admin/export", hs.api_prefix);
            inner.post_json(&path, &req, RetryMode::Idempotent).await
        })?)
    }

    fn cancel_reconnect(&self) {
        self.inner.reconnect_stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_errors_redact_bearer_token_and_uri_passwords() {
        let secret = "tok_super_secret_9f8e7d6c5b4a";
        let Ok(token) = BearerToken::new(secret) else {
            panic!("valid bearer token rejected");
        };
        assert!(!format!("{token:?}").contains(secret));
        assert!(format!("{token:?}").contains(REDACTED_TOKEN));

        // Exact token replacement runs before generic `st1.*` scrubbing so a
        // non-`st1.` token containing a delimited `st1.*` substring never
        // leaves its prefix behind.
        let mixed = "prefix_secret:st1.payload.mac";
        let mixed_out = redact_client_text(&format!("err={mixed}"), mixed);
        assert_eq!(mixed_out, format!("err={REDACTED_TOKEN}"));

        // Even an unvalidated config with userinfo and token in URL is redacted.
        let mut raw_cfg = HttpStoreClientConfig::new(
            format!("http://alice:pw_leak_123@127.0.0.1:7710/{secret}"),
            token.clone(),
        );
        raw_cfg
            .failover_urls
            .push("https://bob:pw_leak_456@127.0.0.1:7711".into());
        let cfg_dbg = format!("{raw_cfg:?}");
        assert!(!cfg_dbg.contains(secret));
        assert!(!cfg_dbg.contains("pw_leak_123"));
        assert!(!cfg_dbg.contains("pw_leak_456"));

        let Err(val_err) = raw_cfg.validated() else {
            panic!("userinfo URL must be rejected");
        };
        let err_str = val_err.to_string();
        assert!(!err_str.contains(secret));
        assert!(!err_str.contains("pw_leak_123"));

        let valid_cfg = HttpStoreClientConfig::new("http://127.0.0.1:7710", token);
        let Ok(backend) = HttpStoreBackend::new(valid_cfg) else {
            panic!("valid backend construction failed");
        };
        assert!(!format!("{backend:?}").contains(secret));

        let echoed = format!(
            "{{\"ok\":false,\"code\":\"E_VALIDATION\",\"error\":\"bad {secret} at postgres://u:dbpass@host/db\"}}"
        );
        let mapped = backend
            .inner
            .map_http_error(StatusCode::BAD_REQUEST, echoed.as_bytes());
        let mapped_str = mapped.to_string();
        assert!(!mapped_str.contains(secret));
        assert!(!mapped_str.contains("dbpass"));
    }

    #[test]
    fn base_url_validation_rejects_unsafe_forms_and_normalizes_valid() {
        assert_eq!(
            validate_http_base_url("HTTP://Example.COM:80/sub/"),
            Ok("http://example.com/sub".into())
        );
        assert_eq!(
            validate_http_base_url("https://[::1]:443/"),
            Ok("https://[::1]".into())
        );
        assert_eq!(
            validate_http_base_url("http://127.0.0.1:7710"),
            Ok("http://127.0.0.1:7710".into())
        );
        for bad in [
            "",
            "ftp://127.0.0.1:7710",
            "capacitor://localhost",
            "http://user:pass@127.0.0.1:7710",
            "http://127.0.0.1:7710?token=abc",
            "http://127.0.0.1:7710#frag",
            "http://127.0.0.1:7710/a/../b",
            "http://127.0.0.1:7710//double",
            "http://127.0.0.1:7710\\evil",
            "http://127.0.0.1:0",
            "http://",
        ] {
            assert!(
                validate_http_base_url(bad).is_err(),
                "expected rejection for {bad}"
            );
        }
    }

    #[test]
    fn error_mapping_covers_status_codes_and_retryability() {
        let Ok(token) = BearerToken::new("tok_test_abc") else {
            panic!("token");
        };
        let Ok(backend) =
            HttpStoreBackend::new(HttpStoreClientConfig::new("http://127.0.0.1:7710", token))
        else {
            panic!("backend");
        };
        let e401 = backend.inner.map_http_error(StatusCode::UNAUTHORIZED, b"");
        assert!(!e401.is_retryable());
        assert!(matches!(
            e401.into_commit_error(),
            CommitError::PermissionDenied(_)
        ));

        let e403 = backend.inner.map_http_error(StatusCode::FORBIDDEN, b"");
        assert!(!e403.is_retryable());
        assert!(matches!(
            e403.into_commit_error(),
            CommitError::PermissionDenied(_)
        ));

        let e_veto = backend.inner.map_http_error(
            StatusCode::FORBIDDEN,
            br#"{"ok":false,"code":"E_VETOED","func":"guard","error":"commit vetoed by 'guard': nope"}"#,
        );
        assert_eq!(
            e_veto.into_commit_error(),
            CommitError::Vetoed {
                func: "guard".into(),
                reason: "nope".into(),
            }
        );

        let e409 = backend.inner.map_http_error(
            StatusCode::CONFLICT,
            br#"{"ok":false,"code":"E_PRECONDITION_FAILED","error":"stale"}"#,
        );
        assert!(!e409.is_retryable());
        assert_eq!(
            e409.into_commit_error(),
            CommitError::PreconditionFailed("stale".into())
        );

        let e_idem = backend.inner.map_http_error(
            StatusCode::CONFLICT,
            br#"{"ok":false,"code":"E_IDEMPOTENCY_MISMATCH","error":"diff"}"#,
        );
        assert!(!e_idem.is_retryable());
        assert_eq!(
            e_idem.into_commit_error(),
            CommitError::IdempotencyConflict("diff".into())
        );

        let e426 = backend
            .inner
            .map_http_error(StatusCode::UPGRADE_REQUIRED, b"old");
        assert!(!e426.is_retryable());
        assert_eq!(e426.code(), Some(ErrorCode::UpgradeRequired));
        assert!(matches!(
            e426.clone().into_commit_error(),
            CommitError::Backend(ref m) if m.contains("E_UPGRADE_REQUIRED")
        ));
        assert!(matches!(
            e426.into_store_error(),
            StoreError::BadRequest(ref m) if m.contains("E_UPGRADE_REQUIRED")
        ));

        let e508 = backend.inner.map_http_error(
            StatusCode::LOOP_DETECTED,
            br#"{"ok":false,"code":"E_DEPTH_EXCEEDED","error":"commit hook depth 9 exceeded maximum 8"}"#,
        );
        assert_eq!(
            e508.into_commit_error(),
            CommitError::DepthExceeded { depth: 9, max: 8 }
        );

        let e302 = backend.inner.map_http_error(StatusCode::FOUND, b"");
        assert!(matches!(e302, HttpStoreError::Protocol(_)));
        assert!(!e302.is_retryable());

        let e503 = backend
            .inner
            .map_http_error(StatusCode::SERVICE_UNAVAILABLE, b"");
        assert!(e503.is_retryable());
    }
}
