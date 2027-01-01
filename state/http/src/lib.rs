//! Domain-free, versioned HTTP/SSE server and outbound client for
//! [`impromptu_store`].
//!
//! Exposes [`StoreHttpServer`], outbound-only [`HttpStoreBackend`], pluggable
//! [`AuthBackend`], persistent [`DeviceAuthStore`] pairing & rotating tokens,
//! opt-in Tailscale remote-access probing, typed [`Principal`] (`human:*` vs
//! `agent:*`), 6-part viewer-scoped weak `ETag`s, and the bounded
//! [`SseEventRing`] fanout buffer with zero SQLite, UI, or domain-pack
//! dependencies.

mod audit_export;
mod auth;
mod auth_exchange;
mod client;
mod client_sse;
mod config;
mod device_auth;
mod device_auth_handlers;
mod etag;
mod handlers;
mod invites;
mod leases_blobs;
mod local_io;
mod oidc;
mod push;
mod query_sync;
mod relay;
mod rev_index;
mod scoped_tokens;
mod scopes;
mod server;
mod sse;
mod tailscale;
mod traces;

/// Embedded `plugin.toml` manifest for `state/http`.
pub const PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub use audit_export::{
    AuditChannelAclRecord, AuditExportBundle, AuditMemberRecord, AuditTaskLeaseRecord,
    DEFAULT_AUDIT_EXPORT_LIMIT, MAX_AUDIT_EXPORT_LIMIT,
};
pub use auth::{
    digest_bearer_token, ensure_auth_dir_and_instance_id, generate_instance_id,
    resolve_loopback_auto_bearer_owner, validate_auth_dir_outside_stores, AuthBackend,
    AuthCredential, AuthError, AuthScope, AuthTransport, AuthenticatedIdentity,
    DenyAllAuthBackend, DigestTokenAuthBackend, HmacTokenAuthBackend, LoopbackAutoBearerRequest,
    Principal, PrincipalKind, TokenGrant, DEVICE_COOKIE_NAME, HOST_DEVICE_COOKIE_NAME,
    HOST_SESSION_COOKIE_NAME, PRINCIPAL_HEADER, SESSION_COOKIE_NAME,
};
pub use auth_exchange::{
    mint_capability_token, verify_capability_token, CapabilityTokenClaims, ExchangeTokenRequest,
    ExchangeTokenResponse, ServiceAudience, DEFAULT_EXCHANGE_TTL_SECS, MAX_EXCHANGE_SCOPES,
    MAX_EXCHANGE_TTL_SECS,
};
pub use client::{
    BearerToken, BlobHead, HttpStoreBackend, HttpStoreClientConfig, HttpStoreError,
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_RETRIES, DEFAULT_REQUEST_TIMEOUT,
    DEFAULT_SSE_IDLE_TIMEOUT, MAX_CLIENT_RETRIES,
};
pub use client_sse::{
    HttpEventStream, HttpSseStats, HttpWatchOptions, ReconnectBackoff, SseHello, SseMessage,
    SseResync, DEFAULT_BACKOFF_INITIAL_MS, DEFAULT_BACKOFF_JITTER_RATIO, DEFAULT_BACKOFF_MAX_MS,
    MAX_BACKOFF_MS,
};
pub use config::{
    normalize_base_path, validate_cors_origin, validate_http_base_url, validate_oidc_http_url,
    validate_oidc_redirect_uri, AuthConfig, ErrorCode, HelloLimits, HelloPush, HelloResponse,
    IpCidr, OidcAuthConfig, ProxyAuthConfig, ServerRole, StoreHttpConfig,
    TailscaleIdentityConfig, BUILTIN_MOBILE_CORS_ORIGINS, DEFAULT_BIND_ADDR,
    DEFAULT_MAX_BLOB_BYTES, DEFAULT_MAX_REQUEST_BODY_BYTES, DEFAULT_MOBILE_OIDC_REDIRECT_URI,
    DEFAULT_SSE_CATCHUP_POLL_MS, DEFAULT_SSE_HEARTBEAT_MS, DEFAULT_SSE_RESYNC_MAX_GAP,
    DEFAULT_SSE_REVOCATION_POLL_MS, DISCOVERY_MIN_PROTOCOL_VERSION, DISCOVERY_PROTOCOL_VERSION,
    HELLO_NONE_SENTINEL, MAX_SSE_RING_CAPACITY, MIN_CLIENT_SCHEMA_VERSION, MIN_REQUEST_BODY_BYTES,
    PROTOCOL_VERSION_HEADER, STORE_API_PREFIX, TABLE_REVS_CAPABILITY,
};
pub use device_auth::{
    build_cloud_bootstrap_pair_url, build_pair_qr_uri, clamp_cloud_bootstrap_ttl_secs,
    digest_cloud_bootstrap_token,
    normalize_crockford_short_code, CloudBootstrapAuditRecord, CloudBootstrapInput,
    CloudBootstrapOutput, CloudBootstrapState, CloudBootstrapStatus, DeviceAuthError,
    DeviceAuthStore, DeviceScope, DeviceSummary, PairExchangeInput, PairStartInput,
    PairStartOutput, RevokeOutcome, SessionOutput, TokenPairOutput, ACCESS_TOKEN_TTL_SECS,
    CLOUD_BOOTSTRAP_IP_RATE_LIMIT_PER_MIN, CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
    CLOUD_BOOTSTRAP_TOKEN_B64_LEN, CLOUD_BOOTSTRAP_TOKEN_BYTES, DEFAULT_PAIR_TTL_SECS,
    DEVICES_DB_FILENAME, DOMAIN_CLOUD_PAIR, MAX_PAIR_FAILED_ATTEMPTS, MAX_PAIR_TTL_SECS,
    MIN_CLOUD_BOOTSTRAP_PAIR_TTL_SECS, MIN_PAIR_TTL_SECS, REFRESH_GRACE_WINDOW_MS,
    REFRESH_TOKEN_TTL_SECS, SESSION_TTL_SECS, WEB_DEVICE_TTL_SECS,
};
pub use etag::{
    format_weak_etag, if_none_match_matches, parse_weak_etag, ParsedWeakEtag, GZIP_MIN_BYTES,
};
pub use handlers::{
    AuthStatusResponse, CommitRequest, OpRenewHandler, QueryRequest, ReadProjectionOpts,
    ReadRequest, TableRevsRequest,
};
pub use invites::{
    CreateInviteInput, CreateInviteOutput, InviteStore, InviteSummary, RedeemInviteOutput,
    DEFAULT_INVITE_TTL_SECS, INVITES_DB_FILENAME, MAX_INVITE_TTL_SECS, MAX_INVITE_USES,
};
pub use query_sync::{
    EventsPageQuery, EventsPageResult, IncomingTreesEntry, IncomingTreesQuery, IncomingTreesResult,
    DEFAULT_EVENTS_PAGE_LIMIT, DEFAULT_INCOMING_TREES_LIMIT, DEFAULT_QUERY_SYNC_MAX_BYTES,
    MAX_EVENTS_PAGE_LIMIT, MAX_EVENTS_PAGE_SCAN_EVENTS, MAX_INCOMING_TREES_LIMIT,
    MAX_INCOMING_TREES_ROOTS, MAX_QUERY_SYNC_MAX_BYTES,
};
pub use leases_blobs::{
    acquire_lease_on_store, register_store_http_graph_schemas, release_lease_on_store,
    renew_lease_on_store, BlobMetadata, LeaseAcquireRequest, LeaseRecord, LeaseReleaseRequest,
    LeaseRenewRequest, LeaseResponse, DEFAULT_LEASE_TTL_MS, MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS,
};
pub use push::{
    validate_relay_url, validate_vapid_subject, validate_webpush_endpoint, PushConfig,
    PushSubscriptionView, VapidKeyPair, ENC_ALG_HPKE_P256_AES256GCM, MAX_ALLOWED_RELAYS,
    MAX_MUTED_CHANNELS, MAX_PUSH_DELTA_BYTES, MAX_PUSH_SUBSCRIPTIONS_PER_PRINCIPAL,
    MAX_PUSH_SUBSCRIPTIONS_TOTAL, MAX_PUSH_SUB_BODY_BYTES, MAX_RELAY_TOKEN_BYTES,
    MAX_RELAY_URL_BYTES, MAX_ROUTE_ID_BYTES, MAX_SUBSCRIPTION_ID_BYTES, MAX_VAPID_SUBJECT_BYTES,
    MAX_WEBPUSH_ENDPOINT_BYTES, PUSH_DB_FILENAME, VAPID_KEY_FILENAME,
};
pub use relay::{
    RelayCapabilityManifest, RelayDoorClass, RelayHub, TurnTokenSpec, UiTabInfo,
    DEFAULT_DRIVE_TIMEOUT_MS, DEFAULT_TURN_TOKEN_TTL_SECS, MAX_DRIVE_TIMEOUT_MS,
    MAX_INFLIGHT_GLOBAL, MAX_INFLIGHT_PER_TAB, MAX_PROJECTED_TOOLS, MAX_TABS_GLOBAL,
    MAX_TABS_PER_PRINCIPAL, MAX_TURN_TOKEN_TTL_SECS, MAX_UI_DRIVE_BODY_BYTES, TURN_TOKEN_HEADER,
    UI_DRIVE_SSE_EVENT,
};
pub use scoped_tokens::{
    ChildTokenOutput, DirectiveTokenOutput, RevokeMemberOutput, ScopedTokenConfig,
    ScopedTokenPairOutput, ScopedTokenStore, ScopedTokenSummary, TokenAccessMode,
    DEFAULT_DIRECTIVE_TOKEN_TTL_SECS, DEFAULT_SCOPED_ACCESS_TTL_SECS,
    DEFAULT_SCOPED_REFRESH_TTL_SECS, DIRECTIVE_TOKEN_HEADER, EFFECTIVE_PROVENANCE_HEADER,
    MAX_DIRECTIVE_TOKEN_TTL_SECS, MAX_SCOPED_ACCESS_TTL_SECS, SCOPED_TOKENS_DB_FILENAME,
    STORE_UID_HEADER,
};
pub use scopes::{
    redact_scope_tokens_in_text, AttenuateScopeTokenRequest, CreateScopeRequest,
    MintScopeTokenRequest, ScopeDescriptorResponse, ScopeTokenResponse, MAX_SCOPE_TOKEN_SCOPES,
    MAX_SCOPE_TOKEN_TTL_MS, SCOPED_STATE_CAPABILITY, SCOPE_TOKEN_HEADER,
};
pub use server::{
    StoreHttpHandle, StoreHttpServer, StoreHttpServerBuilder, StoreHttpUnixHandle,
    MIN_TAILSCALE_BRIDGE_TOKEN_BYTES, TAILSCALE_BRIDGE_TOKEN_HEADER,
};
pub use sse::{classify_resync_reason, parse_last_event_id, ResyncReason, RingSlice, SseEventRing};
pub use tailscale::current_euid;
pub use tailscale::{
    build_web_pair_url, classify_running_with_serve, default_tailscale_socket_paths,
    discover_tailscale_sockets, is_tailscale_daemon_unreachable, is_tailscale_permission_error,
    is_tailscale_socket_retryable, probe_remote_access, read_tailscale_owner_pin,
    tailscale_operator_hint, validate_funnel_allow_path, DiscoveredTailscaleSockets,
    RemoteAccessProbeOptions, RemoteAccessState, RemoteAccessStatus, TailscaleOwnerPin,
    TailscaleServeUnixListener, TailscaleSocketDiscovery, TailscaleUnixPeerCred,
    TailscaleWhoisIdentity, DEFAULT_WHOIS_TIMEOUT, MAX_FUNNEL_ALLOW_PATH_BYTES,
    MAX_REMOTE_ACCESS_PROBE_TIMEOUT, TAILSCALE_OWNER_PIN_NODE_ID,
};
pub use traces::{
    TraceAppendItem, TraceAppendRequest, TraceConfig, TraceRecord, DEFAULT_TRACE_RING_CAPACITY,
    DEFAULT_TRACE_RING_MAX_BYTES, DEFAULT_TRACE_TTL_MS, MAX_TRACE_BATCH_ENTRIES,
    MAX_TRACE_BODY_BYTES, MAX_TRACE_ENTRY_BYTES, MAX_TRACE_RING_CAPACITY,
    MAX_TRACE_RING_MAX_BYTES, MAX_TRACE_TTL_MS, MIN_TRACE_TTL_MS,
};
