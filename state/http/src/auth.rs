//! Pluggable [`AuthBackend`], typed [`Principal`] (`human:*` vs `agent:*`),
//! fail-closed authentication middleware, cookie CSRF guard, and strict
//! Bearer-only CORS middleware.

use crate::config::{
    authority_host, normalize_base_path, parse_strict_host_port, split_host_port,
    validate_cors_origin, ApiError, ErrorCode, IpCidr, ProxyAuthConfig,
    BUILTIN_MOBILE_CORS_ORIGINS, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER,
};
use crate::device_auth::{DeviceAuthStore, DeviceScope};
pub use crate::invites::{ensure_auth_dir_and_instance_id, validate_auth_dir_outside_stores};
use crate::scoped_tokens::{
    check_store_uid_header, node_has_revocation_tag, read_live_node, TokenAccessMode,
};
use crate::scopes::{
    extract_scope_token_header, is_scope_bound_route_allowed, scope_token_auth_ceiling,
    scope_token_viewer_tag,
};
use crate::server::{run_blocking, AppState};
use crate::tailscale::TailscaleUnixPeerCred;
use async_trait::async_trait;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, uri::Authority, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use impromptu_core::pkg::runtime::{is_loopback_host, strip_brackets};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    canonical_caller_principal, epoch_now_ms, inspect_sovereign_roster, is_agent_principal,
    is_human_principal, is_store_principal, validate_caller_principal, ColSpec, ColType,
    SqlVal, StoreBackend, StoreRead, StoreReadResult, TableSpec, DEFAULT_HUMAN_PRINCIPAL,
    OMITTED_ACTOR, STORE_PRINCIPAL,
};
use impromptu_store::backend::store_members_is_populated;
pub(crate) use impromptu_store::pipeline::compose_read_authorizers;
use impromptu_store::policy::{
    owned_agent_namespace_owner,
};
use impromptu_store::{
    generate_store_secret, verify_store_auth_token, ClockFn, ReadAuthorizer, Store,
    StoreSessionAuth, SCOPE_TOKEN_PREFIX,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Session cookie name accepted by the same-origin cookie bridge.
pub const SESSION_COOKIE_NAME: &str = "imp_ui_session";
/// RFC 6265bis `__Host-` session cookie name issued at `Path=/` over HTTPS
/// (cloud bootstrap & Tailscale first-owner claim; `HttpOnly; Secure; SameSite=Strict`).
pub const HOST_SESSION_COOKIE_NAME: &str = "__Host-imp_ui_session";
/// Persistent paired browser device cookie name set by `POST /api/auth/pair/web`.
pub const DEVICE_COOKIE_NAME: &str = "imp_ui_device";
/// RFC 6265bis `__Host-` paired browser device cookie name issued at `Path=/` over
/// HTTPS (`HttpOnly; Secure; SameSite=Strict`).
pub const HOST_DEVICE_COOKIE_NAME: &str = "__Host-imp_ui_device";
/// Optional caller-supplied principal header; must match the authenticated
/// principal when present (otherwise `403 Forbidden`).
pub const PRINCIPAL_HEADER: &str = "x-impromptu-principal";

const BEARER_DIGEST_DOMAIN: &[u8] = b"imp-store-http-bearer-v1\0";
const SESSION_DIGEST_DOMAIN: &[u8] = b"imp-store-http-session-v1\0";
const CORS_ALLOW_METHODS: &str = "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS";
const CORS_ALLOW_HEADERS: &str = "authorization, content-type, accept, cache-control, last-event-id, idempotency-key, if-none-match, x-impromptu-principal, x-impromptu-scope-token, x-imp-protocol-version, x-imp-turn-token, x-imp-store-uid, x-imp-directive-token";
const CORS_EXPOSE_HEADERS: &str = "etag, x-imp-protocol-version, x-imp-rev-epoch, x-imp-store-uid, x-imp-store-schema-version, x-imp-store-floor-seq, x-imp-store-seq, retry-after";
const CORS_MAX_AGE: &str = "600";

/// Request extension recording whether the immediate TCP peer matched `store.http.trusted_proxies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrustedProxy(pub(crate) bool);

/// Request extension recording that `Tailscale-Funnel-Request` was present on ingress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FunnelRequest(pub(crate) bool);

/// Request extension recording whether any forwarding/proxy header or Unix
/// proxy hop was present on ingress (captured before `sanitize_forwarded_headers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ForwardedRequest(pub(crate) bool);

/// Response extension marking responses produced after entering an ambient SSO
/// authentication branch (Tailscale Unix-socket identity or trusted proxy header)
/// so [`cors_middleware`] withholds Bearer-only CORS headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AmbientAuthResponse;

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

pub(crate) fn is_hex128(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn hdr<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut vals = headers.get_all(name).iter();
    let first = vals.next()?;
    if vals.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

/// Generates a random `inst_<24-hex>` instance identifier.
pub fn generate_instance_id() -> Result<String, String> {
    let bytes = generate_store_secret()?;
    Ok(format!("inst_{}", hex::encode(&bytes[..12])))
}

/// Discriminator distinguishing human and agent principals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    Human,
    Agent,
}

/// Canonical authenticated peer principal (`human:<id>` or `agent:<id>`).
///
/// Human and agent identities are strictly distinct variants and can never be
/// conflated. Bare identifiers, `role:*`, `node:*`, and the reserved internal
/// `"store"` principal are always rejected.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Principal {
    Human(String),
    Agent(String),
}

impl Principal {
    /// Parses a canonical `human:<id>` or `agent:<id>` principal string.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == OMITTED_ACTOR || trimmed.chars().any(char::is_control) {
            return Err("principal must be non-empty without control characters".into());
        }
        if trimmed == STORE_PRINCIPAL || is_store_principal(trimmed) {
            return Err("reserved internal principal 'store' is not allowed".into());
        }
        if !trimmed.starts_with("human:") && !trimmed.starts_with("agent:") {
            return Err("principal must carry an explicit 'human:' or 'agent:' prefix".into());
        }
        let canon = canonical_caller_principal(trimmed)?;
        if is_store_principal(&canon) {
            return Err("reserved internal principal 'store' is not allowed".into());
        }
        if is_human_principal(&canon) {
            Ok(Self::Human(canon))
        } else if is_agent_principal(&canon) {
            Ok(Self::Agent(canon))
        } else {
            Err("principal must resolve to 'human:<id>' or 'agent:<id>'".into())
        }
    }

    /// Returns the canonical `human:<id>` or `agent:<id>` string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Human(s) | Self::Agent(s) => s.as_str(),
        }
    }

    /// Returns whether this principal is human or agent.
    pub const fn kind(&self) -> PrincipalKind {
        match self {
            Self::Human(_) => PrincipalKind::Human,
            Self::Agent(_) => PrincipalKind::Agent,
        }
    }

    /// Returns `true` strictly for `Principal::Human`.
    pub const fn is_human(&self) -> bool {
        matches!(self, Self::Human(_))
    }

    /// Returns `true` strictly for `Principal::Agent`.
    pub const fn is_agent(&self) -> bool {
        matches!(self, Self::Agent(_))
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<String> for Principal {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Principal> for String {
    fn from(p: Principal) -> Self {
        match p {
            Principal::Human(s) | Principal::Agent(s) => s,
        }
    }
}

/// Token authority scope enforced before Store-level RBAC and `ReadAuthorizer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthScope {
    /// Reads, queries, projections, `table_revs`, `scratch`, `op_status`, blobs
    /// `GET`/`HEAD`, and SSE only.
    ReadOnly,
    /// Read/write peer clamped by the principal's Store policy and RBAC,
    /// without operator `/api/v1/admin/*` authority.
    Peer,
    /// Full owner/operator scope (including `/api/v1/admin/*` when paired with
    /// a [`Principal::Human`] identity).
    Owner,
}

impl AuthScope {
    pub const fn can_write(self) -> bool {
        matches!(self, Self::Peer | Self::Owner)
    }

    pub const fn is_owner(self) -> bool {
        matches!(self, Self::Owner)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Peer => "peer",
            Self::Owner => "owner",
        }
    }
}

/// HTTP transport carrying an authenticated credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthTransport {
    Bearer,
    Cookie,
}

/// Extracted raw credential presented to [`AuthBackend::authenticate`].
///
/// Secrets are zeroized on drop and redacted in `Debug` output.
#[derive(Clone)]
pub enum AuthCredential {
    Bearer(Zeroizing<String>),
    SessionCookie(Zeroizing<String>),
    DeviceCookie(Zeroizing<String>),
}

impl AuthCredential {
    pub const fn transport(&self) -> AuthTransport {
        match self {
            Self::Bearer(_) => AuthTransport::Bearer,
            Self::SessionCookie(_) | Self::DeviceCookie(_) => AuthTransport::Cookie,
        }
    }

    pub fn secret(&self) -> &str {
        match self {
            Self::Bearer(s) | Self::SessionCookie(s) | Self::DeviceCookie(s) => s.as_str(),
        }
    }
}

impl fmt::Debug for AuthCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bearer(_) => f.write_str("AuthCredential::Bearer([REDACTED])"),
            Self::SessionCookie(_) => f.write_str("AuthCredential::SessionCookie([REDACTED])"),
            Self::DeviceCookie(_) => f.write_str("AuthCredential::DeviceCookie([REDACTED])"),
        }
    }
}

/// Verified caller identity returned by [`AuthBackend::authenticate`].
#[derive(Clone)]
pub struct AuthenticatedIdentity {
    pub principal: Principal,
    pub scope: AuthScope,
    pub transport: AuthTransport,
    pub device_id: Option<String>,
    pub session_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    /// Optional non-secret ACL revision/fingerprint folded into weak ETags.
    pub viewer_acl_tag: Option<String>,
    /// Optional per-identity [`ReadAuthorizer`] composed monotonically (AND)
    /// with any server-wide `ReadAuthorizer`.
    pub read_authorizer: Option<Arc<dyn ReadAuthorizer>>,
    /// Original device scope (for live role clamping in MultiUser mode).
    pub(crate) device_scope: Option<DeviceScope>,
    /// True when identity was minted by an external SSO transport (OIDC, trusted proxy, Tailscale).
    pub(crate) is_external_sso: bool,
    /// True for ephemeral colocated `allow_unauthenticated` grants that must
    /// fail closed live (`401`) whenever the Store is no longer solo (`S = 1`)
    /// owned by this exact principal.
    pub(crate) solo_only: bool,
    /// Provenance tag set exclusively by [`crate::device_auth::DeviceAuthStore`]
    /// so primary `AuthBackend` grants carrying `device_id` cannot collide.
    pub(crate) from_device_auth: bool,
    /// Provenance tag stamped by single-layer [`ChainAuthBackend`] so secondary
    /// (OIDC) sessions never collide with or fall back to the primary backend.
    pub(crate) from_chain_secondary: bool,
    /// Exact `store_uid` pinned to a scoped token (`imps1.` / `impc1.`).
    pub(crate) pinned_store_uid: Option<String>,
    /// True when identity was minted by [`crate::scoped_tokens::ScopedTokenStore`].
    pub(crate) is_scoped_token: bool,
    /// Optional explicit access mode (`ro` / `rw`) from a scoped token.
    pub(crate) token_mode: Option<TokenAccessMode>,
    /// True when authenticated solely by a signed `st1.*` `ScopeToken` (no
    /// underlying `AuthBackend` session to poll on SSE).
    pub(crate) from_scope_token_only: bool,
    /// True when authenticated by a sessionless ambient SSO transport (trusted
    /// reverse-proxy header or Tailscale Serve Unix socket), with no underlying
    /// `AuthBackend` session to poll.
    pub(crate) from_ambient_auth: bool,
}

impl AuthenticatedIdentity {
    pub fn new(principal: Principal, scope: AuthScope, transport: AuthTransport) -> Self {
        Self {
            principal,
            scope,
            transport,
            device_id: None,
            session_id: None,
            expires_at_ms: None,
            viewer_acl_tag: None,
            read_authorizer: None,
            device_scope: None,
            is_external_sso: false,
            solo_only: false,
            from_device_auth: false,
            from_chain_secondary: false,
            pinned_store_uid: None,
            is_scoped_token: false,
            token_mode: None,
            from_scope_token_only: false,
            from_ambient_auth: false,
        }
    }

    pub fn is_expired_at(&self, now_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
    }

    /// Returns `true` when this identity is backed by an [`AuthBackend`]
    /// session whose `is_active` and `revocation_token` must be consulted.
    pub(crate) fn has_auth_backend_session(&self) -> bool {
        !self.from_scope_token_only && !self.from_ambient_auth
    }

    /// Returns `true` when this identity carries a read-only token mode or a
    /// `ReadOnly` / `Peer` device-scope ceiling that bars admin authority.
    pub(crate) fn has_peer_or_ro_ceiling(&self) -> bool {
        self.token_mode == Some(TokenAccessMode::Ro)
            || matches!(
                self.device_scope,
                Some(DeviceScope::ReadOnly | DeviceScope::Peer)
            )
    }
}

impl fmt::Debug for AuthenticatedIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatedIdentity")
            .field("principal", &self.principal)
            .field("scope", &self.scope)
            .field("transport", &self.transport)
            .field("device_id", &self.device_id)
            .field("session_id", &self.session_id)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("viewer_acl_tag", &self.viewer_acl_tag)
            .field(
                "read_authorizer",
                &self.read_authorizer.as_ref().map(|a| a.name()),
            )
            .finish()
    }
}

/// Authentication failure returned by [`AuthBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    InvalidCredential,
    Expired,
    Revoked,
    Forbidden,
    Internal(String),
}

impl AuthError {
    fn into_api_error(self) -> ApiError {
        match self {
            Self::InvalidCredential => ApiError::unauthorized("invalid credential"),
            Self::Expired => ApiError::unauthorized("credential expired"),
            Self::Revoked => ApiError::unauthorized("credential revoked"),
            Self::Forbidden => ApiError::forbidden(),
            Self::Internal(_) => ApiError::internal(),
        }
    }
}

/// Pluggable, domain-free authentication backend kept strictly outside Store
/// tables and `store/export`.
#[async_trait]
pub trait AuthBackend: Send + Sync + 'static {
    /// Stable `inst_*` instance identifier advertised in `HelloResponse`.
    fn instance_id(&self) -> &str;

    /// Static auth mode names advertised in `HelloResponse::auth_modes`.
    fn auth_modes(&self) -> Vec<&'static str> {
        vec!["bearer_token"]
    }

    /// Optional static auth capabilities advertised in `HelloResponse`.
    fn capabilities(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Resolves a single Bearer or session-cookie credential into a verified
    /// [`AuthenticatedIdentity`].
    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError>;

    /// Checks whether an already-authenticated identity remains active (polled
    /// on open SSE streams). Errors fail closed and terminate the stream.
    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        Ok(!identity.is_expired_at(epoch_now_ms()))
    }

    /// Optional cancellation token fired immediately on credential revocation
    /// to close open SSE streams without waiting for the next poll tick.
    fn revocation_token(&self, _identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        None
    }
}

/// Checks live credential validity, skipping `auth_backend` (and checking only
/// `is_expired_at`) for sessionless ambient or `ScopeToken`-only identities,
/// while forwarding backend-backed identities directly without short-circuiting.
pub(crate) async fn check_auth_backend_active(
    auth_backend: &dyn AuthBackend,
    identity: &AuthenticatedIdentity,
    now_ms: i64,
) -> Result<bool, AuthError> {
    if !identity.has_auth_backend_session() {
        return Ok(!identity.is_expired_at(now_ms));
    }
    auth_backend.is_active(identity).await
}

/// Returns `auth_backend`'s live revocation token only for identities backed by
/// an [`AuthBackend`] session.
pub(crate) fn identity_revocation_token(
    auth_backend: &dyn AuthBackend,
    identity: &AuthenticatedIdentity,
) -> Option<CancellationToken> {
    if !identity.has_auth_backend_session() {
        return None;
    }
    auth_backend.revocation_token(identity)
}

/// Default fail-closed [`AuthBackend`] that rejects every credential with `401`.
#[derive(Debug, Clone)]
pub struct DenyAllAuthBackend {
    instance_id: String,
}

impl DenyAllAuthBackend {
    pub fn new(instance_id: impl Into<String>) -> Self {
        Self {
            instance_id: instance_id.into(),
        }
    }

    pub fn new_random() -> Result<Self, String> {
        Ok(Self::new(generate_instance_id()?))
    }
}

#[async_trait]
impl AuthBackend for DenyAllAuthBackend {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        Vec::new()
    }

    async fn authenticate(
        &self,
        _credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        Err(AuthError::InvalidCredential)
    }

    async fn is_active(&self, _identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        Ok(false)
    }
}

/// [`AuthBackend`] verifying scoped HMAC-SHA256 Bearer tokens minted by
/// [`impromptu_store::mint_store_auth_token`].
///
/// Tokens are bound to a single canonical `human:*` or `agent:*` principal and
/// optional `auth_scope` (so a token for Store A fails closed on Store B).
pub struct HmacTokenAuthBackend {
    instance_id: String,
    secret: Zeroizing<[u8; 32]>,
    auth_scope: Option<String>,
    default_scope: AuthScope,
}

impl HmacTokenAuthBackend {
    pub fn new(
        instance_id: impl Into<String>,
        secret: [u8; 32],
        auth_scope: Option<String>,
    ) -> Self {
        Self {
            instance_id: instance_id.into(),
            secret: Zeroizing::new(secret),
            auth_scope,
            default_scope: AuthScope::Peer,
        }
    }

    /// Sets the [`AuthScope`] granted to verified HMAC tokens (defaults to
    /// [`AuthScope::Peer`]).
    pub fn with_default_scope(mut self, scope: AuthScope) -> Self {
        self.default_scope = scope;
        self
    }
}

impl fmt::Debug for HmacTokenAuthBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HmacTokenAuthBackend")
            .field("instance_id", &self.instance_id)
            .field("auth_scope", &self.auth_scope)
            .field("default_scope", &self.default_scope)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl AuthBackend for HmacTokenAuthBackend {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let AuthCredential::Bearer(token) = credential else {
            return Err(AuthError::InvalidCredential);
        };
        let raw_principal =
            verify_store_auth_token(&self.secret, self.auth_scope.as_deref(), token.as_str())
                .map_err(|_| AuthError::InvalidCredential)?;
        let principal = Principal::parse(&raw_principal).map_err(|_| AuthError::Forbidden)?;
        let scope = if self.default_scope == AuthScope::Owner && !principal.is_human() {
            AuthScope::Peer
        } else {
            self.default_scope
        };
        Ok(AuthenticatedIdentity::new(
            principal,
            scope,
            AuthTransport::Bearer,
        ))
    }
}

/// Parameters for registering a token in [`DigestTokenAuthBackend`].
#[derive(Clone)]
pub struct TokenGrant {
    pub principal: Principal,
    pub scope: AuthScope,
    pub transport: AuthTransport,
    pub device_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub viewer_acl_tag: Option<String>,
    pub read_authorizer: Option<Arc<dyn ReadAuthorizer>>,
    pub(crate) device_scope: Option<DeviceScope>,
    pub(crate) is_external_sso: bool,
    pub(crate) solo_only: bool,
}

impl TokenGrant {
    pub fn bearer(principal: Principal, scope: AuthScope) -> Self {
        Self {
            principal,
            scope,
            transport: AuthTransport::Bearer,
            device_id: None,
            expires_at_ms: None,
            viewer_acl_tag: None,
            read_authorizer: None,
            device_scope: None,
            is_external_sso: false,
            solo_only: false,
        }
    }

    /// Restricts this grant to remain valid only while the Store has a single
    /// active non-revoked owner matching `self.principal` (live `S: 1 -> 2` shutoff).
    pub fn solo_only(mut self) -> Self {
        self.solo_only = true;
        self
    }

    pub fn session_cookie(principal: Principal, scope: AuthScope) -> Self {
        Self {
            transport: AuthTransport::Cookie,
            ..Self::bearer(principal, scope)
        }
    }
}

struct TokenEntry {
    session_id: String,
    digest: [u8; 32],
    grant: TokenGrant,
    revoked: bool,
    cancel: CancellationToken,
}

impl TokenEntry {
    fn matches_identity(&self, sid: &str, identity: &AuthenticatedIdentity) -> bool {
        bool::from(self.session_id.as_bytes().ct_eq(sid.as_bytes()))
            && self.grant.principal == identity.principal
            && self.grant.transport == identity.transport
    }
}

/// Returns `true` when `candidate` equals the trimmed non-empty `target`
/// principal or is an `agent:<owner>--*` handle owned by `target`.
pub(crate) fn principal_matches_revocation_target(candidate: &Principal, target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let raw = candidate.as_str();
    raw == target || owned_agent_namespace_owner(raw).as_deref() == Some(target)
}

fn digest_credential(transport: AuthTransport, raw: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    match transport {
        AuthTransport::Bearer => h.update(BEARER_DIGEST_DOMAIN),
        AuthTransport::Cookie => h.update(SESSION_DIGEST_DOMAIN),
    }
    h.update(raw.as_bytes());
    h.finalize().into()
}

/// Computes the domain-separated SHA-256 digest of a raw Bearer token for
/// [`DigestTokenAuthBackend::insert_digest`] so operators can store digests
/// rather than plaintext tokens in auth configuration files.
pub fn digest_bearer_token(raw_token: &str) -> Result<[u8; 32], String> {
    if raw_token.trim().is_empty() || raw_token.chars().any(char::is_control) {
        return Err("token must be non-empty without control characters".into());
    }
    Ok(digest_credential(AuthTransport::Bearer, raw_token))
}

/// In-memory, digest-only [`AuthBackend`] storing domain-separated SHA-256
/// hashes verified in constant time with [`ConstantTimeEq`], supporting token
/// expiry and instant revocation via [`CancellationToken`].
pub struct DigestTokenAuthBackend {
    instance_id: String,
    clock: ClockFn,
    entries: Mutex<Vec<TokenEntry>>,
    next_id: Mutex<u64>,
}

impl DigestTokenAuthBackend {
    pub fn new(instance_id: impl Into<String>) -> Self {
        Self {
            instance_id: instance_id.into(),
            clock: Arc::new(epoch_now_ms),
            entries: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
        }
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    /// Registers a raw token (storing only its domain-separated SHA-256 digest)
    /// and returns its opaque `session_id`.
    pub fn insert(&self, raw_token: &str, grant: TokenGrant) -> Result<String, String> {
        if raw_token.trim().is_empty() || raw_token.chars().any(char::is_control) {
            return Err("token must be non-empty without control characters".into());
        }
        let digest = digest_credential(grant.transport, raw_token);
        Ok(self.insert_digest(digest, grant))
    }

    /// Registers a precomputed domain-separated SHA-256 token digest (see
    /// [`digest_bearer_token`]) and returns its opaque `session_id`.
    pub fn insert_digest(&self, digest: [u8; 32], grant: TokenGrant) -> String {
        let session_id = {
            let mut id = lock_or_recover(&self.next_id);
            let cur = *id;
            *id = cur.saturating_add(1);
            format!("sess_{cur}")
        };
        let mut entries = lock_or_recover(&self.entries);
        entries.retain(|e| {
            let same = e.grant.transport == grant.transport && bool::from(e.digest.ct_eq(&digest));
            if same {
                e.cancel.cancel();
            }
            !same
        });
        entries.push(TokenEntry {
            session_id: session_id.clone(),
            digest,
            grant,
            revoked: false,
            cancel: CancellationToken::new(),
        });
        session_id
    }

    /// Revokes a token by opaque `session_id`, cancelling any open SSE streams.
    pub fn revoke_session(&self, session_id: &str) -> bool {
        let mut entries = lock_or_recover(&self.entries);
        let mut hit = false;
        for entry in entries.iter_mut() {
            if bool::from(entry.session_id.as_bytes().ct_eq(session_id.as_bytes())) {
                entry.revoked = true;
                entry.cancel.cancel();
                hit = true;
            }
        }
        hit
    }

    /// Revokes all tokens belonging to `device_id`.
    pub fn revoke_device(&self, device_id: &str) -> usize {
        let mut entries = lock_or_recover(&self.entries);
        let mut count = 0usize;
        for entry in entries.iter_mut() {
            if entry.grant.device_id.as_deref() == Some(device_id) {
                entry.revoked = true;
                entry.cancel.cancel();
                count += 1;
            }
        }
        count
    }

    /// Revokes a raw token matching both `transport` and its domain-separated
    /// SHA-256 digest via a constant-time full scan, cancelling open streams.
    pub(crate) fn revoke_token(&self, transport: AuthTransport, raw_token: &str) -> bool {
        if raw_token.trim().is_empty() || raw_token.chars().any(char::is_control) {
            return false;
        }
        let candidate = digest_credential(transport, raw_token);
        let mut entries = lock_or_recover(&self.entries);
        let mut hit = false;
        for entry in entries.iter_mut() {
            let eq = entry.digest.ct_eq(&candidate);
            if bool::from(eq) && entry.grant.transport == transport {
                entry.revoked = true;
                entry.cancel.cancel();
                hit = true;
            }
        }
        hit
    }

    /// Revokes all tokens belonging to `principal` (trimmed) or any
    /// `agent:<owner>--*` handle owned by it, returning the count of newly
    /// revoked entries.
    pub(crate) fn revoke_for_principal(&self, principal: &str) -> usize {
        let target = principal.trim();
        if target.is_empty() {
            return 0;
        }
        let mut entries = lock_or_recover(&self.entries);
        let mut count = 0usize;
        for entry in entries.iter_mut() {
            if principal_matches_revocation_target(&entry.grant.principal, target) {
                if !entry.revoked {
                    entry.revoked = true;
                    count += 1;
                }
                entry.cancel.cancel();
            }
        }
        count
    }

    /// Returns the distinct principals holding at least one unrevoked,
    /// unexpired token according to this backend's clock.
    pub(crate) fn active_principals(&self) -> HashSet<String> {
        let now_ms = (self.clock)();
        let entries = lock_or_recover(&self.entries);
        entries
            .iter()
            .filter(|e| !e.revoked && e.grant.expires_at_ms.is_none_or(|exp| now_ms < exp))
            .map(|e| e.grant.principal.as_str().to_string())
            .collect()
    }
}

impl fmt::Debug for DigestTokenAuthBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigestTokenAuthBackend")
            .field("instance_id", &self.instance_id)
            .field("entries", &lock_or_recover(&self.entries).len())
            .finish()
    }
}

#[async_trait]
impl AuthBackend for DigestTokenAuthBackend {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        vec!["bearer_token", "cookie"]
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let transport = match credential {
            AuthCredential::Bearer(_) => AuthTransport::Bearer,
            AuthCredential::SessionCookie(_) => AuthTransport::Cookie,
            AuthCredential::DeviceCookie(_) => return Err(AuthError::InvalidCredential),
        };
        let candidate = digest_credential(transport, credential.secret());
        let now_ms = (self.clock)();
        let entries = lock_or_recover(&self.entries);
        let mut matched: Option<&TokenEntry> = None;
        for entry in entries.iter() {
            let eq = entry.digest.ct_eq(&candidate);
            if bool::from(eq) && entry.grant.transport == transport {
                matched = Some(entry);
            }
        }
        let Some(entry) = matched else {
            return Err(AuthError::InvalidCredential);
        };
        if entry.revoked {
            return Err(AuthError::Revoked);
        }
        if entry.grant.expires_at_ms.is_some_and(|exp| now_ms >= exp) {
            return Err(AuthError::Expired);
        }
        Ok(AuthenticatedIdentity {
            principal: entry.grant.principal.clone(),
            scope: entry.grant.scope,
            transport,
            device_id: entry.grant.device_id.clone(),
            session_id: Some(entry.session_id.clone()),
            expires_at_ms: entry.grant.expires_at_ms,
            viewer_acl_tag: entry.grant.viewer_acl_tag.clone(),
            read_authorizer: entry.grant.read_authorizer.clone(),
            device_scope: entry.grant.device_scope,
            is_external_sso: entry.grant.is_external_sso,
            solo_only: entry.grant.solo_only,
            from_device_auth: false,
            from_chain_secondary: false,
            pinned_store_uid: None,
            is_scoped_token: false,
            token_mode: None,
            from_scope_token_only: false,
            from_ambient_auth: false,
        })
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        let now_ms = (self.clock)();
        if identity.is_expired_at(now_ms) {
            return Ok(false);
        }
        let Some(sid) = identity.session_id.as_deref() else {
            return Ok(false);
        };
        let entries = lock_or_recover(&self.entries);
        Ok(entries.iter().any(|e| {
            e.matches_identity(sid, identity)
                && !e.revoked
                && e.grant.expires_at_ms.is_none_or(|exp| now_ms < exp)
        }))
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        let sid = identity.session_id.as_deref()?;
        let entries = lock_or_recover(&self.entries);
        entries
            .iter()
            .find(|e| e.matches_identity(sid, identity))
            .map(|e| e.cancel.clone())
    }
}

/// Verified per-request authentication context injected by [`auth_middleware`].
#[derive(Clone)]
pub(crate) struct AuthContext {
    pub(crate) identity: AuthenticatedIdentity,
    pub(crate) session: StoreSessionAuth,
    /// Scope-bound [`Store`] handle produced by
    /// [`Store::with_signed_scope_token`] when the request presented a signed
    /// `st1.*` `ScopeToken`. `None` for unscoped requests.
    pub(crate) scoped_store: Option<Store>,
}

impl AuthContext {
    pub(crate) fn require_write(&self, read_only: bool) -> Result<(), ApiError> {
        if read_only {
            return Err(ApiError::forbidden_reason("store is read-only"));
        }
        if !self.identity.scope.can_write() {
            return Err(ApiError::forbidden());
        }
        Ok(())
    }

    pub(crate) fn require_owner(&self) -> Result<(), ApiError> {
        if self.scoped_store.is_some()
            || !self.identity.scope.is_owner()
            || !self.identity.principal.is_human()
        {
            return Err(ApiError::forbidden());
        }
        Ok(())
    }

    pub(crate) fn require_unscoped(&self) -> Result<(), ApiError> {
        if self.scoped_store.is_some() {
            return Err(ApiError::forbidden_reason(
                "route is unavailable with a scope token",
            ));
        }
        Ok(())
    }

    pub(crate) fn store<'a>(&'a self, state: &'a AppState) -> &'a Store {
        self.scoped_store.as_ref().unwrap_or(&state.store)
    }
}

/// Composes a primary [`AuthBackend`] with a persistent [`DeviceAuthStore`],
/// checking `DeviceCookie` strictly against `DeviceAuthStore` and falling back
/// from `primary` to `DeviceAuthStore` on `Bearer`/`SessionCookie` ONLY when
/// `primary` returns [`AuthError::InvalidCredential`].
pub(crate) struct CompositeAuthBackend {
    primary: Arc<dyn AuthBackend>,
    device_auth: Arc<DeviceAuthStore>,
}

impl CompositeAuthBackend {
    pub(crate) fn new(primary: Arc<dyn AuthBackend>, device_auth: Arc<DeviceAuthStore>) -> Self {
        Self {
            primary,
            device_auth,
        }
    }
}

#[async_trait]
impl AuthBackend for CompositeAuthBackend {
    fn instance_id(&self) -> &str {
        self.primary.instance_id()
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        let mut modes = self.primary.auth_modes();
        for m in self.device_auth.auth_modes() {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
        modes
    }

    fn capabilities(&self) -> Vec<&'static str> {
        let mut caps = self.primary.capabilities();
        for c in self.device_auth.capabilities() {
            if !caps.contains(&c) {
                caps.push(c);
            }
        }
        caps
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        if matches!(credential, AuthCredential::DeviceCookie(_)) {
            return self.device_auth.authenticate(credential).await;
        }
        match self.primary.authenticate(credential).await {
            Err(AuthError::InvalidCredential) => self.device_auth.authenticate(credential).await,
            other => other,
        }
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        if identity.from_device_auth {
            self.device_auth.is_active(identity).await
        } else {
            self.primary.is_active(identity).await
        }
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        if identity.from_device_auth {
            self.device_auth.revocation_token(identity)
        } else {
            self.primary.revocation_token(identity)
        }
    }
}

/// Chains a primary [`AuthBackend`] with a secondary [`AuthBackend`] (used when
/// OIDC mints session cookies/bearer tokens alongside a primary static or
/// delegate backend), routing `is_active` and `revocation_token` strictly by
/// `identity.from_chain_secondary`.
///
/// Single-layer only: do not nest `ChainAuthBackend` inside another
/// `ChainAuthBackend`, because `authenticate` overwrites the single
/// `from_chain_secondary` provenance bit.
pub(crate) struct ChainAuthBackend {
    primary: Arc<dyn AuthBackend>,
    secondary: Arc<dyn AuthBackend>,
}

impl ChainAuthBackend {
    pub(crate) fn new(primary: Arc<dyn AuthBackend>, secondary: Arc<dyn AuthBackend>) -> Self {
        Self { primary, secondary }
    }
}

#[async_trait]
impl AuthBackend for ChainAuthBackend {
    fn instance_id(&self) -> &str {
        self.primary.instance_id()
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        let mut modes = self.primary.auth_modes();
        for m in self.secondary.auth_modes() {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
        modes
    }

    fn capabilities(&self) -> Vec<&'static str> {
        let mut caps = self.primary.capabilities();
        for c in self.secondary.capabilities() {
            if !caps.contains(&c) {
                caps.push(c);
            }
        }
        caps
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        match self.primary.authenticate(credential).await {
            Ok(mut id) => {
                id.from_chain_secondary = false;
                Ok(id)
            }
            Err(AuthError::InvalidCredential) => {
                let mut id = self.secondary.authenticate(credential).await?;
                id.from_chain_secondary = true;
                Ok(id)
            }
            Err(err) => Err(err),
        }
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        if identity.from_chain_secondary {
            self.secondary.is_active(identity).await
        } else {
            self.primary.is_active(identity).await
        }
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        if identity.from_chain_secondary {
            self.secondary.revocation_token(identity)
        } else {
            self.primary.revocation_token(identity)
        }
    }
}

/// Composes [`crate::scoped_tokens::ScopedTokenStore`] ahead of an inner
/// [`AuthBackend`], routing `is_active` and `revocation_token` strictly by
/// `identity.is_scoped_token` so non-scoped backends keep their exact
/// live-revocation semantics.
pub(crate) struct ScopedChainAuthBackend {
    scoped: Arc<crate::scoped_tokens::ScopedTokenStore>,
    inner: Arc<dyn AuthBackend>,
}

impl ScopedChainAuthBackend {
    pub(crate) fn new(
        scoped: Arc<crate::scoped_tokens::ScopedTokenStore>,
        inner: Arc<dyn AuthBackend>,
    ) -> Self {
        Self { scoped, inner }
    }
}

#[async_trait]
impl AuthBackend for ScopedChainAuthBackend {
    fn instance_id(&self) -> &str {
        self.inner.instance_id()
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        let mut modes = self.inner.auth_modes();
        if !modes.is_empty() {
            for m in self.scoped.auth_modes() {
                if !modes.contains(&m) {
                    modes.push(m);
                }
            }
        }
        modes
    }

    fn capabilities(&self) -> Vec<&'static str> {
        let mut caps = self.inner.capabilities();
        for c in self.scoped.capabilities() {
            if !caps.contains(&c) {
                caps.push(c);
            }
        }
        caps
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        match self.scoped.authenticate(credential).await {
            Err(AuthError::InvalidCredential) => self.inner.authenticate(credential).await,
            other => other,
        }
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        if identity.is_scoped_token {
            self.scoped.is_active(identity).await
        } else {
            self.inner.is_active(identity).await
        }
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        if identity.is_scoped_token {
            self.scoped.revocation_token(identity)
        } else {
            self.inner.revocation_token(identity)
        }
    }
}

fn has_query_token(query: Option<&str>) -> bool {
    let Some(q) = query else { return false };
    q.split('&').any(|pair| {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        key.eq_ignore_ascii_case("token")
            || key.eq_ignore_ascii_case("access_token")
            || key.eq_ignore_ascii_case("auth_token")
            || key.eq_ignore_ascii_case("scope_token")
    })
}

pub(crate) fn extract_named_cookie_value(
    headers: &HeaderMap,
    name: &str,
) -> Result<Option<String>, ApiError> {
    let mut found: Option<String> = None;
    for hv in headers.get_all(header::COOKIE) {
        let raw = hv
            .to_str()
            .map_err(|_| ApiError::unauthorized("malformed Cookie header"))?;
        for part in raw.split(';') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            if k.trim() != name {
                continue;
            }
            let val = v.trim();
            if val.is_empty() || val.chars().any(char::is_control) {
                return Err(ApiError::unauthorized("malformed session cookie"));
            }
            if let Some(prev) = &found {
                if !ct_eq(prev.as_bytes(), val.as_bytes()) {
                    return Err(ApiError::unauthorized("duplicate session cookie"));
                }
            } else {
                found = Some(val.to_string());
            }
        }
    }
    Ok(found)
}

pub(crate) fn has_named_cookie(headers: &HeaderMap, name: &str) -> bool {
    !matches!(extract_named_cookie_value(headers, name), Ok(None))
}

pub(crate) fn has_any_cookie(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .any(|v| v.to_str().map_or(true, |s| !s.trim().is_empty()))
}

/// Parses an optional single `Authorization: Bearer <token>` header, returning
/// `Ok(None)` when absent and `Err(401)` on duplicate, malformed, or non-Bearer
/// headers.
pub(crate) fn extract_bearer_token(
    headers: &HeaderMap,
) -> Result<Option<Zeroizing<String>>, ApiError> {
    let mut auth_vals = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = auth_vals.next() else {
        return Ok(None);
    };
    if auth_vals.next().is_some() {
        return Err(ApiError::unauthorized("multiple Authorization headers"));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::unauthorized("malformed Authorization header"))?
        .trim();
    let Some((scheme, rest)) = raw.split_once(' ') else {
        return Err(ApiError::unauthorized("malformed Authorization header"));
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(ApiError::unauthorized("unsupported Authorization scheme"));
    }
    let token = rest.trim();
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ApiError::unauthorized("malformed Bearer token"));
    }
    Ok(Some(Zeroizing::new(token.to_string())))
}

fn extract_credential(headers: &HeaderMap) -> Result<AuthCredential, ApiError> {
    if let Some(token) = extract_bearer_token(headers)? {
        return Ok(AuthCredential::Bearer(token));
    }

    if let Some(val) = extract_named_cookie_value(headers, HOST_SESSION_COOKIE_NAME)? {
        return Ok(AuthCredential::SessionCookie(Zeroizing::new(val)));
    }
    if let Some(val) = extract_named_cookie_value(headers, SESSION_COOKIE_NAME)? {
        return Ok(AuthCredential::SessionCookie(Zeroizing::new(val)));
    }
    if let Some(val) = extract_named_cookie_value(headers, HOST_DEVICE_COOKIE_NAME)? {
        return Ok(AuthCredential::DeviceCookie(Zeroizing::new(val)));
    }
    if let Some(val) = extract_named_cookie_value(headers, DEVICE_COOKIE_NAME)? {
        return Ok(AuthCredential::DeviceCookie(Zeroizing::new(val)));
    }
    Err(ApiError::unauthorized("authentication required"))
}

fn check_principal_header(headers: &HeaderMap, expected: &Principal) -> Result<(), ApiError> {
    let mut vals = headers.get_all(PRINCIPAL_HEADER).iter();
    let Some(first) = vals.next() else {
        return Ok(());
    };
    if vals.next().is_some() {
        return Err(ApiError::forbidden());
    }
    let raw = first.to_str().map_err(|_| ApiError::forbidden())?;
    let parsed = Principal::parse(raw).map_err(|_| ApiError::forbidden())?;
    if &parsed != expected {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

fn check_protocol_version(headers: &HeaderMap, min_version: u32) -> Result<(), ApiError> {
    let mut vals = headers.get_all(PROTOCOL_VERSION_HEADER).iter();
    let Some(first) = vals.next() else {
        return Ok(());
    };
    if vals.next().is_some() {
        return Err(ApiError::bad_request(
            "multiple x-imp-protocol-version headers",
        ));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::bad_request("invalid x-imp-protocol-version header"))?
        .trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::bad_request(
            "invalid x-imp-protocol-version header",
        ));
    }
    let version = raw
        .parse::<u32>()
        .map_err(|_| ApiError::bad_request("invalid x-imp-protocol-version header"))?;
    if version < min_version || version > DISCOVERY_PROTOCOL_VERSION {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            ErrorCode::UpgradeRequired,
            format!(
                "unsupported protocol version {version}; supported range is {min_version}..={DISCOVERY_PROTOCOL_VERSION}"
            ),
        ));
    }
    Ok(())
}

pub(crate) fn parse_single_origin(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut vals = headers.get_all(header::ORIGIN).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    first.to_str().map(|s| Some(s.trim())).map_err(|_| ())
}

pub(crate) fn is_trusted_proxy_peer(peer: Option<IpAddr>, trusted: &[IpCidr]) -> bool {
    peer.is_some_and(|ip| trusted.iter().any(|cidr| cidr.contains(ip)))
}

pub(crate) fn client_ip_from_request(
    peer_ip: Option<IpAddr>,
    headers: &HeaderMap,
    trusted_proxy: bool,
    trusted_proxies: &[IpCidr],
) -> Option<IpAddr> {
    if trusted_proxy {
        if let Some(xff) = hdr(headers, "x-forwarded-for") {
            let mut leftmost = None;
            for part in xff.split(',').rev() {
                if let Ok(ip) = part.trim().parse::<IpAddr>() {
                    leftmost = Some(ip);
                    if !is_trusted_proxy_peer(Some(ip), trusted_proxies) {
                        return Some(ip);
                    }
                }
            }
            if let Some(ip) = leftmost {
                return Some(ip);
            }
        }
    }
    peer_ip
}

const PROXY_USER_HEADERS: &[&str] = &[
    "x-forwarded-user",
    "x-remote-user",
    "remote-user",
    "x-auth-request-user",
    "x-auth-request-email",
    "x-forwarded-email",
    crate::tailscale::TAILSCALE_USER_LOGIN_HEADER,
    crate::tailscale::TAILSCALE_USER_NAME_HEADER,
    crate::tailscale::TAILSCALE_USER_PIC_HEADER,
    crate::tailscale::TAILSCALE_HEADERS_INFO_HEADER,
];

fn normalize_forwarded_proto(headers: &HeaderMap) -> Option<&'static str> {
    let raw = headers.get("x-forwarded-proto")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    if first.eq_ignore_ascii_case("https") {
        Some("https")
    } else if first.eq_ignore_ascii_case("http") {
        Some("http")
    } else {
        None
    }
}

fn normalize_forwarded_host(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-forwarded-host")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    let auth: Authority = first.parse().ok()?;
    if auth.as_str() != first {
        return None;
    }
    let (host, port) = parse_strict_host_port(&auth)?;
    Some(match port {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

fn normalize_forwarded_for(headers: &HeaderMap) -> Option<String> {
    let mut ips = Vec::new();
    for val in headers.get_all("x-forwarded-for") {
        let raw = val.to_str().ok()?;
        for part in raw.split(',') {
            let entry = part.trim();
            if entry.is_empty() {
                return None;
            }
            let ip: IpAddr = entry.parse().ok()?;
            ips.push(ip.to_string());
        }
    }
    (!ips.is_empty()).then(|| ips.join(", "))
}

fn normalize_forwarded_prefix(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-forwarded-prefix")?.to_str().ok()?;
    let first = raw.split(',').next()?.trim();
    let norm = normalize_base_path(first).ok()?;
    (!norm.is_empty()).then_some(norm)
}

fn replace_or_remove_header(headers: &mut HeaderMap, name: &'static str, val: Option<String>) {
    match val.and_then(|s| HeaderValue::from_str(&s).ok()) {
        Some(hv) => {
            headers.insert(HeaderName::from_static(name), hv);
        }
        None => {
            headers.remove(name);
        }
    }
}

fn sanitize_forwarded_headers(
    headers: &mut HeaderMap,
    trusted: bool,
    proxy_cfg: &ProxyAuthConfig,
) {
    if !trusted {
        let custom_proxy_hdr = proxy_cfg.header.trim().to_ascii_lowercase();
        let to_remove: Vec<HeaderName> = headers
            .keys()
            .filter(|k| {
                let s = k.as_str();
                s.starts_with("x-forwarded-")
                    || s == "forwarded"
                    || s == "x-real-ip"
                    || PROXY_USER_HEADERS.contains(&s)
                    || (!custom_proxy_hdr.is_empty()
                        && custom_proxy_hdr != PRINCIPAL_HEADER
                        && s == custom_proxy_hdr)
            })
            .cloned()
            .collect();
        for name in to_remove {
            headers.remove(&name);
        }
        crate::tailscale::strip_tailscale_identity_headers(headers);
        return;
    }

    if headers.contains_key("x-forwarded-proto") {
        let proto = normalize_forwarded_proto(headers).map(str::to_string);
        replace_or_remove_header(headers, "x-forwarded-proto", proto);
    }
    if headers.contains_key("x-forwarded-host") {
        let host = normalize_forwarded_host(headers);
        replace_or_remove_header(headers, "x-forwarded-host", host);
    }
    if headers.contains_key("x-forwarded-for") {
        let xff = normalize_forwarded_for(headers);
        replace_or_remove_header(headers, "x-forwarded-for", xff);
    }
    if headers.contains_key("x-forwarded-prefix") {
        let pfx = normalize_forwarded_prefix(headers);
        replace_or_remove_header(headers, "x-forwarded-prefix", pfx);
    }
    for &name in PROXY_USER_HEADERS {
        if headers.contains_key(name) {
            let valid = headers
                .get_all(name)
                .iter()
                .all(|v| v.to_str().is_ok_and(|s| !s.chars().any(char::is_control)));
            if !valid {
                headers.remove(name);
            }
        }
    }
    crate::tailscale::sanitize_trusted_tailscale_headers(headers);
}

/// Outermost middleware enforcing the fail-closed `Tailscale-Funnel-Request`
/// guard and `store.http.trusted_proxies` header sanitization against the
/// immediate peer (`SocketAddr` or Unix `SO_PEERCRED`).
pub(crate) async fn trusted_proxy_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let is_funnel = req
        .headers()
        .contains_key(crate::tailscale::TAILSCALE_FUNNEL_HEADER);
    if is_funnel
        && !crate::tailscale::is_funnel_path_allowed(
            req.uri().path(),
            &state.config.base_path,
            state.config.allow_funnel,
            &state.config.funnel_allow_paths,
        )
    {
        return ApiError::forbidden_reason("Tailscale Funnel requests are not accepted")
            .into_response();
    }
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let has_ts_unix = match req
        .extensions()
        .get::<ConnectInfo<TailscaleUnixPeerCred>>()
        .map(|ci| ci.0)
    {
        Some(cred) => {
            let expected_uid = state
                .config
                .auth
                .tailscale
                .expected_daemon_uid
                .unwrap_or(0);
            if cred.uid != expected_uid {
                sanitize_forwarded_headers(req.headers_mut(), false, &state.config.auth.proxy);
                return ApiError::forbidden_reason("untrusted Unix socket peer UID")
                    .into_response();
            }
            true
        }
        None => false,
    };
    let had_forwarded = has_ts_unix || is_funnel || has_any_forwarded_header(req.headers());
    let trusted =
        is_trusted_proxy_peer(peer_ip, &state.config.trusted_proxies) || has_ts_unix;
    sanitize_forwarded_headers(req.headers_mut(), trusted, &state.config.auth.proxy);
    // `INV-CLOUD-04`: When Unix-socket Tailscale identity auth is active, TCP
    // loopback (`127.0.0.1`) is NEVER trusted for `Tailscale-User-*` headers —
    // even when listed in `trusted_proxies` for reverse-proxy `X-Forwarded-*`.
    if is_funnel || (!has_ts_unix && state.config.auth.tailscale.identity_auth) {
        crate::tailscale::strip_tailscale_identity_headers(req.headers_mut());
    }
    req.extensions_mut().insert(TrustedProxy(trusted));
    req.extensions_mut().insert(FunnelRequest(is_funnel));
    req.extensions_mut().insert(ForwardedRequest(had_forwarded));
    next.run(req).await
}

pub(crate) fn is_https_request(headers: &HeaderMap, trusted_proxy: bool) -> bool {
    trusted_proxy
        && hdr(headers, "x-forwarded-proto").is_some_and(|v| {
            v.split(',')
                .next()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
        })
}

pub(crate) fn effective_request_host_port(
    headers: &HeaderMap,
    trusted_proxy: bool,
) -> Option<(String, Option<u16>)> {
    if trusted_proxy {
        if let Some(fwd) = hdr(headers, "x-forwarded-host")
            .and_then(|h| h.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(hp) = split_host_port(fwd) {
                return Some(hp);
            }
        }
    }
    let raw_host = hdr(headers, header::HOST.as_str())?.trim();
    split_host_port(raw_host).ok()
}

pub(crate) fn effective_request_host(headers: &HeaderMap, trusted_proxy: bool) -> Option<String> {
    effective_request_host_port(headers, trusted_proxy).map(|(h, _)| h)
}

pub(crate) fn resolve_request_origin_with(
    headers: &HeaderMap,
    trusted_proxy: bool,
) -> Result<String, ApiError> {
    let scheme = if is_https_request(headers, trusted_proxy) {
        "https"
    } else {
        "http"
    };
    let (host, port) = effective_request_host_port(headers, trusted_proxy)
        .ok_or_else(|| ApiError::forbidden_reason("missing or invalid Host header"))?;
    let is_default = matches!((scheme, port), ("http", Some(80)) | ("https", Some(443)));
    let auth = match port.filter(|_| !is_default) {
        Some(p) => format!("{host}:{p}"),
        None => host,
    };
    Ok(format!("{scheme}://{auth}"))
}

pub(crate) fn is_allowed_origin_host(
    origin_host: &str,
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
) -> bool {
    let Some(req_host) = effective_request_host(headers, trusted_proxy) else {
        return false;
    };
    if is_loopback_host(origin_host) {
        return is_loopback_host(&req_host);
    }
    (allow_remote || trusted_proxy) && origin_host.eq_ignore_ascii_case(&req_host)
}

fn is_local_cleartext_host(host: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    let bare = strip_brackets(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    v4.is_loopback() || v4.is_private() || v4.is_link_local()
                } else {
                    v6.is_loopback()
                        || ((v6.segments()[0] & 0xfe00) == 0xfc00
                            && !crate::tailscale::is_tailscale_ipv6_ula(v6))
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            }
        };
    }
    if host.contains('[') || host.contains(']') {
        return false;
    }
    let lc = bare.to_ascii_lowercase();
    if lc.is_empty() || lc.contains(':') || lc.starts_with('.') {
        return false;
    }
    lc.ends_with(".local") || lc.ends_with(".localhost") || !lc.contains('.')
}

pub(crate) fn should_set_session_cookie_secure(headers: &HeaderMap, trusted_proxy: bool) -> bool {
    if is_https_request(headers, trusted_proxy) {
        return true;
    }
    let Some(host) = effective_request_host(headers, trusted_proxy) else {
        return true;
    };
    !is_local_cleartext_host(&host)
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| v6.is_loopback(), |v4| v4.is_loopback()),
    }
}

pub(crate) fn should_set_device_cookie_secure(
    headers: &HeaderMap,
    trusted_proxy: bool,
    peer_ip: Option<IpAddr>,
) -> bool {
    if is_https_request(headers, trusted_proxy) {
        return true;
    }
    if trusted_proxy
        && [
            "x-forwarded-proto",
            "x-forwarded-host",
            "x-forwarded-for",
            "forwarded",
            "x-real-ip",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return true;
    }
    if !peer_ip.is_some_and(is_loopback_ip) {
        return true;
    }
    let Some(host) = effective_request_host(headers, trusted_proxy) else {
        return true;
    };
    !is_loopback_host(&host)
}

fn scoped_cookie_header(
    name: &str,
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    let sec = if secure { "; Secure" } else { "" };
    let path = if base_path.is_empty() { "/" } else { base_path };
    if clear {
        format!("{name}=; HttpOnly; SameSite=Lax; Path={path}; Max-Age=0{sec}")
    } else {
        format!("{name}={token}; HttpOnly; SameSite=Lax; Path={path}; Max-Age={max_age_secs}{sec}")
    }
}

pub(crate) fn session_cookie_header(
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    scoped_cookie_header(
        SESSION_COOKIE_NAME,
        token,
        max_age_secs,
        secure,
        clear,
        base_path,
    )
}

pub(crate) fn device_cookie_header(
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    scoped_cookie_header(
        DEVICE_COOKIE_NAME,
        token,
        max_age_secs,
        secure,
        clear,
        base_path,
    )
}

/// Formats an HTTPS-only `HttpOnly; Secure; SameSite=Strict` cookie header using
/// the RFC 6265bis `__Host-` prefix when mounted at `/` (`base_path.is_empty()`),
/// or falling back to `fallback_name` scoped to `Path=<base_path>` on sub-paths.
fn strict_host_cookie_header(
    host_name: &str,
    fallback_name: &str,
    token: &str,
    max_age_secs: u64,
    clear: bool,
    base_path: &str,
) -> String {
    let (name, path) = if base_path.is_empty() {
        (host_name, "/")
    } else {
        (fallback_name, base_path)
    };
    if clear {
        format!("{name}=; HttpOnly; Secure; SameSite=Strict; Path={path}; Max-Age=0")
    } else {
        format!("{name}={token}; HttpOnly; Secure; SameSite=Strict; Path={path}; Max-Age={max_age_secs}")
    }
}

pub(crate) fn strict_session_cookie_header(
    token: &str,
    max_age_secs: u64,
    clear: bool,
    base_path: &str,
) -> String {
    strict_host_cookie_header(
        HOST_SESSION_COOKIE_NAME,
        SESSION_COOKIE_NAME,
        token,
        max_age_secs,
        clear,
        base_path,
    )
}

pub(crate) fn strict_device_cookie_header(
    token: &str,
    max_age_secs: u64,
    clear: bool,
    base_path: &str,
) -> String {
    strict_host_cookie_header(
        HOST_DEVICE_COOKIE_NAME,
        DEVICE_COOKIE_NAME,
        token,
        max_age_secs,
        clear,
        base_path,
    )
}

pub(crate) fn append_strict_web_cookies(
    headers: &mut HeaderMap,
    bundle: &crate::device_auth::WebCookieBundle,
    base_path: &str,
) {
    let dev_cookie = strict_device_cookie_header(
        &bundle.device_token,
        bundle.device_expires_in,
        false,
        base_path,
    );
    let sess_cookie = strict_session_cookie_header(
        &bundle.session_token,
        bundle.session_expires_in,
        false,
        base_path,
    );
    for raw in [dev_cookie, sess_cookie] {
        if let Ok(hv) = HeaderValue::from_str(&raw) {
            headers.append(header::SET_COOKIE, hv);
        }
    }
}

const COOKIE_CSRF_CROSS_ORIGIN: &str = "cross-origin cookie request rejected";
const COOKIE_CSRF_MISSING_ORIGIN: &str = "missing Origin header for cookie request";
const AMBIENT_CSRF_CROSS_ORIGIN: &str = "cross-origin ambient auth request rejected";
const AMBIENT_CSRF_MISSING_ORIGIN: &str = "missing Origin header for ambient auth request";

#[derive(Clone, Copy)]
struct SameOriginCsrfPolicy {
    require_signal: bool,
    cross_origin_msg: &'static str,
    missing_origin_msg: &'static str,
}

fn check_same_origin_csrf(
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
    policy: SameOriginCsrfPolicy,
) -> Result<(), ApiError> {
    let mut sfs_vals = headers.get_all("sec-fetch-site").iter();
    let sfs_single = if let Some(first) = sfs_vals.next() {
        if sfs_vals.next().is_some() {
            return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
        }
        let val = first.to_str().map_err(|_| ApiError::forbidden())?.trim();
        if !val.eq_ignore_ascii_case("same-origin") && !val.eq_ignore_ascii_case("none") {
            return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
        }
        Some(val)
    } else {
        None
    };
    let origin = parse_single_origin(headers)
        .map_err(|_| ApiError::forbidden_reason("invalid Origin header"))?;
    let Some(raw_origin) = origin else {
        if !policy.require_signal {
            return Ok(());
        }
        let is_same_origin_fetch =
            sfs_single.is_some_and(|v| v.eq_ignore_ascii_case("same-origin"));
        return if is_same_origin_fetch {
            Ok(())
        } else {
            Err(ApiError::forbidden_reason(policy.missing_origin_msg))
        };
    };
    let norm_origin = validate_cors_origin(raw_origin)
        .map_err(|_| ApiError::forbidden_reason("invalid Origin header"))?;
    let Some((scheme, origin_auth)) = norm_origin.split_once("://") else {
        return Err(ApiError::forbidden_reason("invalid Origin header"));
    };
    if !matches!(scheme, "http" | "https") {
        return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
    }
    let Some(host) = effective_request_host(headers, trusted_proxy) else {
        return Err(ApiError::forbidden_reason("missing or invalid Host header"));
    };
    if !is_allowed_origin_host(&host, headers, allow_remote, trusted_proxy) {
        return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
    }
    let Some(origin_host) = authority_host(origin_auth) else {
        return Err(ApiError::forbidden_reason("invalid Origin header"));
    };
    if !is_allowed_origin_host(&origin_host, headers, allow_remote, trusted_proxy) {
        return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
    }
    let expected_origin = resolve_request_origin_with(headers, trusted_proxy)?;
    if norm_origin != expected_origin {
        return Err(ApiError::forbidden_reason(policy.cross_origin_msg));
    }
    Ok(())
}

pub(crate) fn check_cookie_csrf(
    method: &Method,
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
) -> Result<(), ApiError> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    check_same_origin_csrf(
        headers,
        allow_remote,
        trusted_proxy,
        SameOriginCsrfPolicy {
            require_signal: true,
            cross_origin_msg: COOKIE_CSRF_CROSS_ORIGIN,
            missing_origin_msg: COOKIE_CSRF_MISSING_ORIGIN,
        },
    )
}

/// Validates same-origin CSRF headers for ambient SSO requests.
///
/// Non-safe methods require a matching `Origin` or `Sec-Fetch-Site: same-origin`.
/// When `check_safe_methods` is true, `GET`/`HEAD` also validate any present
/// `Origin` or `Sec-Fetch-Site` without requiring either header (or `Host` when
/// `Origin` is absent).
pub(crate) fn check_ambient_csrf(
    method: &Method,
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
    check_safe_methods: bool,
) -> Result<(), ApiError> {
    let is_safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if is_safe && !check_safe_methods {
        return Ok(());
    }
    check_same_origin_csrf(
        headers,
        allow_remote,
        trusted_proxy,
        SameOriginCsrfPolicy {
            require_signal: !is_safe,
            cross_origin_msg: AMBIENT_CSRF_CROSS_ORIGIN,
            missing_origin_msg: AMBIENT_CSRF_MISSING_ORIGIN,
        },
    )
}

/// Maps an external login / handle / email (`"alice@example.com"`, `"alice"`,
/// or `"human:alice"`) into a validated `Principal::Human("human:<id>")`,
/// enforcing `allowed_domains` when non-empty and rejecting the reserved
/// default `human:owner` principal.
pub(crate) fn map_external_login_to_human_principal(
    raw: &str,
    allowed_domains: &[String],
) -> Result<Principal, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("empty or control-character login".to_string());
    }
    let without_prefix = trimmed.strip_prefix("human:").unwrap_or(trimmed);
    let local = if let Some((l, dom)) = without_prefix.split_once('@') {
        if !allowed_domains.is_empty() {
            let dom_lc = dom.trim().to_ascii_lowercase();
            if !allowed_domains.iter().any(|d| d == &dom_lc) {
                return Err(format!("login domain '{dom_lc}' is not in allowed_domains"));
            }
        }
        l
    } else {
        if !allowed_domains.is_empty() {
            return Err("login is missing email domain required by allowed_domains".to_string());
        }
        without_prefix
    };
    let normalized = local.trim().to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.len() > 64
        || normalized.contains("--")
        || !normalized
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || matches!(
            normalized.as_str(),
            "store"
                | "system"
                | "plugin"
                | "agent"
                | "role"
                | "human"
                | "owner"
                | "local"
                | "user"
                | "you"
                | "all"
                | "personal"
                | "team"
        )
    {
        return Err(format!("invalid human login handle '{normalized}'"));
    }
    let candidate = format!("human:{normalized}");
    validate_non_default_principal("external login", &candidate).map_err(|e| e.to_string())?;
    Principal::parse(&candidate).map_err(|_| format!("invalid human principal '{candidate}'"))
}

fn min_auth_scope(a: AuthScope, b: AuthScope) -> AuthScope {
    let rank = |s: AuthScope| match s {
        AuthScope::ReadOnly => 0u8,
        AuthScope::Peer => 1u8,
        AuthScope::Owner => 2u8,
    };
    if rank(a) <= rank(b) {
        a
    } else {
        b
    }
}

fn store_members_table_spec() -> TableSpec {
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

pub(crate) const PRINCIPAL_NOT_PERMITTED_REASON: &str = "principal is not permitted";

/// Validates a canonical principal via [`validate_caller_principal`] and also
/// rejects [`DEFAULT_HUMAN_PRINCIPAL`] (case-insensitively) for external logins,
/// new member/pin inputs, and unrostered callers.
pub(crate) fn validate_non_default_principal(
    field: &str,
    raw: &str,
) -> Result<String, impromptu_store::CommitError> {
    let canon = validate_caller_principal(field, raw)?;
    if canon.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(impromptu_store::CommitError::PermissionDenied(format!(
            "permission denied: default principal '{DEFAULT_HUMAN_PRINCIPAL}' is not permitted for {field}"
        )));
    }
    Ok(canon)
}

/// Returns `true` when `headers` carries any forwarding or reverse-proxy header.
pub(crate) fn has_any_forwarded_header(headers: &HeaderMap) -> bool {
    headers.keys().any(|k| {
        let s = k.as_str();
        s.starts_with("x-forwarded-")
            || s == "forwarded"
            || s == "x-real-ip"
            || s == "via"
            || s == crate::tailscale::TAILSCALE_FUNNEL_HEADER
            || PROXY_USER_HEADERS.contains(&s)
    })
}

/// Request-edge context evaluated before binding a solo (`S = 1`) loopback
/// `auto_bearer` session (ADR 0001).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopbackAutoBearerRequest<'a> {
    /// Immediate TCP peer IP (`None` fails closed).
    pub peer_ip: Option<IpAddr>,
    /// Raw `Host` header hostname without port (`None` or non-loopback fails closed).
    pub host: Option<&'a str>,
    /// True when any forwarding/proxy header or proxy hop was observed on ingress.
    pub is_forwarded: bool,
    /// True when `Tailscale-Funnel-Request` was present on ingress.
    pub is_funnel: bool,
    /// True when the server allows remote access (`allow_remote`).
    pub allow_remote: bool,
    /// True when any external auth provider (OIDC, trusted proxy, Tailscale identity) is enabled.
    pub has_external_auth: bool,
}

impl LoopbackAutoBearerRequest<'_> {
    fn edge_allows(&self) -> bool {
        !self.allow_remote
            && !self.has_external_auth
            && !self.is_forwarded
            && !self.is_funnel
            && self.peer_ip.is_some_and(is_loopback_ip)
            && self.host.is_some_and(is_loopback_host)
    }
}

/// Resolves the sole `Active` `Owner` principal eligible for a direct,
/// unforwarded loopback `auto_bearer` session (ADR 0001).
///
/// Returns `Ok(None)` (with zero Store reads when edge guards fail) for
/// non-loopback peers or hosts, forwarded or Funnel requests, `allow_remote`,
/// enabled external auth, `S = 0`, `S > 1`, a sole row that is `suspended`,
/// `disabled`, or non-`owner`, or a principal whose actor node is revoked.
/// Returns `Err` on Store read/decode failures so callers fail closed.
pub fn resolve_loopback_auto_bearer_owner(
    backend: &dyn StoreBackend,
    req: LoopbackAutoBearerRequest<'_>,
) -> Result<Option<Principal>, String> {
    if !req.edge_allows() {
        return Ok(None);
    }
    let summary = inspect_sovereign_roster(backend)?;
    let Some(owner_str) = summary.sole_active_owner() else {
        return Ok(None);
    };
    let Ok(principal) = Principal::parse(owner_str) else {
        return Ok(None);
    };
    if !principal.is_human() {
        return Ok(None);
    }
    if principal_node_revoked_reason(backend, &principal)
        .map_err(|e| e.message)?
        .is_some()
    {
        return Ok(None);
    }
    Ok(Some(principal))
}

/// Validates `raw` under [`validate_non_default_principal`], except allowing
/// exact [`DEFAULT_HUMAN_PRINCIPAL`] iff `has_members` is `true` and an explicit
/// `store_members` row exists for it (ADR 0001). Returns `403` on rejected
/// principals (including unrostered `human:owner` and `human:OWNER`) and `500`
/// on Store lookup errors.
pub(crate) fn require_principal_or_rostered_default(
    backend: &dyn StoreBackend,
    has_members: bool,
    field: &str,
    raw: &str,
) -> Result<String, ApiError> {
    if has_members
        && raw.trim() == DEFAULT_HUMAN_PRINCIPAL
        && lookup_store_member_row(backend, DEFAULT_HUMAN_PRINCIPAL)
            .map_err(|_| ApiError::internal())?
            .is_some()
    {
        return Ok(DEFAULT_HUMAN_PRINCIPAL.to_string());
    }
    validate_non_default_principal(field, raw)
        .map_err(|_| ApiError::forbidden_reason(PRINCIPAL_NOT_PERMITTED_REASON))
}

/// Same as [`require_principal_or_rostered_default`], mapping principal
/// validation failures to `400 Bad Request` for control-plane request inputs.
pub(crate) fn validate_principal_or_rostered_default_bad_request(
    backend: &dyn StoreBackend,
    field: &str,
    raw: &str,
) -> Result<String, ApiError> {
    if raw.trim() == DEFAULT_HUMAN_PRINCIPAL
        && store_members_is_populated(backend).map_err(|_| ApiError::internal())?
        && lookup_store_member_row(backend, DEFAULT_HUMAN_PRINCIPAL)
            .map_err(|_| ApiError::internal())?
            .is_some()
    {
        return Ok(DEFAULT_HUMAN_PRINCIPAL.to_string());
    }
    validate_non_default_principal(field, raw).map_err(ApiError::bad_request)
}

/// Checks canonical revocation tags on `principal` (and its `human:<owner>`
/// controller for owned `agent:<owner>--*` handles), rejecting deleted
/// `agent:*` tombstones while treating deleted `human:*` tombstones as absent.
/// Returns `Ok(Some(reason))` when revoked, or sanitized `500` on read errors.
pub(crate) fn principal_node_revoked_reason(
    backend: &dyn StoreBackend,
    principal: &Principal,
) -> Result<Option<&'static str>, ApiError> {
    let owned_owner;
    let human_id = match principal {
        Principal::Human(h) => Some(h.as_str()),
        Principal::Agent(a) => {
            match backend.read(StoreRead::Node { id: a.clone() }) {
                Ok(StoreReadResult::Node(Some(n))) if n.deleted || node_has_revocation_tag(&n) => {
                    return Ok(Some("agent principal is revoked or suspended"));
                }
                Ok(StoreReadResult::Node(_)) => {}
                Ok(_) | Err(_) => return Err(ApiError::internal()),
            }
            owned_owner = owned_agent_namespace_owner(a);
            owned_owner.as_deref()
        }
    };
    if let Some(human) = human_id {
        if read_live_node(backend, human)?.is_some_and(|n| node_has_revocation_tag(&n)) {
            return Ok(Some("store member is revoked or suspended"));
        }
    }
    Ok(None)
}

fn append_viewer_acl_tag(identity: &mut AuthenticatedIdentity, tag: String) {
    identity.viewer_acl_tag = Some(match identity.viewer_acl_tag.take() {
        Some(prev) => format!("{prev}|{tag}"),
        None => tag,
    });
}

pub(crate) fn lookup_store_member_row(
    backend: &dyn StoreBackend,
    human: &str,
) -> Result<Option<(String, String)>, String> {
    let req = StoreRead::TableGet {
        table: "store_members".into(),
        pk: SqlVal::Text(human.to_string()),
    };
    match backend.try_read_table_spec(&store_members_table_spec(), req)? {
        None | Some(StoreReadResult::TableRow(None)) => Ok(None),
        Some(StoreReadResult::TableRow(Some(row))) => {
            let role = match row.columns.get("role") {
                Some(SqlVal::Text(s)) => s.trim().to_ascii_lowercase(),
                _ => String::new(),
            };
            let status = match row.columns.get("status") {
                Some(SqlVal::Text(s)) => s.trim().to_ascii_lowercase(),
                _ => String::new(),
            };
            Ok(Some((role, status)))
        }
        Some(other) => Err(format!("unexpected store_members read result: {other:?}")),
    }
}

fn role_to_auth_scope_ceiling(role: &str, is_human: bool) -> Result<AuthScope, ApiError> {
    match role {
        "owner" => Ok(if is_human {
            AuthScope::Owner
        } else {
            AuthScope::Peer
        }),
        "admin" | "member" => Ok(AuthScope::Peer),
        "guest" => Ok(AuthScope::ReadOnly),
        _ => Err(ApiError::forbidden_reason("invalid store_members role")),
    }
}

pub(crate) const NOT_ACTIVE_MEMBER_REASON: &str = "principal is not an active store member";

/// Evaluates canonical principal constraints, principal-node revocation, and
/// `store_members` role clamping for `identity` uniformly for all `N` (ADR 0001).
/// Rejects unlisted external SSO callers with `403` on both empty and populated
/// rosters. Mutates `identity.scope` to
/// `min(identity.scope, device_ceiling, role_ceiling)` (clamped to `ReadOnly`
/// for `TokenAccessMode::Ro`) and folds `mu:<role>:<status>:<scope>` (or
/// `mu:unseeded:<scope>` when `store_members` is empty, `mu:team-agent:<scope>`
/// for unprefixed team agents) into `identity.viewer_acl_tag` so weak ETags
/// invalidate on membership changes.
pub(crate) fn evaluate_store_member_access(
    backend: &dyn StoreBackend,
    identity: &mut AuthenticatedIdentity,
) -> Result<(), ApiError> {
    let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;

    // Enforce device_scope / token_mode clamping and principal-node revocation
    // uniformly for all N (ADR 0001 Phase 1).
    let mut base_ceiling = identity.device_scope.map_or(identity.scope, |ds| {
        min_auth_scope(identity.scope, ds.into_auth_scope(&identity.principal))
    });
    if identity.token_mode == Some(TokenAccessMode::Ro) {
        base_ceiling = AuthScope::ReadOnly;
    }

    let p_str = identity.principal.as_str();
    let rostered_default_row = if has_members && p_str == DEFAULT_HUMAN_PRINCIPAL {
        lookup_store_member_row(backend, DEFAULT_HUMAN_PRINCIPAL)
            .map_err(|_| ApiError::internal())?
    } else {
        None
    };
    if rostered_default_row.is_none()
        && validate_non_default_principal("session principal", p_str).is_err()
    {
        return Err(ApiError::forbidden_reason(PRINCIPAL_NOT_PERMITTED_REASON));
    }
    if let Some(reason) = principal_node_revoked_reason(backend, &identity.principal)? {
        return Err(ApiError::forbidden_reason(reason));
    }
    if identity.solo_only {
        let summary = inspect_sovereign_roster(backend).map_err(|_| ApiError::internal())?;
        if summary.sole_active_owner() != Some(p_str) {
            return Err(ApiError::unauthorized("authentication required"));
        }
    }

    if !has_members {
        if identity.is_external_sso {
            return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
        }
        let clamped = if identity.principal.is_human() {
            base_ceiling
        } else {
            min_auth_scope(base_ceiling, AuthScope::Peer)
        };
        identity.scope = clamped;
        append_viewer_acl_tag(identity, format!("mu:unseeded:{clamped:?}"));
        return Ok(());
    }

    let (lookup_human, is_human) = match &identity.principal {
        Principal::Human(h) => (h.clone(), true),
        Principal::Agent(a) => match owned_agent_namespace_owner(a) {
            Some(owner) => (owner, false),
            None => {
                if identity.is_external_sso {
                    return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
                }
                // Unprefixed team agent in a populated MultiUser store: clamp to <= Peer.
                let clamped = min_auth_scope(base_ceiling, AuthScope::Peer);
                identity.scope = clamped;
                append_viewer_acl_tag(identity, format!("mu:team-agent:{clamped:?}"));
                return Ok(());
            }
        },
    };

    let member_row = if is_human && lookup_human == DEFAULT_HUMAN_PRINCIPAL {
        rostered_default_row
    } else {
        lookup_store_member_row(backend, &lookup_human).map_err(|_| ApiError::internal())?
    };
    let Some((role, status)) = member_row else {
        if identity.is_external_sso {
            return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
        }
        let clamped = min_auth_scope(base_ceiling, AuthScope::ReadOnly);
        identity.scope = clamped;
        append_viewer_acl_tag(identity, format!("mu:guest:unlisted:{clamped:?}"));
        return Ok(());
    };
    if status != "active" {
        return Err(ApiError::forbidden_reason(
            "store member is revoked or suspended",
        ));
    }

    let role_ceiling = role_to_auth_scope_ceiling(&role, is_human)?;
    let clamped = min_auth_scope(base_ceiling, role_ceiling);
    identity.scope = clamped;
    append_viewer_acl_tag(identity, format!("mu:{role}:{status}:{clamped:?}"));
    Ok(())
}

/// Checks whether a previously authenticated `identity` is still active and has
/// not been revoked or downgraded in `store_members` (used by live SSE streams).
pub(crate) fn is_store_member_active_for_identity(
    backend: &dyn StoreBackend,
    identity: &AuthenticatedIdentity,
) -> Result<bool, AuthError> {
    if identity.from_ambient_auth && !identity.is_external_sso {
        // Sessionless loopback auto_bearer stays valid only while S == 1 and
        // the sole non-revoked row remains this exact active owner.
        let summary = inspect_sovereign_roster(backend).map_err(AuthError::Internal)?;
        if summary.sole_active_owner() != Some(identity.principal.as_str()) {
            return Ok(false);
        }
    }
    let mut probe = identity.clone();
    match evaluate_store_member_access(backend, &mut probe) {
        Ok(_) => Ok(min_auth_scope(probe.scope, identity.scope) == identity.scope),
        Err(e) if e.status == StatusCode::FORBIDDEN || e.status == StatusCode::UNAUTHORIZED => {
            Ok(false)
        }
        Err(e) => Err(AuthError::Internal(e.message)),
    }
}

/// Runs [`is_store_member_active_for_identity`] (and optionally
/// [`principal_node_revoked_reason`]) off the async runtime thread, failing
/// closed (`false`) on inactive status or any backend/join error.
pub(crate) async fn is_store_member_active_async(
    backend: &Arc<dyn StoreBackend>,
    identity: &AuthenticatedIdentity,
    check_node_rev: bool,
) -> bool {
    let backend = Arc::clone(backend);
    let id_check = identity.clone();
    let res = run_blocking(move || {
        if check_node_rev
            && principal_node_revoked_reason(backend.as_ref(), &id_check.principal)?.is_some()
        {
            return Ok(false);
        }
        is_store_member_active_for_identity(backend.as_ref(), &id_check)
            .map_err(|_| ApiError::internal())
    })
    .await;
    matches!(res, Ok(true))
}

fn authenticate_proxy_header(
    headers: &HeaderMap,
    proxy_cfg: &ProxyAuthConfig,
) -> Result<AuthenticatedIdentity, ApiError> {
    let hdr_name = proxy_cfg.header.trim();
    if hdr_name.is_empty() {
        return Err(ApiError::unauthorized("proxy auth header is not configured"));
    }
    let mut vals = headers.get_all(hdr_name).iter();
    let Some(first) = vals.next() else {
        return Err(ApiError::unauthorized("authentication required"));
    };
    if vals.next().is_some() {
        return Err(ApiError::unauthorized("multiple proxy identity headers"));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::unauthorized("malformed proxy identity header"))?;
    let principal =
        map_external_login_to_human_principal(raw, &proxy_cfg.allowed_domains)
            .map_err(|_| ApiError::forbidden_reason("invalid proxy identity principal"))?;
    let mut identity = AuthenticatedIdentity::new(
        principal.clone(),
        proxy_cfg.default_scope.into_auth_scope(&principal),
        AuthTransport::Bearer,
    );
    identity.device_scope = Some(proxy_cfg.default_scope);
    identity.is_external_sso = true;
    identity.from_ambient_auth = true;
    Ok(identity)
}

async fn bind_scope_token_async(
    state: &AppState,
    raw_token: Zeroizing<String>,
) -> Result<Store, ApiError> {
    let store = state.store.clone();
    let secret = Arc::clone(&state.scope_token_secret);
    run_blocking(move || {
        store
            .with_signed_scope_token(&secret, raw_token.as_str())
            .map_err(ApiError::from_scope_token_auth_error)
    })
    .await
}

fn identity_from_scope_token(scoped: &Store) -> Result<AuthenticatedIdentity, ApiError> {
    let token = scoped.scope_token().ok_or_else(ApiError::internal)?;
    let principal = Principal::parse(token.actor()).map_err(|_| ApiError::forbidden())?;
    let mut id = AuthenticatedIdentity::new(
        principal,
        scope_token_auth_ceiling(token),
        AuthTransport::Bearer,
    );
    id.expires_at_ms = Some(token.expires_at_ms());
    id.pinned_store_uid = Some(token.store_uid().to_string());
    id.from_scope_token_only = true;
    append_viewer_acl_tag(&mut id, scope_token_viewer_tag(token));
    Ok(id)
}

/// Fail-closed authentication, principal-binding, CSRF, and protocol-version
/// middleware applied to every `/api/v1/*` and authenticated `/api/auth/*` route.
pub(crate) async fn auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let (mut resp, is_ambient) = auth_middleware_inner(state, req, next).await;
    if is_ambient {
        resp.extensions_mut().insert(AmbientAuthResponse);
    }
    resp
}

async fn auth_middleware_inner(
    state: AppState,
    mut req: Request,
    next: Next,
) -> (Response, bool) {
    if has_query_token(req.uri().query()) {
        return (
            ApiError::unauthorized("credentials in URL query strings are not accepted")
                .into_response(),
            false,
        );
    }
    let trusted_proxy = req
        .extensions()
        .get::<TrustedProxy>()
        .is_some_and(|tp| tp.0);
    let is_funnel = req
        .extensions()
        .get::<FunnelRequest>()
        .is_some_and(|f| f.0);

    let has_explicit_cred = req.headers().contains_key(header::AUTHORIZATION)
        || has_named_cookie(req.headers(), HOST_SESSION_COOKIE_NAME)
        || has_named_cookie(req.headers(), SESSION_COOKIE_NAME)
        || has_named_cookie(req.headers(), HOST_DEVICE_COOKIE_NAME)
        || has_named_cookie(req.headers(), DEVICE_COOKIE_NAME);

    let header_scope_token = match extract_scope_token_header(req.headers()) {
        Ok(tok) => tok,
        Err(e) => return (e.into_response(), false),
    };
    let mut scoped_store: Option<Store> = None;
    let mut via_proxy_principal_hdr = false;
    let mut is_ambient = false;
    let mut from_loopback_auto_bearer = false;
    let mut claimed_ts_cookies: Option<crate::device_auth::WebCookieBundle> = None;
    let mut identity = if has_explicit_cred {
        let credential = match extract_credential(req.headers()) {
            Ok(c) => c,
            Err(e) => return (e.into_response(), false),
        };
        if matches!(&credential, AuthCredential::Bearer(tok) if tok.starts_with(SCOPE_TOKEN_PREFIX))
        {
            if let Some(ref hdr_tok) = header_scope_token {
                if !ct_eq(credential.secret().as_bytes(), hdr_tok.as_bytes()) {
                    return (
                        ApiError::forbidden_reason("conflicting scope tokens in headers")
                            .into_response(),
                        false,
                    );
                }
            }
            let raw = Zeroizing::new(credential.secret().to_string());
            let bound = match bind_scope_token_async(&state, raw).await {
                Ok(s) => s,
                Err(e) => return (e.into_response(), false),
            };
            let id = match identity_from_scope_token(&bound) {
                Ok(id) => id,
                Err(e) => return (e.into_response(), false),
            };
            scoped_store = Some(bound);
            id
        } else {
            let expected_transport = credential.transport();
            let id = match state.auth_backend.authenticate(&credential).await {
                Ok(id) => id,
                Err(e) => return (e.into_api_error().into_response(), false),
            };
            if id.transport != expected_transport {
                return (
                    ApiError::unauthorized("credential transport mismatch").into_response(),
                    false,
                );
            }
            id
        }
    } else if let Some(peer_cred) = req
        .extensions()
        .get::<ConnectInfo<TailscaleUnixPeerCred>>()
        .map(|ci| ci.0)
    {
        if is_funnel {
            return (
                ApiError::forbidden_reason("Tailscale Funnel requests are not accepted")
                    .into_response(),
                false,
            );
        }
        if !state.config.auth.tailscale.identity_auth {
            return (
                ApiError::unauthorized("authentication required").into_response(),
                false,
            );
        }
        is_ambient = true;
        // Validate before whois/claim so cross-site POSTs and subresource GET/HEAD
        // requests cannot claim first-owner or mint an orphaned device record.
        if let Err(e) = check_ambient_csrf(
            req.method(),
            req.headers(),
            state.config.allow_remote,
            trusted_proxy,
            true,
        ) {
            return (e.into_response(), true);
        }
        let outcome = match crate::tailscale::authenticate_and_claim_tailscale_unix_request(
            &state,
            peer_cred,
            req.headers(),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return (e.into_response(), true),
        };
        claimed_ts_cookies = outcome.claimed_cookies;
        let mut id = AuthenticatedIdentity::new(
            outcome.principal.clone(),
            outcome.device_scope.into_auth_scope(&outcome.principal),
            AuthTransport::Bearer,
        );
        id.device_scope = Some(outcome.device_scope);
        id.is_external_sso = true;
        id.from_ambient_auth = true;
        id
    } else if trusted_proxy && !is_funnel && state.config.auth.proxy.enabled {
        let proxy_hdr = state.config.auth.proxy.header.trim();
        is_ambient = !proxy_hdr.is_empty() && req.headers().contains_key(proxy_hdr);
        let id = match authenticate_proxy_header(req.headers(), &state.config.auth.proxy) {
            Ok(id) => id,
            Err(e) => return (e.into_response(), is_ambient),
        };
        // Check non-safe methods only: colocated UI proxies do not rewrite Origin on
        // safe GET/HEAD, and proxy-header authentication is pure (CORS is withheld).
        if let Err(e) = check_ambient_csrf(
            req.method(),
            req.headers(),
            state.config.allow_remote,
            trusted_proxy,
            false,
        ) {
            return (e.into_response(), is_ambient);
        }
        if state.config.auth.proxy.header.eq_ignore_ascii_case(PRINCIPAL_HEADER) {
            via_proxy_principal_hdr = true;
        }
        id
    } else if let Some(ref hdr_tok) = header_scope_token {
        let bound = match bind_scope_token_async(&state, hdr_tok.clone()).await {
            Ok(s) => s,
            Err(e) => return (e.into_response(), false),
        };
        let id = match identity_from_scope_token(&bound) {
            Ok(id) => id,
            Err(e) => return (e.into_response(), false),
        };
        scoped_store = Some(bound);
        id
    } else if state.loopback_auto_bearer {
        let peer_ip = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        let is_forwarded = req
            .extensions()
            .get::<ForwardedRequest>()
            .is_some_and(|f| f.0)
            || has_any_forwarded_header(req.headers());
        let host = (req.headers().get_all(header::HOST).iter().count() == 1)
            .then(|| effective_request_host(req.headers(), false))
            .flatten();
        let has_external_auth = state.config.auth.oidc.enabled
            || state.config.auth.proxy.enabled
            || state.config.auth.tailscale.identity_auth;
        let allow_remote = state.config.allow_remote;
        let edge_req = LoopbackAutoBearerRequest {
            peer_ip,
            host: host.as_deref(),
            is_forwarded,
            is_funnel,
            allow_remote,
            has_external_auth,
        };
        if !edge_req.edge_allows() {
            return (
                ApiError::unauthorized("authentication required").into_response(),
                false,
            );
        }
        is_ambient = true;
        if let Err(e) = check_ambient_csrf(req.method(), req.headers(), false, false, true) {
            return (e.into_response(), true);
        }
        let backend = state.store.backend().clone();
        let resolved = run_blocking(move || {
            resolve_loopback_auto_bearer_owner(
                backend.as_ref(),
                LoopbackAutoBearerRequest {
                    peer_ip,
                    host: host.as_deref(),
                    is_forwarded,
                    is_funnel,
                    allow_remote,
                    has_external_auth,
                },
            )
            .map_err(|_| ApiError::internal())
        })
        .await;
        match resolved {
            Ok(Some(owner)) => {
                from_loopback_auto_bearer = true;
                let mut id =
                    AuthenticatedIdentity::new(owner, AuthScope::Owner, AuthTransport::Bearer);
                id.from_ambient_auth = true;
                id
            }
            Ok(None) => {
                return (
                    ApiError::unauthorized("authentication required").into_response(),
                    true,
                );
            }
            Err(e) => return (e.into_response(), true),
        }
    } else {
        return (
            ApiError::unauthorized("authentication required").into_response(),
            false,
        );
    };

    if Principal::parse(identity.principal.as_str()).ok().as_ref() != Some(&identity.principal) {
        return (ApiError::forbidden().into_response(), is_ambient);
    }
    if identity.is_expired_at(state.store.backend().now_ms()) {
        return (
            ApiError::unauthorized("credential expired").into_response(),
            is_ambient,
        );
    }
    if !via_proxy_principal_hdr {
        if let Err(e) = check_principal_header(req.headers(), &identity.principal) {
            return (e.into_response(), is_ambient);
        }
    }
    if identity.transport == AuthTransport::Cookie {
        if let Err(e) = check_cookie_csrf(
            req.method(),
            req.headers(),
            state.config.allow_remote,
            trusted_proxy,
        ) {
            return (e.into_response(), is_ambient);
        }
    }
    if let Err(e) = check_protocol_version(req.headers(), state.min_protocol_version) {
        return (e.into_response(), is_ambient);
    }

    let store_clone = state.store.clone();
    let scope_secret = Arc::clone(&state.scope_token_secret);
    let mut id_for_mu = identity.clone();
    let mut bound_for_mu = scoped_store;
    let pending_scope_hdr = if bound_for_mu.is_none() {
        header_scope_token
    } else {
        None
    };
    let headers_for_uid = req.headers().clone();
    match run_blocking(move || {
        if let Some(hdr_tok) = pending_scope_hdr {
            let bound = store_clone
                .clone()
                .with_signed_scope_token(&scope_secret, hdr_tok.as_str())
                .map_err(ApiError::from_scope_token_auth_error)?;
            let tok = bound.scope_token().ok_or_else(ApiError::internal)?;
            if tok.actor() != id_for_mu.principal.as_str() {
                return Err(ApiError::forbidden_reason("scope token actor mismatch"));
            }
            if let Some(ref pinned) = id_for_mu.pinned_store_uid {
                if !ct_eq(pinned.as_bytes(), tok.store_uid().as_bytes()) {
                    return Err(ApiError::forbidden_reason("store_uid mismatch"));
                }
            }
            id_for_mu.pinned_store_uid = Some(tok.store_uid().to_string());
            id_for_mu.scope = min_auth_scope(id_for_mu.scope, scope_token_auth_ceiling(tok));
            id_for_mu.expires_at_ms = Some(
                id_for_mu
                    .expires_at_ms
                    .map_or(tok.expires_at_ms(), |e| e.min(tok.expires_at_ms())),
            );
            append_viewer_acl_tag(&mut id_for_mu, scope_token_viewer_tag(tok));
            bound_for_mu = Some(bound);
        }
        let live_uid = store_clone
            .sync_meta()
            .map_err(|_| ApiError::internal())?
            .store_uid;
        check_store_uid_header(&headers_for_uid, &live_uid)?;
        if let Some(ref pinned) = id_for_mu.pinned_store_uid {
            if !ct_eq(pinned.as_bytes(), live_uid.as_bytes()) {
                return Err(ApiError::forbidden_reason("store_uid mismatch"));
            }
        }
        evaluate_store_member_access(store_clone.backend().as_ref(), &mut id_for_mu)?;
        if let Some(ref bound) = bound_for_mu {
            let tok = bound.scope_token().ok_or_else(ApiError::internal)?;
            id_for_mu.scope = min_auth_scope(id_for_mu.scope, scope_token_auth_ceiling(tok));
            if let Some(reason) =
                principal_node_revoked_reason(store_clone.backend().as_ref(), &id_for_mu.principal)?
            {
                return Err(ApiError::forbidden_reason(reason));
            }
        }
        Ok((id_for_mu, bound_for_mu))
    })
    .await
    {
        Ok((updated, bound)) => {
            identity = updated;
            scoped_store = bound;
        }
        Err(e) => return (e.into_response(), is_ambient),
    }

    let is_scope_bound = scoped_store.is_some();
    if is_scope_bound && !is_scope_bound_route_allowed(req.method(), req.uri().path()) {
        return (
            ApiError::forbidden_reason("route is unavailable with a scope token").into_response(),
            is_ambient,
        );
    }

    if let (true, Some(device_id), Some(dev_store)) = (
        identity.from_device_auth,
        identity.device_id.as_deref(),
        state.device_auth.as_ref(),
    ) {
        if let Some(login) =
            crate::tailscale::extract_trusted_tailscale_login(req.headers(), trusted_proxy)
        {
            dev_store.record_tailscale_login(device_id, login);
        }
    }

    let mut server_auth = state.server_auth.clone();
    if let Some(id_authz) = identity.read_authorizer.clone() {
        let combined = compose_read_authorizers(server_auth.read_authorizer().cloned(), id_authz);
        server_auth = server_auth.with_read_authorizer(combined);
    }
    let session = match StoreSessionAuth::for_principal(server_auth, identity.principal.as_str()) {
        Ok(s) => s,
        Err(_) => return (ApiError::forbidden().into_response(), is_ambient),
    };

    // Mint and validate loopback owner web cookies before running `POST /api/v1/invites`
    // so a cookie failure never leaves an orphaned committed invite row behind; revoke
    // the pre-minted device if the invite handler itself returns a non-success status.
    let preminted_invite_cookies = if from_loopback_auto_bearer
        && claimed_ts_cookies.is_none()
        && !is_scope_bound
        && *req.method() == Method::POST
        && (req.uri().path() == "/api/v1/invites"
            || (!state.config.base_path.is_empty()
                && req.uri().path().strip_prefix(&state.config.base_path)
                    == Some("/api/v1/invites")))
    {
        if let Some(dev_store) = state.device_auth.clone() {
            let peer_ip = req
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0.ip());
            let secure = should_set_device_cookie_secure(req.headers(), false, peer_ip);
            let owner_principal = identity.principal.as_str().to_string();
            let dev_for_mint = dev_store.clone();
            let bundle = match run_blocking(move || {
                dev_for_mint
                    .issue_loopback_web_cookies(&owner_principal, DeviceScope::Full)
                    .map_err(|_| ApiError::internal())
            })
            .await
            {
                Ok(bundle) => bundle,
                Err(e) => return (e.into_response(), is_ambient),
            };
            let dev_cookie = device_cookie_header(
                &bundle.device_token,
                bundle.device_expires_in,
                secure,
                false,
                &state.config.base_path,
            );
            let sess_cookie = session_cookie_header(
                &bundle.session_token,
                bundle.session_expires_in,
                secure,
                false,
                &state.config.base_path,
            );
            let (Ok(dev_hv), Ok(sess_hv)) =
                (HeaderValue::from_str(&dev_cookie), HeaderValue::from_str(&sess_cookie))
            else {
                let device_id = bundle.device_id;
                let _ = run_blocking(move || {
                    let _ = dev_store.revoke_device(&device_id);
                    Ok(())
                })
                .await;
                return (ApiError::internal().into_response(), is_ambient);
            };
            Some((dev_store, bundle.device_id, dev_hv, sess_hv))
        } else {
            None
        }
    } else {
        None
    };

    req.extensions_mut().insert(AuthContext {
        identity,
        session,
        scoped_store,
    });
    let mut resp = next.run(req).await;
    if let Some(bundle) =
        claimed_ts_cookies.filter(|_| !is_scope_bound && resp.status().is_success())
    {
        resp.headers_mut().insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        append_strict_web_cookies(resp.headers_mut(), &bundle, &state.config.base_path);
    } else if let Some((dev_store, device_id, dev_hv, sess_hv)) = preminted_invite_cookies {
        if resp.status().is_success() {
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            );
            resp.headers_mut().insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            resp.headers_mut().append(header::SET_COOKIE, dev_hv);
            resp.headers_mut().append(header::SET_COOKIE, sess_hv);
        } else {
            let _ = run_blocking(move || {
                let _ = dev_store.revoke_device(&device_id);
                Ok(())
            })
            .await;
        }
    }
    (resp, is_ambient)
}

fn match_allowed_cors_origin(raw: &str, allowed: &[String]) -> Option<String> {
    let norm = validate_cors_origin(raw).ok()?;
    if BUILTIN_MOBILE_CORS_ORIGINS.contains(&norm.as_str()) || allowed.iter().any(|o| o == &norm) {
        Some(norm)
    } else {
        None
    }
}

fn is_allowed_preflight_method(raw: &str) -> bool {
    let m = raw.trim();
    CORS_ALLOW_METHODS.split(',').any(|tok| tok.trim() == m)
}

fn are_allowed_preflight_headers(headers: &HeaderMap) -> bool {
    for hv in headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        let Ok(raw) = hv.to_str() else { return false };
        for item in raw.split(',') {
            let name = item.trim();
            if name.is_empty() {
                continue;
            }
            let ok = CORS_ALLOW_HEADERS
                .split(',')
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(name));
            if !ok {
                return false;
            }
        }
    }
    true
}

fn append_vary_token(headers: &mut HeaderMap, token: &str) {
    let existing = headers
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    match existing {
        None => {
            if let Ok(hv) = HeaderValue::from_str(token) {
                headers.insert(header::VARY, hv);
            }
        }
        Some(cur) => {
            if cur
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
            {
                return;
            }
            if let Ok(hv) = HeaderValue::from_str(&format!("{cur}, {token}")) {
                headers.insert(header::VARY, hv);
            }
        }
    }
}

/// Strict Bearer-only CORS and `OPTIONS` preflight middleware.
///
/// Never emits `Access-Control-Allow-Credentials: true` and withholds
/// `Access-Control-Allow-Origin` and `Access-Control-Expose-Headers` on
/// cookie-bearing requests, responses setting cookies, or responses marked with
/// [`AmbientAuthResponse`].
pub(crate) async fn cors_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let allowed_origin = parse_single_origin(req.headers())
        .ok()
        .flatten()
        .and_then(|raw| match_allowed_cors_origin(raw, &state.config.cors_origins));
    let is_preflight = req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    if is_preflight {
        let method_ok = req
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_allowed_preflight_method);
        let headers_ok = are_allowed_preflight_headers(req.headers());
        let Some(origin) = allowed_origin.filter(|_| method_ok && headers_ok) else {
            let mut resp = ApiError::forbidden_reason("forbidden CORS preflight").into_response();
            append_vary_token(resp.headers_mut(), "Origin");
            return resp;
        };
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let h = resp.headers_mut();
        if let Ok(hv) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
        }
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(CORS_ALLOW_METHODS),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(CORS_ALLOW_HEADERS),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static(CORS_MAX_AGE),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        append_vary_token(h, "Origin");
        append_vary_token(h, "Access-Control-Request-Method");
        append_vary_token(h, "Access-Control-Request-Headers");
        return resp;
    }

    let had_cookie = has_any_cookie(req.headers());
    let mut resp = next.run(req).await;
    append_vary_token(resp.headers_mut(), "Origin");
    let sets_cookie = resp.headers().contains_key(header::SET_COOKIE);
    let is_ambient = resp.extensions().get::<AmbientAuthResponse>().is_some();
    if !had_cookie && !sets_cookie && !is_ambient {
        if let Some(origin) = allowed_origin {
            if let Ok(hv) = HeaderValue::from_str(&origin) {
                resp.headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            }
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static(CORS_EXPOSE_HEADERS),
            );
        }
    }
    resp.headers_mut()
        .remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::STORE_META_NODE_ID;
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Node, Precondition, StoreSubscription,
        TableSchema,
    };
    use impromptu_store::MemoryBackend;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[derive(Clone)]
    enum NodeOverride {
        Err(&'static str),
        Unexpected,
        Tombstone(Vec<&'static str>),
    }

    struct AuthFaultBackend {
        inner: MemoryBackend,
        fault: Mutex<Option<(String, NodeOverride)>>,
    }

    impl AuthFaultBackend {
        fn new() -> Self {
            Self { inner: MemoryBackend::new(), fault: Mutex::new(None) }
        }
        fn set(&self, fault: Option<(&str, NodeOverride)>) {
            *self.fault.lock().unwrap() = fault.map(|(id, ov)| (id.to_string(), ov));
        }
    }

    impl StoreBackend for AuthFaultBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> { self.inner.ensure_table(s) }
        fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> { self.inner.commit(p, o) }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                if let Some((target, ov)) = self.fault.lock().unwrap().clone() {
                    if &target == id {
                        return match ov {
                            NodeOverride::Err(msg) => Err(msg.to_string()),
                            NodeOverride::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                            NodeOverride::Tombstone(tags) => Ok(StoreReadResult::Node(Some(Node {
                                id: id.clone(), owner: id.clone(), body: json!({}),
                                tags: tags.into_iter().map(str::to_string).collect(),
                                version: 2, updated_at: 1, deleted: true,
                            }))),
                        };
                    }
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(&self, s: &TableSpec, r: StoreRead) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(s, r)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription { self.inner.subscribe(h) }
        fn subscribe_all(&self) -> StoreSubscription { self.inner.subscribe_all() }
    }

    fn seed_owner(backend: &MemoryBackend, principal: &str) {
        backend.ensure_table_spec(&store_members_table_spec()).unwrap();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("role".into(), SqlVal::Text("owner".into())),
            ("status".into(), SqlVal::Text("active".into())),
        ]);
        let op = CommitOp::TablePut {
            table: "store_members".into(), pk: SqlVal::Text(principal.into()),
            values, actor: "store".into(), silent: false,
        };
        backend.commit(&[], &[op]).unwrap();
    }

    fn mk_id(p: &str, scope: AuthScope, ds: Option<DeviceScope>, mode: Option<TokenAccessMode>) -> AuthenticatedIdentity {
        let mut id = AuthenticatedIdentity::new(Principal::parse(p).unwrap(), scope, AuthTransport::Bearer);
        id.device_scope = ds;
        id.token_mode = mode;
        id
    }

    #[test]
    fn device_scope_never_widens_and_ro_mode_clamps_every_multi_user_branch() {
        use {AuthScope as A, DeviceScope as D};
        let ro = Some(TokenAccessMode::Ro);
        let empty = AuthFaultBackend::new();
        for (p, scope, ds, mode, want) in [
            ("human:alice", A::ReadOnly, Some(D::Full), None, A::ReadOnly),
            ("human:alice", A::Peer, Some(D::Full), None, A::Peer),
            ("human:alice", A::Owner, Some(D::ReadOnly), None, A::ReadOnly),
            ("human:alice", A::Owner, Some(D::Full), ro, A::ReadOnly),
            ("agent:team", A::Owner, None, ro, A::ReadOnly),
            ("agent:team", A::Owner, Some(D::ReadOnly), None, A::ReadOnly),
            ("agent:alice--w1", A::Peer, None, ro, A::ReadOnly),
        ] {
            let mut id = mk_id(p, scope, ds, mode);
            evaluate_store_member_access(&empty, &mut id).unwrap();
            assert_eq!(id.scope, want, "empty {p} {scope:?} {ds:?} {mode:?}");
        }
        let pop = AuthFaultBackend::new();
        seed_owner(&pop.inner, "human:alice");
        for (p, scope, ds, mode, want) in [
            ("human:alice", A::ReadOnly, Some(D::Full), None, A::ReadOnly),
            ("human:alice", A::Peer, Some(D::Full), None, A::Peer),
            ("human:alice", A::Owner, Some(D::Peer), None, A::Peer),
            ("human:alice", A::Owner, Some(D::Full), ro, A::ReadOnly),
            ("agent:team", A::ReadOnly, Some(D::Full), None, A::ReadOnly),
            ("agent:team", A::Owner, Some(D::Peer), ro, A::ReadOnly),
            ("agent:alice--w1", A::ReadOnly, Some(D::Peer), None, A::ReadOnly),
            ("agent:alice--w1", A::Peer, None, ro, A::ReadOnly),
            ("human:eve", A::Owner, Some(D::Full), ro, A::ReadOnly),
        ] {
            let mut id = mk_id(p, scope, ds, mode);
            evaluate_store_member_access(&pop, &mut id).unwrap();
            assert_eq!(id.scope, want, "populated {p} {scope:?} {ds:?} {mode:?}");
        }
    }

    #[test]
    fn sse_member_active_returns_sanitized_internal_and_honors_tombstones() {
        let fb = AuthFaultBackend::new();
        seed_owner(&fb.inner, "human:alice");
        let internal = Err(AuthError::Internal("internal server error".into()));
        let active = |p, s| is_store_member_active_for_identity(&fb, &mk_id(p, s, None, None));
        for (p, scope, target) in [
            ("human:alice", AuthScope::Owner, "human:alice"),
            ("agent:team", AuthScope::Peer, "agent:team"),
            ("agent:alice--w1", AuthScope::Peer, "agent:alice--w1"),
            ("agent:alice--w1", AuthScope::Peer, "human:alice"),
            ("human:eve", AuthScope::ReadOnly, "human:eve"),
        ] {
            for ov in [NodeOverride::Err("SECRET_SSE_DETAIL"), NodeOverride::Unexpected] {
                fb.set(Some((target, ov)));
                assert_eq!(active(p, scope), internal, "{p} via {target}");
            }
            fb.set(None);
            for tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
                let put = CommitOp::PutNode {
                    id: Some(target.into()), tags: vec![tag.into()], owner: target.into(), body: json!({}),
                };
                fb.inner.commit(&[], &[put]).unwrap();
                assert_eq!(active(p, scope), Ok(false), "{p} via {target} tag={tag}");
            }
            let del = CommitOp::DeleteNode { id: target.into(), actor: "store".into() };
            fb.inner.commit(&[], &[del]).unwrap();
        }
        fb.set(Some(("human:alice", NodeOverride::Tombstone(vec!["disabled", "rbac:denied"]))));
        assert_eq!(active("human:alice", AuthScope::Owner), Ok(true));
        assert_eq!(active("agent:alice--w1", AuthScope::Peer), Ok(true));
        for agent in ["agent:team", "agent:alice--w1"] {
            fb.set(Some((agent, NodeOverride::Tombstone(Vec::new()))));
            assert_eq!(active(agent, AuthScope::Peer), Ok(false), "tombstone {agent}");
        }
    }

    struct StubActiveAuth {
        active: Result<bool, AuthError>,
        accept_secret: Option<&'static str>,
        token: Option<CancellationToken>,
        calls: std::sync::atomic::AtomicUsize,
        token_calls: std::sync::atomic::AtomicUsize,
    }

    impl StubActiveAuth {
        fn with_opts(
            active: Result<bool, AuthError>,
            accept_secret: Option<&'static str>,
            token: Option<CancellationToken>,
        ) -> Arc<Self> {
            Arc::new(Self {
                active,
                accept_secret,
                token,
                calls: std::sync::atomic::AtomicUsize::new(0),
                token_calls: std::sync::atomic::AtomicUsize::new(0),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn token_calls(&self) -> usize {
            self.token_calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl AuthBackend for StubActiveAuth {
        fn instance_id(&self) -> &str { "inst_stub" }
        async fn authenticate(&self, cred: &AuthCredential) -> Result<AuthenticatedIdentity, AuthError> {
            if self.accept_secret == Some(cred.secret()) {
                let mut id = AuthenticatedIdentity::new(
                    Principal::parse("human:alice").unwrap(),
                    AuthScope::Owner,
                    cred.transport(),
                );
                // Invert the flag so tests verify ChainAuthBackend explicitly overwrites it.
                id.from_chain_secondary = cred.secret() == "pri-secret";
                return Ok(id);
            }
            Err(AuthError::InvalidCredential)
        }
        async fn is_active(&self, _: &AuthenticatedIdentity) -> Result<bool, AuthError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.active.clone()
        }
        fn revocation_token(&self, _: &AuthenticatedIdentity) -> Option<CancellationToken> {
            self.token_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.token.clone()
        }
    }

    #[tokio::test]
    async fn chain_auth_routes_strictly_by_provenance_without_fallback() {
        let pri_cred = AuthCredential::Bearer(Zeroizing::new("pri-secret".into()));
        let sec_cred = AuthCredential::SessionCookie(Zeroizing::new("sec-secret".into()));
        let all_results = [
            Ok(true),
            Ok(false),
            Err(AuthError::InvalidCredential),
            Err(AuthError::Internal("boom".into())),
            Err(AuthError::Revoked),
            Err(AuthError::Expired),
            Err(AuthError::Forbidden),
        ];

        // Primary-origin identities (default-constructed and primary-authenticated) never touch
        // secondary, including on Ok(false) and Err(InvalidCredential) or None revocation_token.
        for pri_res in &all_results {
            for sec_res in [Ok(true), Ok(false), Err(AuthError::Internal("sec".into()))] {
                let pri = StubActiveAuth::with_opts(pri_res.clone(), Some("pri-secret"), None);
                let sec = StubActiveAuth::with_opts(
                    sec_res.clone(),
                    Some("sec-secret"),
                    Some(CancellationToken::new()),
                );
                let chain = ChainAuthBackend::new(pri.clone(), sec.clone());
                let default_id = mk_id("human:alice", AuthScope::Owner, None, None);
                let authed_id = chain.authenticate(&pri_cred).await.unwrap();
                for id in [&default_id, &authed_id] {
                    assert_eq!(chain.is_active(id).await, *pri_res, "sec={sec_res:?}");
                    assert!(chain.revocation_token(id).is_none(), "pri={pri_res:?}");
                }
                assert_eq!(pri.calls(), 2, "pri={pri_res:?}");
                assert_eq!(pri.token_calls(), 2, "pri={pri_res:?}");
                assert_eq!(sec.calls(), 0, "pri={pri_res:?} sec={sec_res:?}");
                assert_eq!(sec.token_calls(), 0, "pri={pri_res:?} sec={sec_res:?}");
            }
        }

        // Secondary-authenticated identities never touch primary, even when primary returns
        // Ok(true), Err(Internal), or a CancellationToken.
        for pri_res in [Ok(true), Ok(false), Err(AuthError::Internal("pri boom".into()))] {
            for sec_res in &all_results {
                let pri_tok = CancellationToken::new();
                let sec_tok = CancellationToken::new();
                let pri = StubActiveAuth::with_opts(pri_res.clone(), None, Some(pri_tok.clone()));
                let sec = StubActiveAuth::with_opts(
                    sec_res.clone(),
                    Some("sec-secret"),
                    Some(sec_tok.clone()),
                );
                let chain = ChainAuthBackend::new(pri.clone(), sec.clone());
                let sec_id = chain.authenticate(&sec_cred).await.unwrap();
                assert_eq!(chain.is_active(&sec_id).await, *sec_res, "pri={pri_res:?}");
                let got_tok = chain.revocation_token(&sec_id).expect("secondary token");
                sec_tok.cancel();
                assert!(got_tok.is_cancelled(), "must return secondary token");
                assert!(!pri_tok.is_cancelled());
                assert_eq!(pri.calls(), 0, "pri={pri_res:?} sec={sec_res:?}");
                assert_eq!(pri.token_calls(), 0, "pri={pri_res:?} sec={sec_res:?}");
                assert_eq!(sec.calls(), 1, "pri={pri_res:?} sec={sec_res:?}");
                assert_eq!(sec.token_calls(), 1, "pri={pri_res:?} sec={sec_res:?}");
            }
        }

        // HmacTokenAuthBackend, DenyAllAuthBackend, DeviceAuthStore, and CompositeAuthBackend
        // primaries must neither block active OIDC sessions nor mask revoked OIDC sessions.
        let dir = tempfile::TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let hmac_secret = [0x77u8; 32];
        let hmac = Arc::new(HmacTokenAuthBackend::new(dev.instance_id(), hmac_secret, None));
        let primaries: [(&str, Arc<dyn AuthBackend>); 4] = [
            ("hmac", hmac),
            ("deny_all", Arc::new(DenyAllAuthBackend::new(dev.instance_id()))),
            ("device_auth", Arc::new(dev.clone())),
            (
                "composite",
                Arc::new(CompositeAuthBackend::new(
                    Arc::new(DigestTokenAuthBackend::new(dev.instance_id())),
                    Arc::new(dev.clone()),
                )),
            ),
        ];
        let cred = AuthCredential::SessionCookie(Zeroizing::new("oidc-cookie-tok".into()));
        for (label, primary) in primaries {
            let oidc = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
            let mut grant = TokenGrant::session_cookie(
                Principal::parse("human:alice").unwrap(),
                AuthScope::Owner,
            );
            grant.is_external_sso = true;
            grant.expires_at_ms = Some(epoch_now_ms() + 60_000);
            let sid = oidc.insert("oidc-cookie-tok", grant).unwrap();
            let chain = ChainAuthBackend::new(primary, oidc.clone());
            let oidc_id = chain.authenticate(&cred).await.unwrap();
            let oidc_tok = chain.revocation_token(&oidc_id).expect(label);
            assert_eq!(chain.is_active(&oidc_id).await, Ok(true), "{label} active");
            assert!(!oidc_tok.is_cancelled(), "{label} uncancelled");
            assert!(oidc.revoke_session(&sid));
            assert_eq!(chain.is_active(&oidc_id).await, Ok(false), "{label} revoked");
            assert!(oidc_tok.is_cancelled(), "{label} cancelled");
        }
    }

    #[tokio::test]
    async fn chain_auth_isolates_colliding_sess_1_and_digest_checks_principal_and_transport() {
        let dir = tempfile::TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        for wrap_composite in [false, true] {
            for sec_principal in ["human:bob", "human:alice"] {
                for revoke_secondary_first in [true, false] {
                    let ctx = format!(
                        "composite={wrap_composite} sec={sec_principal} sec_first={revoke_secondary_first}"
                    );
                    let pri_digest = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
                    let oidc = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
                    let pri_sid = pri_digest
                        .insert(
                            "pri-cookie-tok",
                            TokenGrant::session_cookie(
                                Principal::parse("human:alice").unwrap(),
                                AuthScope::Owner,
                            ),
                        )
                        .unwrap();
                    let mut sec_grant = TokenGrant::session_cookie(
                        Principal::parse(sec_principal).unwrap(),
                        AuthScope::Owner,
                    );
                    sec_grant.is_external_sso = true;
                    let sec_sid = oidc.insert("oidc-cookie-tok", sec_grant).unwrap();
                    assert_eq!(pri_sid, "sess_1");
                    assert_eq!(sec_sid, "sess_1");

                    let primary: Arc<dyn AuthBackend> = if wrap_composite {
                        Arc::new(CompositeAuthBackend::new(
                            pri_digest.clone(),
                            Arc::new(dev.clone()),
                        ))
                    } else {
                        pri_digest.clone()
                    };
                    let chain = ChainAuthBackend::new(primary, oidc.clone());
                    let pri_id = chain
                        .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                            "pri-cookie-tok".into(),
                        )))
                        .await
                        .unwrap();
                    let sec_id = chain
                        .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                            "oidc-cookie-tok".into(),
                        )))
                        .await
                        .unwrap();
                    let pri_cancel = chain.revocation_token(&pri_id).expect(&ctx);
                    let sec_cancel = chain.revocation_token(&sec_id).expect(&ctx);
                    assert_eq!(chain.is_active(&pri_id).await, Ok(true), "{ctx}");
                    assert_eq!(chain.is_active(&sec_id).await, Ok(true), "{ctx}");

                    if revoke_secondary_first {
                        assert!(oidc.revoke_session(&sec_sid));
                        assert_eq!(chain.is_active(&sec_id).await, Ok(false), "{ctx} sec");
                        assert!(sec_cancel.is_cancelled(), "{ctx} sec cancel");
                        assert_eq!(chain.is_active(&pri_id).await, Ok(true), "{ctx} pri");
                        assert!(!pri_cancel.is_cancelled(), "{ctx} pri cancel");
                    } else {
                        assert!(pri_digest.revoke_session(&pri_sid));
                        assert_eq!(chain.is_active(&pri_id).await, Ok(false), "{ctx} pri");
                        assert!(pri_cancel.is_cancelled(), "{ctx} pri cancel");
                        assert_eq!(chain.is_active(&sec_id).await, Ok(true), "{ctx} sec");
                        assert!(!sec_cancel.is_cancelled(), "{ctx} sec cancel");
                    }
                }
            }
        }

        // DigestTokenAuthBackend rejects mismatched principal or transport for the same session_id.
        let digest = DigestTokenAuthBackend::new("inst_match");
        let sid = digest
            .insert(
                "alice-bearer",
                TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
            )
            .unwrap();
        let ok_id = digest
            .authenticate(&AuthCredential::Bearer(Zeroizing::new("alice-bearer".into())))
            .await
            .unwrap();
        assert_eq!(ok_id.session_id.as_deref(), Some(sid.as_str()));
        assert_eq!(digest.is_active(&ok_id).await, Ok(true));
        assert!(digest.revocation_token(&ok_id).is_some());

        let mut wrong_principal = ok_id.clone();
        wrong_principal.principal = Principal::parse("human:bob").unwrap();
        assert_eq!(digest.is_active(&wrong_principal).await, Ok(false));
        assert!(digest.revocation_token(&wrong_principal).is_none());

        let mut wrong_transport = ok_id.clone();
        wrong_transport.transport = AuthTransport::Cookie;
        assert_eq!(digest.is_active(&wrong_transport).await, Ok(false));
        assert!(digest.revocation_token(&wrong_transport).is_none());
    }

    #[tokio::test]
    async fn digest_revoke_token_principal_and_active_principals_semantics() {
        use std::sync::atomic::{AtomicI64, Ordering};

        let now = Arc::new(AtomicI64::new(1_000));
        let now_c = Arc::clone(&now);
        let digest = DigestTokenAuthBackend::new("inst_rev")
            .with_clock(Arc::new(move || now_c.load(Ordering::SeqCst)));

        let mut alice_cookie =
            TokenGrant::session_cookie(Principal::parse("human:alice").unwrap(), AuthScope::Owner);
        alice_cookie.expires_at_ms = Some(5_000);
        digest.insert("shared-secret", alice_cookie).unwrap();

        let mut alice_bearer =
            TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner);
        alice_bearer.expires_at_ms = Some(5_000);
        digest.insert("shared-secret", alice_bearer).unwrap();

        let mut bob_cookie =
            TokenGrant::session_cookie(Principal::parse("human:bob").unwrap(), AuthScope::Peer);
        bob_cookie.expires_at_ms = Some(5_000);
        digest.insert("bob-cookie", bob_cookie).unwrap();

        let mut bob_agent =
            TokenGrant::bearer(Principal::parse("agent:bob--w1").unwrap(), AuthScope::Peer);
        bob_agent.expires_at_ms = Some(5_000);
        digest.insert("bob-agent", bob_agent).unwrap();

        let mut carol_exp =
            TokenGrant::bearer(Principal::parse("human:carol").unwrap(), AuthScope::Peer);
        carol_exp.expires_at_ms = Some(1_000);
        digest.insert("carol-exp", carol_exp).unwrap();

        let mut dave_rev =
            TokenGrant::bearer(Principal::parse("human:dave").unwrap(), AuthScope::Peer);
        dave_rev.expires_at_ms = Some(5_000);
        let dave_sid = digest.insert("dave-rev", dave_rev).unwrap();
        assert!(digest.revoke_session(&dave_sid));

        let mut eve_soon =
            TokenGrant::bearer(Principal::parse("human:eve").unwrap(), AuthScope::Peer);
        eve_soon.expires_at_ms = Some(2_000);
        digest.insert("eve-soon", eve_soon).unwrap();

        // Expired (including exact boundary now == exp) and already-revoked entries are omitted.
        assert_eq!(
            digest.active_principals(),
            HashSet::from([
                "human:alice".to_string(),
                "human:bob".to_string(),
                "agent:bob--w1".to_string(),
                "human:eve".to_string(),
            ])
        );
        assert_eq!(
            digest
                .authenticate(&AuthCredential::Bearer(Zeroizing::new("carol-exp".into())))
                .await
                .unwrap_err(),
            AuthError::Expired
        );

        // revoke_token rejects empty/control/missing and matches transport strictly.
        assert!(!digest.revoke_token(AuthTransport::Cookie, "  "));
        assert!(!digest.revoke_token(AuthTransport::Cookie, "bad\ntok"));
        assert!(!digest.revoke_token(AuthTransport::Cookie, "unknown"));
        assert!(!digest.revoke_token(AuthTransport::Bearer, "bob-cookie"));

        let ac_id = digest
            .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                "shared-secret".into(),
            )))
            .await
            .unwrap();
        let ab_id = digest
            .authenticate(&AuthCredential::Bearer(Zeroizing::new(
                "shared-secret".into(),
            )))
            .await
            .unwrap();
        let ac_cancel = digest.revocation_token(&ac_id).unwrap();
        let ab_cancel = digest.revocation_token(&ab_id).unwrap();
        assert!(digest.revoke_token(AuthTransport::Cookie, "shared-secret"));
        assert!(ac_cancel.is_cancelled());
        assert!(!ab_cancel.is_cancelled());
        assert_eq!(
            digest
                .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                    "shared-secret".into(),
                )))
                .await
                .unwrap_err(),
            AuthError::Revoked
        );
        assert_eq!(digest.is_active(&ab_id).await, Ok(true));

        // revoke_for_principal trims target, ignores blank, covers owned agent:<owner>--*, and
        // cancels both tokens while preserving unrelated principals.
        let bob_id = digest
            .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                "bob-cookie".into(),
            )))
            .await
            .unwrap();
        let agent_id = digest
            .authenticate(&AuthCredential::Bearer(Zeroizing::new("bob-agent".into())))
            .await
            .unwrap();
        let bob_cancel = digest.revocation_token(&bob_id).unwrap();
        let agent_cancel = digest.revocation_token(&agent_id).unwrap();
        assert_eq!(digest.revoke_for_principal("   "), 0);
        assert_eq!(digest.revoke_for_principal("  human:bob "), 2);
        assert_eq!(digest.revoke_for_principal("human:bob"), 0);
        assert!(bob_cancel.is_cancelled());
        assert!(agent_cancel.is_cancelled());
        assert_eq!(
            digest
                .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                    "bob-cookie".into(),
                )))
                .await
                .unwrap_err(),
            AuthError::Revoked
        );
        assert_eq!(
            digest
                .authenticate(&AuthCredential::Bearer(Zeroizing::new("bob-agent".into())))
                .await
                .unwrap_err(),
            AuthError::Revoked
        );

        now.store(2_000, Ordering::SeqCst);
        assert_eq!(
            digest.active_principals(),
            HashSet::from(["human:alice".to_string()])
        );
        // Revoked takes precedence over Expired, preserving existing semantics.
        now.store(10_000, Ordering::SeqCst);
        assert_eq!(
            digest
                .authenticate(&AuthCredential::SessionCookie(Zeroizing::new(
                    "bob-cookie".into(),
                )))
                .await
                .unwrap_err(),
            AuthError::Revoked
        );
        assert!(digest.active_principals().is_empty());
    }

    fn set_multi_user_meta(backend: &MemoryBackend) {
        let op = CommitOp::PutNode {
            id: Some(STORE_META_NODE_ID.into()),
            tags: Vec::new(),
            owner: "store".into(),
            body: json!({ "tenancy": "multi_user" }),
        };
        backend.commit(&[], &[op]).unwrap();
    }

    fn delete_member(backend: &MemoryBackend, principal: &str) {
        let op = CommitOp::TableDelete {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            actor: "store".into(),
            silent: false,
        };
        backend.commit(&[], &[op]).unwrap();
    }

    fn mk_sso_id(
        p: &str,
        scope: AuthScope,
        ds: Option<DeviceScope>,
        mode: Option<TokenAccessMode>,
    ) -> AuthenticatedIdentity {
        let mut id = mk_id(p, scope, ds, mode);
        id.is_external_sso = true;
        id
    }

    #[test]
    fn empty_roster_multi_user_rejects_external_sso_uniformly_and_tracks_transitions() {
        use {AuthScope as A, DeviceScope as D};
        let pop = MemoryBackend::new();
        seed_owner(&pop, "human:carol");
        let mut pop_unlisted = mk_sso_id("human:alice", A::Owner, Some(D::Full), None);
        let pop_err = evaluate_store_member_access(&pop, &mut pop_unlisted).unwrap_err();
        assert_eq!(pop_err.status, StatusCode::FORBIDDEN);
        assert_eq!(pop_err.code, ErrorCode::PermissionDenied);
        assert_eq!(pop_err.message, "principal is not an active store member");

        for ensure_empty in [false, true] {
            for (server_mu, meta_mu) in [(true, false), (false, true)] {
                let backend = MemoryBackend::new();
                if ensure_empty {
                    backend.ensure_table_spec(&store_members_table_spec()).unwrap();
                }
                if meta_mu {
                    set_multi_user_meta(&backend);
                }
                let ctx = format!("empty={ensure_empty} server_mu={server_mu} meta_mu={meta_mu}");

                for (p, scope, ds, mode) in [
                    ("human:alice", A::Owner, Some(D::Full), None),
                    ("human:alice", A::Owner, Some(D::Owner), None),
                    ("human:alice", A::Peer, Some(D::Peer), None),
                    ("human:alice", A::ReadOnly, Some(D::ReadOnly), None),
                    ("human:alice", A::Owner, Some(D::ReadOnly), None),
                    ("human:alice", A::Owner, Some(D::Full), Some(TokenAccessMode::Ro)),
                    ("human:alice", A::ReadOnly, None, Some(TokenAccessMode::Ro)),
                    ("agent:alice--w1", A::Peer, Some(D::Full), None),
                ] {
                    let mut id = mk_sso_id(p, scope, ds, mode);
                    let err = evaluate_store_member_access(&backend, &mut id)
                        .expect_err(&format!("{ctx} {p} {scope:?} {ds:?} {mode:?}"));
                    assert_eq!(
                        (err.status, err.code, err.message.as_str()),
                        (pop_err.status, pop_err.code, pop_err.message.as_str()),
                        "{ctx} {p} {scope:?} {ds:?} {mode:?}"
                    );
                    assert_eq!(id.viewer_acl_tag, None, "{ctx} {p}");
                    assert_eq!(
                        is_store_member_active_for_identity(&backend, &id),
                        Ok(false),
                        "{ctx} {p} active"
                    );
                }

                // Legacy human:owner and revoked principal nodes still fail closed first.
                let mut owner_sso = mk_sso_id("human:owner", A::Owner, Some(D::Full), None);
                let owner_err =
                    evaluate_store_member_access(&backend, &mut owner_sso).unwrap_err();
                assert_eq!(
                    (owner_err.status, owner_err.code, owner_err.message.as_str()),
                    (
                        StatusCode::FORBIDDEN,
                        ErrorCode::PermissionDenied,
                        "principal is not permitted",
                    ),
                    "{ctx} human:owner"
                );
                let mut owner_local = mk_id("human:owner", A::Owner, None, None);
                assert_eq!(
                    evaluate_store_member_access(&backend, &mut owner_local)
                        .unwrap_err()
                        .message,
                    "principal is not permitted",
                    "{ctx} local human:owner"
                );

                backend
                    .commit(
                        &[],
                        &[CommitOp::PutNode {
                            id: Some("human:revoked".into()),
                            tags: vec!["rbac:denied".into()],
                            owner: "human:revoked".into(),
                            body: json!({}),
                        }],
                    )
                    .unwrap();
                let mut rev_sso = mk_sso_id("human:revoked", A::Owner, Some(D::Full), None);
                let rev_err =
                    evaluate_store_member_access(&backend, &mut rev_sso).unwrap_err();
                assert_eq!(
                    (rev_err.status, rev_err.code, rev_err.message.as_str()),
                    (
                        StatusCode::FORBIDDEN,
                        ErrorCode::PermissionDenied,
                        "store member is revoked or suspended",
                    ),
                    "{ctx} revoked"
                );
            }
        }

        // Sole-member deletion on MultiUser invalidates SSO instead of falling back to Owner.
        for (server_mu, meta_mu) in [(true, false), (false, true)] {
            let backend = MemoryBackend::new();
            if meta_mu {
                set_multi_user_meta(&backend);
            }
            seed_owner(&backend, "human:alice");
            let mut active_id = mk_sso_id("human:alice", A::Owner, Some(D::Full), None);
            evaluate_store_member_access(&backend, &mut active_id).unwrap();
            assert_eq!(active_id.scope, A::Owner);
            assert_eq!(
                is_store_member_active_for_identity(&backend, &active_id),
                Ok(true)
            );

            delete_member(&backend, "human:alice");
            assert_eq!(store_members_is_populated(&backend), Ok(false));
            assert_eq!(
                is_store_member_active_for_identity(&backend, &active_id),
                Ok(false),
                "sole-member delete server_mu={server_mu} meta_mu={meta_mu}"
            );
            let mut fresh = mk_sso_id("human:alice", A::Owner, Some(D::Full), None);
            let err = evaluate_store_member_access(&backend, &mut fresh).unwrap_err();
            assert_eq!(
                (err.status, err.code, err.message.as_str()),
                (pop_err.status, pop_err.code, pop_err.message.as_str())
            );
        }

        // SingleUser SSO stays allowed with no mu:* tag, then fails closed on store:meta flip.
        for ensure_empty in [false, true] {
            let backend = MemoryBackend::new();
            if ensure_empty {
                backend.ensure_table_spec(&store_members_table_spec()).unwrap();
            }
            let mut su_sso = mk_sso_id("human:alice", A::Owner, Some(D::Full), None);
            // ADR 0001 Phase 1b: S = 0 rejects unlisted external SSO unconditionally.
            assert_eq!(is_store_member_active_for_identity(&backend, &su_sso), Ok(false));
            set_multi_user_meta(&backend);
            assert_eq!(is_store_member_active_for_identity(&backend, &su_sso), Ok(false));
            let err = evaluate_store_member_access(&backend, &mut su_sso).unwrap_err();
            assert_eq!(
                (err.status, err.code, err.message.as_str()),
                (pop_err.status, pop_err.code, pop_err.message.as_str())
            );
        }
    }

    #[test]
    fn empty_roster_multi_user_tags_non_sso_viewer_acl_and_separates_digests() {
        use crate::etag::compute_viewer_tag;
        use std::collections::BTreeSet;
        use {AuthScope as A, DeviceScope as D};

        let su = MemoryBackend::new();
        let pop = MemoryBackend::new();
        seed_owner(&pop, "human:alice");

        for ensure_empty in [false, true] {
            for (server_mu, meta_mu) in [(true, false), (false, true)] {
                let empty = MemoryBackend::new();
                if ensure_empty {
                    empty.ensure_table_spec(&store_members_table_spec()).unwrap();
                }
                if meta_mu {
                    set_multi_user_meta(&empty);
                }
                let ctx = format!("empty={ensure_empty} server_mu={server_mu} meta_mu={meta_mu}");

                for (p, scope, ds, mode, want_empty_scope, want_empty_tag, want_pop_tag) in [
                    (
                        "human:alice",
                        A::Owner,
                        Some(D::Full),
                        None,
                        A::Owner,
                        "mu:unseeded:Owner",
                        "mu:owner:active:Owner",
                    ),
                    (
                        "human:alice",
                        A::Owner,
                        Some(D::Full),
                        Some(TokenAccessMode::Ro),
                        A::ReadOnly,
                        "mu:unseeded:ReadOnly",
                        "mu:owner:active:ReadOnly",
                    ),
                    (
                        "agent:team",
                        A::Owner,
                        None,
                        None,
                        A::Peer,
                        "mu:unseeded:Peer",
                        "mu:team-agent:Peer",
                    ),
                    (
                        "agent:team",
                        A::Peer,
                        None,
                        None,
                        A::Peer,
                        "mu:unseeded:Peer",
                        "mu:team-agent:Peer",
                    ),
                    (
                        "human:eve",
                        A::Owner,
                        None,
                        None,
                        A::Owner,
                        "mu:unseeded:Owner",
                        "mu:guest:unlisted:ReadOnly",
                    ),
                    (
                        "human:eve",
                        A::ReadOnly,
                        None,
                        None,
                        A::ReadOnly,
                        "mu:unseeded:ReadOnly",
                        "mu:guest:unlisted:ReadOnly",
                    ),
                ] {
                    for prev in [None, Some("prev")] {
                        let expected = |suffix: &str| match prev {
                            Some(pfx) => format!("{pfx}|{suffix}"),
                            None => suffix.to_string(),
                        };

                        let mut su_id = mk_id(p, scope, ds, mode);
                        su_id.viewer_acl_tag = prev.map(str::to_string);
                        evaluate_store_member_access(&su, &mut su_id).unwrap();

                        let mut empty_id = mk_id(p, scope, ds, mode);
                        empty_id.viewer_acl_tag = prev.map(str::to_string);
                        evaluate_store_member_access(&empty, &mut empty_id).unwrap();
                        assert_eq!(empty_id.scope, want_empty_scope, "{ctx} empty {p}");
                        assert_eq!(
                            empty_id.viewer_acl_tag.as_deref(),
                            Some(expected(want_empty_tag).as_str()),
                            "{ctx} empty tag {p} prev={prev:?}"
                        );

                        let mut pop_id = mk_id(p, scope, ds, mode);
                        pop_id.viewer_acl_tag = prev.map(str::to_string);
                        evaluate_store_member_access(&pop, &mut pop_id).unwrap();
                        assert_eq!(
                            pop_id.viewer_acl_tag.as_deref(),
                            Some(expected(want_pop_tag).as_str()),
                            "{ctx} pop tag {p} prev={prev:?}"
                        );

                        let digests = BTreeSet::from([
                            compute_viewer_tag(&su_id),
                            compute_viewer_tag(&empty_id),
                            compute_viewer_tag(&pop_id),
                        ]);
                        assert_eq!(compute_viewer_tag(&su_id), compute_viewer_tag(&empty_id));
                        assert_eq!(digests.len(), 2, "{ctx} distinct digests {p} prev={prev:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn populated_multi_user_rejects_external_sso_unprefixed_agent_only() {
        use {AuthScope as A, DeviceScope as D};
        let pop = MemoryBackend::new();
        seed_owner(&pop, "human:carol");

        for server_mu in [false, true] {
            for (scope, ds, mode, want_scope, want_tag) in [
                (A::Owner, None, None, A::Peer, "mu:team-agent:Peer"),
                (A::Peer, Some(D::Peer), None, A::Peer, "mu:team-agent:Peer"),
                (A::Owner, Some(D::Full), None, A::Peer, "mu:team-agent:Peer"),
                (A::ReadOnly, Some(D::ReadOnly), None, A::ReadOnly, "mu:team-agent:ReadOnly"),
                (
                    A::Peer,
                    Some(D::Peer),
                    Some(TokenAccessMode::Ro),
                    A::ReadOnly,
                    "mu:team-agent:ReadOnly",
                ),
            ] {
                let ctx = format!("server_mu={server_mu} {scope:?} {ds:?} {mode:?}");
                let mut sso = mk_sso_id("agent:team", scope, ds, mode);
                let err = evaluate_store_member_access(&pop, &mut sso)
                    .expect_err(&format!("{ctx} sso"));
                assert_eq!(
                    (err.status, err.code, err.message.as_str()),
                    (
                        StatusCode::FORBIDDEN,
                        ErrorCode::PermissionDenied,
                        "principal is not an active store member",
                    ),
                    "{ctx} sso"
                );
                assert_eq!(sso.viewer_acl_tag, None, "{ctx} sso tag");
                assert_eq!(
                    is_store_member_active_for_identity(&pop, &sso),
                    Ok(false),
                    "{ctx} sso active"
                );

                let mut non_sso = mk_id("agent:team", scope, ds, mode);
                evaluate_store_member_access(&pop, &mut non_sso).unwrap();
                assert_eq!(non_sso.scope, want_scope, "{ctx} non-sso scope");
                assert_eq!(non_sso.viewer_acl_tag.as_deref(), Some(want_tag), "{ctx} non-sso tag");
                assert_eq!(
                    is_store_member_active_for_identity(&pop, &non_sso),
                    Ok(true),
                    "{ctx} non-sso active"
                );
            }
        }
    }

    #[tokio::test]
    async fn ambient_provenance_skips_auth_backend_and_backend_sso_stays_polled() {
        use crate::scoped_tokens::{ScopedTokenConfig, ScopedTokenStore};
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let stub = StubActiveAuth::with_opts(
            Err(AuthError::Internal("secret-stub-err".into())),
            None,
            Some(cancelled.clone()),
        );
        let stub_dyn: &dyn AuthBackend = stub.as_ref();
        let deny = DenyAllAuthBackend::new("inst_amb");
        let digest = Arc::new(DigestTokenAuthBackend::new("inst_amb"));

        // Proxy-header ambient identity sets from_ambient_auth = true and skips AuthBackend.
        let mut headers = HeaderMap::new();
        headers.insert("x-auth-request-email", HeaderValue::from_static("alice@example.com"));
        let proxy_cfg = ProxyAuthConfig {
            enabled: true,
            header: "x-auth-request-email".into(),
            allowed_domains: vec!["example.com".into()],
            default_scope: DeviceScope::Owner,
        };
        let mut proxy_id = authenticate_proxy_header(&headers, &proxy_cfg).unwrap();
        assert!(proxy_id.from_ambient_auth);
        assert!(proxy_id.is_external_sso);
        assert!(!proxy_id.from_scope_token_only);
        assert!(!proxy_id.has_auth_backend_session());
        assert_eq!(check_auth_backend_active(stub_dyn, &proxy_id, 1_000).await, Ok(true));
        assert_eq!(check_auth_backend_active(&deny, &proxy_id, 1_000).await, Ok(true));
        assert_eq!(check_auth_backend_active(digest.as_ref(), &proxy_id, 1_000).await, Ok(true));
        assert!(identity_revocation_token(stub_dyn, &proxy_id).is_none());
        proxy_id.expires_at_ms = Some(1_000);
        assert_eq!(check_auth_backend_active(stub_dyn, &proxy_id, 999).await, Ok(true));
        assert_eq!(check_auth_backend_active(stub_dyn, &proxy_id, 1_000).await, Ok(false));
        assert_eq!(check_auth_backend_active(stub_dyn, &proxy_id, 1_001).await, Ok(false));
        assert_eq!((stub.calls(), stub.token_calls()), (0, 0));

        // Scope-token-only identity also skips AuthBackend and checks expiry.
        let mut scope_only = mk_id("human:alice", AuthScope::Peer, None, None);
        scope_only.from_scope_token_only = true;
        scope_only.expires_at_ms = Some(500);
        assert!(!scope_only.from_ambient_auth);
        assert!(!scope_only.has_auth_backend_session());
        assert_eq!(check_auth_backend_active(stub_dyn, &scope_only, 499).await, Ok(true));
        assert_eq!(check_auth_backend_active(stub_dyn, &scope_only, 500).await, Ok(false));
        assert!(identity_revocation_token(stub_dyn, &scope_only).is_none());
        assert_eq!((stub.calls(), stub.token_calls()), (0, 0));

        // Backend-backed identity forwards directly without short-circuiting on now_ms expiry.
        let mut expired_backend = mk_sso_id("human:alice", AuthScope::Owner, None, None);
        expired_backend.expires_at_ms = Some(1);
        assert!(!expired_backend.from_ambient_auth);
        assert!(expired_backend.has_auth_backend_session());
        assert_eq!(
            check_auth_backend_active(stub_dyn, &expired_backend, 9_999).await,
            Err(AuthError::Internal("secret-stub-err".into()))
        );
        assert!(identity_revocation_token(stub_dyn, &expired_backend).unwrap().is_cancelled());
        assert_eq!((stub.calls(), stub.token_calls()), (1, 1));

        // DigestTokenAuthBackend (primary) and OIDC (ChainAuthBackend secondary, is_external_sso).
        let now = epoch_now_ms();
        let pri_sid = digest
            .insert(
                "pri-tok",
                TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
            )
            .unwrap();
        let pri_id = digest
            .authenticate(&AuthCredential::Bearer(Zeroizing::new("pri-tok".into())))
            .await
            .unwrap();
        assert!(!pri_id.from_ambient_auth && pri_id.has_auth_backend_session());
        let pri_tok = identity_revocation_token(digest.as_ref(), &pri_id).unwrap();
        assert_eq!(check_auth_backend_active(digest.as_ref(), &pri_id, now).await, Ok(true));
        assert!(digest.revoke_session(&pri_sid));
        assert!(pri_tok.is_cancelled());
        assert_eq!(check_auth_backend_active(digest.as_ref(), &pri_id, now).await, Ok(false));

        let oidc = Arc::new(DigestTokenAuthBackend::new("inst_amb"));
        let mut oidc_grant =
            TokenGrant::session_cookie(Principal::parse("human:alice").unwrap(), AuthScope::Owner);
        oidc_grant.is_external_sso = true;
        let oidc_sid = oidc.insert("oidc-tok", oidc_grant).unwrap();
        let chain = ChainAuthBackend::new(Arc::new(deny), oidc.clone());
        let oidc_id = chain
            .authenticate(&AuthCredential::SessionCookie(Zeroizing::new("oidc-tok".into())))
            .await
            .unwrap();
        assert!(oidc_id.is_external_sso && oidc_id.from_chain_secondary);
        assert!(!oidc_id.from_ambient_auth && oidc_id.has_auth_backend_session());
        let oidc_tok = identity_revocation_token(&chain, &oidc_id).unwrap();
        assert_eq!(check_auth_backend_active(&chain, &oidc_id, now).await, Ok(true));
        assert!(oidc.revoke_session(&oidc_sid));
        assert!(oidc_tok.is_cancelled());
        assert_eq!(check_auth_backend_active(&chain, &oidc_id, now).await, Ok(false));

        // SSO-minted DeviceAuthStore bearer and Tailscale-style web cookies.
        let dir = tempfile::TempDir::new().unwrap();
        let dev = Arc::new(DeviceAuthStore::open(dir.path()).unwrap());
        let comp = CompositeAuthBackend::new(
            Arc::new(DenyAllAuthBackend::new(dev.instance_id())),
            Arc::clone(&dev),
        );
        let pair = dev
            .issue_direct_sso_device_tokens(
                "human:alice",
                DeviceScope::Owner,
                Some("phone"),
                None,
                None,
                dev.instance_id(),
            )
            .unwrap();
        let dev_id = comp
            .authenticate(&AuthCredential::Bearer(Zeroizing::new(pair.access_token)))
            .await
            .unwrap();
        assert!(dev_id.is_external_sso && dev_id.from_device_auth);
        assert!(!dev_id.from_ambient_auth && dev_id.has_auth_backend_session());
        let dev_tok = identity_revocation_token(&comp, &dev_id).unwrap();
        assert_eq!(check_auth_backend_active(&comp, &dev_id, now).await, Ok(true));
        dev.revoke_device(&pair.device_id).unwrap();
        assert!(dev_tok.is_cancelled());
        assert_eq!(check_auth_backend_active(&comp, &dev_id, now).await, Ok(false));

        let bundle = dev
            .issue_direct_web_cookies(
                "human:alice",
                DeviceScope::Owner,
                Some("ts-web"),
                None,
                Some("alice@example.com".into()),
            )
            .unwrap();
        let web_sess = comp
            .authenticate(&AuthCredential::SessionCookie(bundle.session_token.clone()))
            .await
            .unwrap();
        let web_dev = comp
            .authenticate(&AuthCredential::DeviceCookie(bundle.device_token.clone()))
            .await
            .unwrap();
        for wid in [&web_sess, &web_dev] {
            assert!(wid.from_device_auth && !wid.from_ambient_auth && wid.has_auth_backend_session());
            assert_eq!(check_auth_backend_active(&comp, wid, now).await, Ok(true));
        }
        let web_tok = identity_revocation_token(&comp, &web_dev).unwrap();
        dev.revoke_device(&bundle.device_id).unwrap();
        assert!(web_tok.is_cancelled());
        assert_eq!(check_auth_backend_active(&comp, &web_sess, now).await, Ok(false));
        assert_eq!(check_auth_backend_active(&comp, &web_dev, now).await, Ok(false));

        // ScopedTokenStore identity stays backend-backed.
        let scoped = Arc::new(
            ScopedTokenStore::in_memory(
                "inst_amb",
                "0123456789abcdef0123456789abcdef",
                ScopedTokenConfig::default(),
            )
            .unwrap(),
        );
        let issued = scoped
            .issue_member_tokens("human:alice", "member", TokenAccessMode::Rw, None)
            .unwrap();
        let sc_chain = ScopedChainAuthBackend::new(
            Arc::clone(&scoped),
            Arc::new(DenyAllAuthBackend::new("inst_amb")),
        );
        let sc_id = sc_chain
            .authenticate(&AuthCredential::Bearer(Zeroizing::new(issued.access_token)))
            .await
            .unwrap();
        assert!(sc_id.is_scoped_token && !sc_id.from_ambient_auth && sc_id.has_auth_backend_session());
        let sc_tok = identity_revocation_token(&sc_chain, &sc_id).unwrap();
        assert_eq!(check_auth_backend_active(&sc_chain, &sc_id, now).await, Ok(true));
        scoped.revoke_member("human:alice").unwrap();
        assert!(sc_tok.is_cancelled());
        assert_eq!(check_auth_backend_active(&sc_chain, &sc_id, now).await, Ok(false));

        // is_store_member_active_async: check_node_rev toggle in SingleUser + fail-closed errors.
        let fb = Arc::new(AuthFaultBackend::new());
        let fb_dyn: Arc<dyn StoreBackend> = fb.clone();
        let peer = mk_id("human:peer", AuthScope::Peer, None, None);
        fb.inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:peer".into()),
                    tags: vec!["disabled".into()],
                    owner: "human:peer".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        // Revocation runs uniformly for all N regardless of `check_node_rev` or `multi_user`.
        assert!(!is_store_member_active_async(&fb_dyn, &peer, false).await);
        assert!(!is_store_member_active_async(&fb_dyn, &peer, true).await);
        assert!(!is_store_member_active_async(&fb_dyn, &peer, false).await);
        fb.set(Some(("human:peer", NodeOverride::Err("boom"))));
        assert!(!is_store_member_active_async(&fb_dyn, &peer, false).await);
        assert!(!is_store_member_active_async(&fb_dyn, &peer, true).await);
        assert!(!is_store_member_active_async(&fb_dyn, &peer, false).await);
    }

    #[tokio::test]
    async fn handle_audit_export_ambient_expiry_and_unscoped_guard() {
        use crate::config::{ServerRole, StoreHttpConfig};
        use crate::invites::InviteStore;
        use crate::relay::RelayHub;
        use crate::scoped_tokens::{ScopedTokenConfig, ScopedTokenStore};
        use crate::sse::SseHub;
        use crate::traces::TraceHub;
        use axum::extract::{Extension, Query};
        use impromptu_store::StoreServerAuth;
        use std::sync::atomic::AtomicU16;

        let backend = Arc::new(MemoryBackend::new());
        seed_owner(&backend, "human:alice");
        let store = Store::from_backend(backend.clone());
        let uid = store.sync_meta().unwrap().store_uid;
        let config = StoreHttpConfig::default();
        let stub = StubActiveAuth::with_opts(
            Err(AuthError::Internal("should-not-poll".into())),
            None,
            None,
        );
        let state = AppState {
            store: store.clone(),
            server_auth: StoreServerAuth::default(),
            auth_backend: stub.clone(),
            device_auth: None,
            scoped_tokens: ScopedTokenStore::in_memory("inst_ae", &uid, ScopedTokenConfig::default())
                .unwrap(),
            invites: InviteStore::in_memory(&uid).unwrap(),
            tailscale_bin: None,
            bound_port: Arc::new(AtomicU16::new(0)),
            op_renew_handler: None,
            exchange_secret: [0x11u8; 32],
            scope_token_secret: Arc::new(Zeroizing::new([0x22u8; 32])),
            role: ServerRole::store(),
            display_name: None,
            server_version: "test".into(),
            min_protocol_version: 1,
            extra_capabilities: Arc::new(Vec::new()),
            boot_id: "boot_test".into(),
            rev_epoch: "rev_test".into(),
            rev_state_dir: None,
            sse_hub: Arc::new(SseHub::new(16, 16)),
            trace_hub: Arc::new(TraceHub::new(&config.traces)),
            relay_hub: Arc::new(RelayHub::new()),
            push: None,
            oidc: None,
            loopback_auto_bearer: false,
            shutdown: CancellationToken::new(),
            config: Arc::new(config),
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-auth-request-email", HeaderValue::from_static("alice@example.com"));
        let proxy_cfg = ProxyAuthConfig {
            enabled: true,
            header: "x-auth-request-email".into(),
            allowed_domains: vec!["example.com".into()],
            default_scope: DeviceScope::Owner,
        };
        let mut id = authenticate_proxy_header(&headers, &proxy_cfg).unwrap();
        let session =
            StoreSessionAuth::for_principal(state.server_auth.clone(), "human:alice").unwrap();

        // Active ambient owner succeeds with 0 is_active calls.
        let ok = crate::audit_export::handle_audit_export(
            State(state.clone()),
            Extension(AuthContext {
                identity: id.clone(),
                session: session.clone(),
                scoped_store: None,
            }),
            Query(Vec::new()),
            HeaderMap::new(),
        )
        .await
        .expect("active ambient owner audit export");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(stub.calls(), 0);

        // Scope-bound ambient owner is rejected by require_unscoped with 403 and 0 is_active calls.
        let scoped_err = crate::audit_export::handle_audit_export(
            State(state.clone()),
            Extension(AuthContext {
                identity: id.clone(),
                session: session.clone(),
                scoped_store: Some(store),
            }),
            Query(Vec::new()),
            HeaderMap::new(),
        )
        .await
        .expect_err("scoped ambient owner rejected");
        assert_eq!(scoped_err.status, StatusCode::FORBIDDEN);
        assert_eq!(scoped_err.message, "route is unavailable with a scope token");
        assert_eq!(stub.calls(), 0);

        // Expired ambient owner gets 403 with 0 is_active calls.
        id.expires_at_ms = Some(backend.now_ms());
        let exp_err = crate::audit_export::handle_audit_export(
            State(state),
            Extension(AuthContext {
                identity: id,
                session,
                scoped_store: None,
            }),
            Query(Vec::new()),
            HeaderMap::new(),
        )
        .await
        .expect_err("expired ambient owner rejected");
        assert_eq!(exp_err.status, StatusCode::FORBIDDEN);
        assert_eq!(stub.calls(), 0);
    }

    #[test]
    fn phase1a_uniform_device_scope_revocation_and_auto_bearer_guards() {
        use impromptu_core::state::canonical_store_members_table_spec;
        use std::collections::BTreeMap;
        use std::net::{IpAddr, Ipv4Addr};

        let upsert_member = |be: &MemoryBackend, p: &str, role: &str, status: &str| {
            be.ensure_table_spec(&canonical_store_members_table_spec()).unwrap();
            be.commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
        };

        // 1. Uniform device_scope, token_mode, and revocation clamping for both N = 0 and N = 1.
        for seed_n1 in [false, true] {
            let be = MemoryBackend::new();
            if seed_n1 {
                upsert_member(&be, "human:owner", "owner", "active");
            }
            for (ds, mode, want) in [
                (Some(DeviceScope::Full), None, AuthScope::Owner),
                (Some(DeviceScope::Peer), None, AuthScope::Peer),
                (Some(DeviceScope::ReadOnly), None, AuthScope::ReadOnly),
                (Some(DeviceScope::Full), Some(TokenAccessMode::Ro), AuthScope::ReadOnly),
            ] {
                let mut id = AuthenticatedIdentity::new(
                    Principal::parse("human:owner").unwrap(),
                    AuthScope::Owner,
                    AuthTransport::Bearer,
                );
                id.device_scope = ds;
                id.token_mode = mode;
                if seed_n1 {
                    evaluate_store_member_access(&be, &mut id).unwrap();
                    assert_eq!(id.scope, want, "seed_n1={seed_n1} ds={ds:?} mode={mode:?}");
                } else {
                    let err = evaluate_store_member_access(&be, &mut id).unwrap_err();
                    assert_eq!(err.status, StatusCode::FORBIDDEN, "unrostered human:owner at S=0");
                }
            }
            be.commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:owner".into()),
                    tags: vec!["disabled".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
            let mut revoked = AuthenticatedIdentity::new(
                Principal::parse("human:owner").unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            let err = evaluate_store_member_access(&be, &mut revoked).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "seed_n1={seed_n1}");
        }

        // 2. Case-insensitive / trimmed legacy `mode:multi-user` tag detection for migration.
        assert!(impromptu_core::state::has_legacy_shared_store_meta(
            &serde_json::json!({}),
            &[" Mode:Multi-User ".to_string()],
        ));

        // 3. resolve_loopback_auto_bearer_owner edge and roster guards.
        let be = MemoryBackend::new();
        let good_req = LoopbackAutoBearerRequest {
            peer_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            host: Some("127.0.0.1"),
            is_forwarded: false,
            is_funnel: false,
            allow_remote: false,
            has_external_auth: false,
        };
        assert_eq!(resolve_loopback_auto_bearer_owner(&be, good_req).unwrap(), None); // S = 0

        for (role, status) in [
            ("member", "active"),
            ("admin", "active"),
            ("owner", "suspended"),
            ("owner", "disabled"),
            ("owner", "revoked"),
        ] {
            upsert_member(&be, "human:owner", role, status);
            assert_eq!(
                resolve_loopback_auto_bearer_owner(&be, good_req).unwrap(),
                None,
                "{role}/{status}"
            );
        }
        upsert_member(&be, "human:owner", "owner", "active");
        assert_eq!(
            resolve_loopback_auto_bearer_owner(&be, good_req).unwrap(),
            Some(Principal::parse("human:owner").unwrap())
        );
        for bad in [
            LoopbackAutoBearerRequest { peer_ip: None, ..good_req },
            LoopbackAutoBearerRequest {
                peer_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
                ..good_req
            },
            LoopbackAutoBearerRequest { host: None, ..good_req },
            LoopbackAutoBearerRequest { host: Some("example.com"), ..good_req },
            LoopbackAutoBearerRequest { is_forwarded: true, ..good_req },
            LoopbackAutoBearerRequest { is_funnel: true, ..good_req },
            LoopbackAutoBearerRequest { allow_remote: true, ..good_req },
            LoopbackAutoBearerRequest { has_external_auth: true, ..good_req },
        ] {
            assert_eq!(resolve_loopback_auto_bearer_owner(&be, bad).unwrap(), None, "{bad:?}");
        }
        upsert_member(&be, "human:bob", "member", "active");
        assert_eq!(resolve_loopback_auto_bearer_owner(&be, good_req).unwrap(), None); // S = 2
    }

    #[test]
    fn s0_empty_roster_fails_closed_and_solo_only_revokes_on_s1_to_s2() {
        for create_empty_table in [false, true] {
            let be = MemoryBackend::new();
            if create_empty_table {
                be.ensure_table_spec(&impromptu_core::state::canonical_store_members_table_spec())
                    .unwrap();
            }

            // Unrostered human:owner is denied 403 at S = 0 (no ambient fallback).
            let mut def_owner = AuthenticatedIdentity::new(
                Principal::parse(DEFAULT_HUMAN_PRINCIPAL).unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            let err = evaluate_store_member_access(&be, &mut def_owner).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "empty={create_empty_table}");
            assert_eq!(err.message, PRINCIPAL_NOT_PERMITTED_REASON);

            // External SSO human is denied 403 at S = 0.
            let mut sso = AuthenticatedIdentity::new(
                Principal::parse("human:alice").unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            sso.is_external_sso = true;
            let err = evaluate_store_member_access(&be, &mut sso).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "empty={create_empty_table}");
            assert_eq!(err.message, NOT_ACTIVE_MEMBER_REASON);

            // solo_only ephemeral grant is denied 401 at S = 0.
            let mut solo_alice = AuthenticatedIdentity::new(
                Principal::parse("human:alice").unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            solo_alice.solo_only = true;
            let err = evaluate_store_member_access(&be, &mut solo_alice).unwrap_err();
            assert_eq!(err.status, StatusCode::UNAUTHORIZED, "empty={create_empty_table}");

            // Agent token at S = 0 is clamped to <= Peer.
            let mut agent = AuthenticatedIdentity::new(
                Principal::parse("agent:lead").unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            evaluate_store_member_access(&be, &mut agent).unwrap();
            assert_eq!(agent.scope, AuthScope::Peer, "empty={create_empty_table}");
        }

        // Live S = 1 -> 2 revocation for solo_only grants (allow_unauthenticated auto-bearer).
        let be = MemoryBackend::new();
        impromptu_store::seed_store_owner(&be, DEFAULT_HUMAN_PRINCIPAL).unwrap();
        let mut solo_s1 = AuthenticatedIdentity::new(
            Principal::parse(DEFAULT_HUMAN_PRINCIPAL).unwrap(),
            AuthScope::Owner,
            AuthTransport::Bearer,
        );
        solo_s1.solo_only = true;
        evaluate_store_member_access(&be, &mut solo_s1).unwrap();
        assert_eq!(solo_s1.scope, AuthScope::Owner);

        impromptu_store::seed_store_owner(&be, "human:bob").unwrap();
        let mut solo_s2 = AuthenticatedIdentity::new(
            Principal::parse(DEFAULT_HUMAN_PRINCIPAL).unwrap(),
            AuthScope::Owner,
            AuthTransport::Bearer,
        );
        solo_s2.solo_only = true;
        let err = evaluate_store_member_access(&be, &mut solo_s2).unwrap_err();
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    }
}
