//! Composable [`StoreHttpServer`] builder, router wiring, and graceful-shutdown
//! server handle.

use crate::audit_export::handle_audit_export;
use crate::auth::{
    auth_middleware, compose_read_authorizers, cors_middleware, trusted_proxy_middleware,
    AuthBackend, ChainAuthBackend, CompositeAuthBackend, DenyAllAuthBackend, DigestTokenAuthBackend,
    ScopedChainAuthBackend,
};
use crate::auth_exchange::handle_auth_exchange;
use crate::config::{
    ApiError, ServerRole, StoreHttpConfig, DISCOVERY_MIN_PROTOCOL_VERSION,
    DISCOVERY_PROTOCOL_VERSION,
};
use crate::device_auth::DeviceAuthStore;
use crate::device_auth_handlers::{
    handle_delete_device, handle_get_cloud_pair_landing, handle_get_devices,
    handle_post_auth_logout, handle_post_pair_exchange, handle_post_pair_start,
    handle_post_pair_web, handle_post_session, handle_post_token, MAX_AUTH_BODY_BYTES,
};
use crate::handlers::{
    handle_admin_export, handle_admin_prune_events, handle_auth_status, handle_commit,
    handle_healthz, handle_hello, handle_op_complete, handle_op_fail_unknown, handle_op_renew,
    handle_op_reserve, handle_op_status, handle_query, handle_read, handle_readyz, handle_scratch,
    handle_table_revs, handle_tables_ensure, OpRenewHandler,
};
use crate::invites::{
    handle_create_invite, handle_list_invites, handle_redeem_invite, handle_revoke_invite,
    InviteStore,
};
use crate::leases_blobs::{
    handle_blob_get, handle_blob_head, handle_blob_post, handle_blob_put, handle_lease_acquire,
    handle_lease_release, handle_lease_renew,
};
use crate::oidc::{handle_oidc_callback, handle_oidc_exchange, handle_oidc_start, OidcRuntime};
use crate::push::{
    handle_delete_push_subscription, handle_get_push_delta, handle_get_push_subscription,
    handle_list_push_subscriptions, handle_post_push_subscription_root,
    handle_upsert_push_subscription, PushConfig, PushRuntime, VapidKeyPair,
    MAX_PUSH_SUB_BODY_BYTES,
};
use crate::relay::{
    handle_relay_call, handle_relay_delete_client, handle_relay_events, handle_relay_get_clients,
    handle_relay_mint_turn_token, handle_relay_post_clients, handle_relay_reply,
    handle_relay_request, handle_relay_state, handle_relay_tools, RelayHub,
};
use crate::rev_index::{restore_or_rotate_rev_state, RevIndexLimits};
use crate::scoped_tokens::{
    handle_list_tokens, handle_mint_child_token, handle_mint_directive_token, handle_mint_token,
    handle_refresh_scoped_token, handle_revoke_member, handle_revoke_scoped_token,
    ScopedTokenConfig, ScopedTokenStore,
};
use crate::scopes::{
    handle_attenuate_scope_token, handle_bump_scope_epoch, handle_create_scope, handle_get_scope,
    handle_mint_scope_token,
};
use crate::sse::{handle_events, SseHub};
use crate::tailscale::{
    handle_get_remote_access, TailscaleServeUnixListener, TailscaleUnixPeerCred,
};
use crate::traces::{
    handle_traces_get, handle_traces_post, handle_traces_stream, TraceConfig, TraceHub,
};
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, post};
use axum::Router;
use impromptu_core::state::{epoch_now_ms, StoreBackend};
use impromptu_store::{
    generate_store_secret, ClockFn, CommitNormalizer, CommitValidator, GraphSchemaProvider,
    ReadAuthorizer, Store, StoreInitFn, StoreServerAuth,
};
use std::future::{Future, IntoFuture};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) store: Store,
    pub(crate) server_auth: StoreServerAuth,
    pub(crate) auth_backend: Arc<dyn AuthBackend>,
    pub(crate) device_auth: Option<DeviceAuthStore>,
    pub(crate) scoped_tokens: ScopedTokenStore,
    pub(crate) invites: InviteStore,
    pub(crate) tailscale_bin: Option<PathBuf>,
    pub(crate) bound_port: Arc<AtomicU16>,
    pub(crate) op_renew_handler: Option<Arc<dyn OpRenewHandler>>,
    pub(crate) exchange_secret: [u8; 32],
    pub(crate) scope_token_secret: Arc<Zeroizing<[u8; 32]>>,
    pub(crate) config: Arc<StoreHttpConfig>,
    pub(crate) role: ServerRole,
    pub(crate) display_name: Option<String>,
    pub(crate) server_version: String,
    pub(crate) min_protocol_version: u32,
    pub(crate) extra_capabilities: Arc<Vec<String>>,
    pub(crate) boot_id: String,
    pub(crate) rev_epoch: String,
    pub(crate) rev_state_dir: Option<PathBuf>,
    pub(crate) sse_hub: Arc<SseHub>,
    pub(crate) trace_hub: Arc<TraceHub>,
    pub(crate) relay_hub: Arc<RelayHub>,
    pub(crate) push: Option<PushRuntime>,
    pub(crate) oidc: Option<Arc<OidcRuntime>>,
    pub(crate) loopback_auto_bearer: bool,
    pub(crate) shutdown: CancellationToken,
}

/// Invalidates cached read-authorization state strictly before advancing
/// `sse_hub`'s ACL epoch so readers and streams woken by the new epoch never
/// evaluate against a stale authorizer cache.
pub(crate) fn invalidate_and_bump_acl(
    sse_hub: &SseHub,
    authorizer: Option<&Arc<dyn ReadAuthorizer>>,
) -> u64 {
    if let Some(authz) = authorizer {
        authz.invalidate_all();
    }
    sse_hub.bump_acl_epoch()
}

impl AppState {
    pub(crate) fn invalidate_and_bump_acl(&self) -> u64 {
        invalidate_and_bump_acl(&self.sse_hub, self.server_auth.read_authorizer())
    }
}

pub(crate) async fn run_blocking<T, F>(f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::internal())?
}

fn random_token(prefix: &str) -> Result<String, String> {
    let bytes = generate_store_secret()?;
    Ok(format!("{prefix}_{}", hex::encode(&bytes[..8])))
}

type SchemaInitFn = Box<dyn FnOnce(&Store) -> Result<(), String> + Send>;

/// Builder for a domain-free [`StoreHttpServer`].
pub struct StoreHttpServerBuilder {
    store: Store,
    server_auth: StoreServerAuth,
    auth_backend: Option<Arc<dyn AuthBackend>>,
    device_auth: Option<DeviceAuthStore>,
    auth_dir: Option<PathBuf>,
    auth_clock: Option<ClockFn>,
    tailscale_bin: Option<PathBuf>,
    op_renew_handler: Option<Arc<dyn OpRenewHandler>>,
    exchange_secret: Option<[u8; 32]>,
    scope_token_secret: Option<Zeroizing<[u8; 32]>>,
    push_vapid_override: Option<VapidKeyPair>,
    allow_loopback_http_push: bool,
    loopback_auto_bearer: bool,
    config: StoreHttpConfig,
    explicit_max_gap: bool,
    role: ServerRole,
    display_name: Option<String>,
    server_version: String,
    min_protocol_version: u32,
    extra_capabilities: Vec<String>,
    rev_epoch: Option<String>,
    rev_state_dir: Option<PathBuf>,
    shutdown: Option<CancellationToken>,
    normalizers: Vec<Arc<dyn CommitNormalizer>>,
    validators: Vec<Arc<dyn CommitValidator>>,
    schema_inits: Vec<SchemaInitFn>,
    store_init: Option<StoreInitFn>,
    build_errors: Vec<String>,
}

impl StoreHttpServerBuilder {
    fn new(store: Store) -> Self {
        Self {
            store,
            server_auth: StoreServerAuth::unarmed(),
            auth_backend: None,
            device_auth: None,
            auth_dir: None,
            auth_clock: None,
            tailscale_bin: None,
            op_renew_handler: None,
            exchange_secret: None,
            scope_token_secret: None,
            push_vapid_override: None,
            allow_loopback_http_push: false,
            loopback_auto_bearer: false,
            config: StoreHttpConfig::default(),
            explicit_max_gap: false,
            role: ServerRole::store(),
            display_name: None,
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            min_protocol_version: DISCOVERY_MIN_PROTOCOL_VERSION,
            extra_capabilities: Vec::new(),
            rev_epoch: None,
            rev_state_dir: None,
            shutdown: None,
            normalizers: Vec::new(),
            validators: Vec::new(),
            schema_inits: Vec::new(),
            store_init: None,
            build_errors: Vec::new(),
        }
    }

    pub fn config(mut self, config: StoreHttpConfig) -> Self {
        self.explicit_max_gap = true;
        self.config = config;
        self
    }

    pub fn server_auth(mut self, server_auth: StoreServerAuth) -> Self {
        self.server_auth = server_auth;
        self
    }

    pub fn auth_backend(mut self, auth_backend: Arc<dyn AuthBackend>) -> Self {
        self.auth_backend = Some(auth_backend);
        self
    }

    /// Attaches a persistent [`DeviceAuthStore`] for single-use device pairing,
    /// rotating Bearer tokens, and `imp_ui_session` / `imp_ui_device` cookies.
    pub fn device_auth(mut self, device_auth: DeviceAuthStore) -> Self {
        self.device_auth = Some(device_auth);
        self
    }

    /// Configures an explicit `auth_dir` outside all Store directories for
    /// `scoped_tokens.db` and `invites.db` (defaults to `device_auth.auth_dir()`
    /// when `device_auth` is attached, or in-memory when omitted).
    pub fn auth_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.auth_dir = Some(dir.into());
        self
    }

    /// Overrides the clock used by `ScopedTokenStore` and `InviteStore`
    /// (primarily for deterministic expiry tests).
    pub fn auth_clock(mut self, clock: ClockFn) -> Self {
        self.auth_clock = Some(clock);
        self
    }

    /// Overrides the `tailscale` binary path invoked when
    /// `store.http.enable_tailscale_probe` is `true` (primarily for tests).
    pub fn tailscale_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.tailscale_bin = Some(bin.into());
        self
    }

    /// Attaches a [`ReadAuthorizer`], composing monotonically (logical AND)
    /// with any authorizer already registered on this builder.
    pub fn read_authorizer(mut self, authorizer: Arc<dyn ReadAuthorizer>) -> Self {
        let combined =
            compose_read_authorizers(self.server_auth.read_authorizer().cloned(), authorizer);
        self.server_auth = self.server_auth.with_read_authorizer(combined);
        self
    }

    pub fn commit_normalizer(mut self, normalizer: Arc<dyn CommitNormalizer>) -> Self {
        self.normalizers.push(normalizer);
        self
    }

    pub fn commit_validator(mut self, validator: Arc<dyn CommitValidator>) -> Self {
        self.validators.push(validator);
        self
    }

    pub fn schema_provider<P: GraphSchemaProvider + Send + 'static>(mut self, provider: P) -> Self {
        self.schema_inits.push(Box::new(move |store| {
            store.register_schema_provider(&provider)
        }));
        self
    }

    pub fn store_initializer(mut self, init: StoreInitFn) -> Self {
        self.store_init = Some(init);
        self
    }

    pub fn op_renew_handler(mut self, handler: Arc<dyn OpRenewHandler>) -> Self {
        self.op_renew_handler = Some(handler);
        self
    }

    pub fn role(mut self, role: ServerRole) -> Self {
        self.role = role;
        self
    }

    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }

    pub fn server_version(mut self, version: impl Into<String>) -> Self {
        self.server_version = version.into();
        self
    }

    pub fn min_protocol_version(mut self, version: u32) -> Self {
        self.min_protocol_version = version;
        self
    }

    pub fn capability(mut self, capability: impl Into<String>) -> Self {
        self.extra_capabilities.push(capability.into());
        self
    }

    pub fn base_path(mut self, base_path: impl Into<String>) -> Self {
        self.config.base_path = base_path.into();
        self
    }

    pub fn cors_origin(mut self, origin: impl Into<String>) -> Self {
        self.config.cors_origins.push(origin.into());
        self
    }

    pub fn cors_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config
            .cors_origins
            .extend(origins.into_iter().map(Into::into));
        self
    }

    pub fn max_blob_bytes(mut self, bytes: usize) -> Self {
        self.config.max_blob_bytes = bytes;
        self
    }

    pub fn max_request_body_bytes(mut self, bytes: usize) -> Self {
        self.config.max_request_body_bytes = bytes;
        self
    }

    /// Sets the shared SSE ring buffer capacity. Unless [`Self::sse_max_gap`]
    /// is explicitly set, `sse_max_gap` is aligned to `capacity` so cursors
    /// evicted from the ring immediately trigger `event: resync`.
    pub fn sse_ring_capacity(mut self, capacity: usize) -> Self {
        self.config.sse_ring_capacity = capacity;
        if !self.explicit_max_gap {
            self.config.sse_max_gap = capacity as u64;
        }
        self
    }

    pub fn sse_max_gap(mut self, max_gap: u64) -> Self {
        self.explicit_max_gap = true;
        self.config.sse_max_gap = max_gap;
        self
    }

    pub fn sse_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.config.sse_heartbeat_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        self
    }

    pub fn sse_revocation_poll_interval(mut self, interval: Duration) -> Self {
        self.config.sse_revocation_poll_ms =
            u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        self
    }

    pub fn sse_catchup_poll_interval(mut self, interval: Duration) -> Self {
        self.config.sse_catchup_poll_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.config.read_only = read_only;
        self
    }

    pub fn trace_config(mut self, traces: TraceConfig) -> Self {
        self.config.traces = traces;
        self
    }

    pub fn push_config(mut self, push: PushConfig) -> Self {
        self.config.push = push;
        self
    }

    pub fn vapid_key_pair(mut self, kp: VapidKeyPair) -> Self {
        self.push_vapid_override = Some(kp);
        self
    }

    #[doc(hidden)]
    pub fn allow_loopback_http_push_for_tests(mut self, allow: bool) -> Self {
        self.allow_loopback_http_push = allow;
        self
    }

    /// Enables HTTP-edge loopback `auto_bearer` strictly for direct,
    /// unforwarded, same-origin loopback requests when `S = 1` and the sole
    /// non-revoked `store_members` row is an active `owner` (ADR 0001 §4.1).
    /// Disabled by default; automatically shuts off when `S != 1`.
    pub fn loopback_auto_bearer(mut self, enabled: bool) -> Self {
        self.loopback_auto_bearer = enabled;
        self
    }

    pub fn exchange_secret(mut self, secret: [u8; 32]) -> Self {
        self.exchange_secret = Some(secret);
        self
    }

    /// Configures the 32-byte HMAC-SHA256 secret used to mint and verify signed
    /// `st1.*` [`impromptu_store::ScopeToken`]s (defaults to
    /// `server_auth.secret()` when armed, or a fresh ephemeral secret from
    /// [`generate_store_secret`]). Never exposed via any getter or HTTP route.
    pub fn scope_token_secret(mut self, secret: [u8; 32]) -> Self {
        self.scope_token_secret = Some(Zeroizing::new(secret));
        self
    }

    pub fn rev_epoch(mut self, rev_epoch: impl Into<String>) -> Self {
        self.rev_epoch = Some(rev_epoch.into());
        self
    }

    /// Configures the directory used to persist the atomic `0600` durable
    /// `rev_epoch`/`acl_epoch`/`RevIndex` checkpoint (defaults to
    /// `device_auth.auth_dir()` when `device_auth` is attached, or in-memory
    /// with zero disk writes when absent).
    pub fn rev_state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.rev_state_dir = Some(dir.into());
        self
    }

    pub fn shutdown(mut self, token: CancellationToken) -> Self {
        self.shutdown = Some(token);
        self
    }

    /// Validates configuration, installs any injected Store hooks (honoring the
    /// single-hook rule for remote RPC backends), and returns the server.
    pub fn build(self) -> Result<StoreHttpServer, String> {
        if let Some(err) = self.build_errors.into_iter().next() {
            return Err(err);
        }
        let config = self
            .config
            .validated_with_opts(self.allow_loopback_http_push)?;
        if self.min_protocol_version == 0 || self.min_protocol_version > DISCOVERY_PROTOCOL_VERSION
        {
            return Err(format!(
                "min_protocol_version must be in 1..={DISCOVERY_PROTOCOL_VERSION}"
            ));
        }
        let server_version = self.server_version.trim().to_string();
        if server_version.is_empty() {
            return Err("server_version must not be empty".into());
        }
        let device_auth = self.device_auth;
        let mut auth_backend: Arc<dyn AuthBackend> = match (self.auth_backend, device_auth.as_ref()) {
            (Some(primary), Some(dev)) => {
                Arc::new(CompositeAuthBackend::new(primary, Arc::new(dev.clone())))
            }
            (Some(primary), None) => primary,
            (None, Some(dev)) => Arc::new(dev.clone()),
            (None, None) => Arc::new(DenyAllAuthBackend::new_random()?),
        };
        if auth_backend.instance_id().trim().is_empty() {
            return Err("AuthBackend::instance_id must not be empty".into());
        }
        let oidc = if config.auth.oidc.enabled {
            let oidc_sessions = Arc::new(DigestTokenAuthBackend::new(auth_backend.instance_id()));
            let runtime = Arc::new(OidcRuntime::new(
                config.auth.oidc.clone(),
                config.base_path.clone(),
                config.public_url.clone(),
                oidc_sessions.clone(),
            )?);
            auth_backend = Arc::new(ChainAuthBackend::new(auth_backend, oidc_sessions));
            Some(runtime)
        } else {
            None
        };
        let explicit_rev_epoch = match self.rev_epoch {
            Some(raw) => {
                let t = raw.trim().to_string();
                if t.is_empty() {
                    return Err("rev_epoch must not be empty".into());
                }
                Some(t)
            }
            None => None,
        };
        let rev_state_dir = self
            .rev_state_dir
            .or_else(|| device_auth.as_ref().map(|d| d.auth_dir().to_path_buf()));

        let store = self.store;
        if store.backend().is_remote_rpc() {
            if !self.normalizers.is_empty()
                || !self.validators.is_empty()
                || !self.schema_inits.is_empty()
            {
                return Err(
                    "cannot register local commit hooks or schemas on an authoritative remote RPC backend"
                        .into(),
                );
            }
        } else {
            for init in self.schema_inits {
                init(&store)?;
            }
            for normalizer in self.normalizers {
                store.register_commit_normalizer(normalizer)?;
            }
            for validator in self.validators {
                store.register_commit_validator(validator)?;
            }
        }
        if let Some(init) = self.store_init {
            init(&store, self.server_auth.config_path())?;
        }

        let store_uid = store.sync_meta()?.store_uid;
        let auth_clock = self.auth_clock.unwrap_or_else(|| Arc::new(epoch_now_ms));
        let auth_dir_opt = device_auth
            .as_ref()
            .map(|d| d.auth_dir().to_path_buf())
            .or(self.auth_dir);
        let instance_id = auth_backend.instance_id().to_string();
        let scoped_tokens = match auth_dir_opt.as_deref() {
            Some(dir) => ScopedTokenStore::open_with_clock(
                dir,
                &instance_id,
                &store_uid,
                ScopedTokenConfig::default(),
                Arc::clone(&auth_clock),
            )?,
            None => ScopedTokenStore::in_memory_with_clock(
                &instance_id,
                &store_uid,
                ScopedTokenConfig::default(),
                Arc::clone(&auth_clock),
            )?,
        };
        scoped_tokens.sync_revoked_members_from_backend(store.backend().as_ref());
        let invites = match auth_dir_opt.as_deref() {
            Some(dir) => InviteStore::open_with_clock(dir, &store_uid, auth_clock)?,
            None => InviteStore::in_memory_with_clock(&store_uid, auth_clock)?,
        };
        auth_backend = Arc::new(ScopedChainAuthBackend::new(
            Arc::new(scoped_tokens.clone()),
            auth_backend,
        ));

        let authz_for_replay = self.server_auth.read_authorizer().cloned();
        let restored = restore_or_rotate_rev_state(
            store.backend().as_ref(),
            rev_state_dir.as_deref(),
            explicit_rev_epoch.as_deref(),
            config.sse_max_gap,
            RevIndexLimits::default(),
            |ev| authz_for_replay.as_ref().is_some_and(|a| a.on_event(ev)),
            || random_token("rev"),
        )?;
        let rev_epoch = restored.rev_epoch;

        let shutdown = self.shutdown.unwrap_or_default();
        let sse_hub = Arc::new(SseHub::with_rev_state(
            config.sse_ring_capacity,
            config.sse_max_gap,
            restored.acl_epoch,
            restored.seen_acl_seqs,
            restored.acl_floor_seq,
            restored.rev_index,
        ));
        if restored.needs_flush {
            if let Some(ref dir) = rev_state_dir {
                let _ = sse_hub.flush_checkpoint(dir, &rev_epoch);
            }
        }
        let trace_hub = Arc::new(TraceHub::new(&config.traces));
        let relay_hub = Arc::new(RelayHub::new());
        let exchange_secret = match self.exchange_secret {
            Some(s) => s,
            None => generate_store_secret()?,
        };
        let scope_token_secret = Arc::new(match self.scope_token_secret {
            Some(s) => s,
            None => match self.server_auth.secret() {
                Some(s) => Zeroizing::new(*s),
                None => Zeroizing::new(generate_store_secret()?),
            },
        });
        let push = PushRuntime::new(
            config.push.clone(),
            self.allow_loopback_http_push,
            self.push_vapid_override,
            device_auth.as_ref(),
        )?;
        let state = AppState {
            store,
            server_auth: self.server_auth,
            auth_backend,
            device_auth,
            scoped_tokens,
            invites,
            tailscale_bin: self.tailscale_bin,
            bound_port: Arc::new(AtomicU16::new(0)),
            op_renew_handler: self.op_renew_handler,
            exchange_secret,
            scope_token_secret,
            config: Arc::new(config),
            role: self.role,
            display_name: self.display_name,
            server_version,
            min_protocol_version: self.min_protocol_version,
            extra_capabilities: Arc::new(self.extra_capabilities),
            boot_id: random_token("boot")?,
            rev_epoch,
            rev_state_dir,
            sse_hub,
            trace_hub,
            relay_hub,
            push,
            oidc,
            loopback_auto_bearer: self.loopback_auto_bearer,
            shutdown,
        };
        Ok(StoreHttpServer { state })
    }
}

/// Configured, domain-free HTTP/SSE Store server.
#[derive(Clone)]
pub struct StoreHttpServer {
    state: AppState,
}

impl StoreHttpServer {
    /// Creates a builder wrapping `backend` via [`Store::from_backend`], which
    /// installs `StoreHooks` for local backends and skips them when
    /// `backend.is_remote_rpc() == true` (single-hook rule).
    pub fn builder(backend: Arc<dyn StoreBackend>) -> StoreHttpServerBuilder {
        StoreHttpServerBuilder::new(Store::from_backend(backend))
    }

    /// Creates a builder wrapping an already-constructed [`Store`] (for
    /// example from [`impromptu_store::build_authoritative_store`]).
    pub fn from_store(store: Store) -> StoreHttpServerBuilder {
        StoreHttpServerBuilder::new(store)
    }

    pub fn config(&self) -> &StoreHttpConfig {
        &self.state.config
    }

    pub fn rev_epoch(&self) -> &str {
        &self.state.rev_epoch
    }

    pub fn scoped_tokens(&self) -> &ScopedTokenStore {
        &self.state.scoped_tokens
    }

    pub fn invites(&self) -> &InviteStore {
        &self.state.invites
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.state.shutdown.clone()
    }

    /// Invalidates cached read-authorization state, bumping the ACL epoch so
    /// weak ETags invalidate and open SSE streams emit `resync`
    /// (`reason: "acl_changed"`).
    pub fn invalidate_acl(&self) {
        self.state.invalidate_and_bump_acl();
        if let Some(ref dir) = self.state.rev_state_dir {
            let _ = self.state.sse_hub.flush_checkpoint(dir, &self.state.rev_epoch);
        }
    }

    /// Builds the `axum::Router` for this server.
    pub fn router(&self) -> Router {
        let state = self.state.clone();
        let json_limit = state.config.max_request_body_bytes;
        let blob_limit = state.config.max_blob_bytes;

        let public = Router::new()
            .route("/", get(handle_get_cloud_pair_landing))
            .route("/pair", get(handle_get_cloud_pair_landing))
            .route("/healthz", get(handle_healthz))
            .route("/readyz", get(handle_readyz))
            .route("/.well-known/impromptu", get(handle_hello))
            .route("/api/hello", get(handle_hello));

        let public_auth = Router::new()
            .route("/api/auth/pair/exchange", post(handle_post_pair_exchange))
            .route("/api/auth/pair/web", post(handle_post_pair_web))
            .route("/api/auth/token", post(handle_post_token))
            .route("/api/auth/logout", post(handle_post_auth_logout))
            .route("/api/auth/oidc/start", get(handle_oidc_start))
            .route("/api/auth/oidc/callback", get(handle_oidc_callback))
            .route("/api/auth/oidc/exchange", post(handle_oidc_exchange))
            .route("/api/v1/tokens/refresh", post(handle_refresh_scoped_token))
            .route("/api/v1/invites/redeem", post(handle_redeem_invite))
            .layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES));

        let authed_auth = Router::new()
            .route("/api/auth/status", get(handle_auth_status))
            .route("/api/auth/pair/start", post(handle_post_pair_start))
            .route("/api/auth/session", post(handle_post_session))
            .route("/api/auth/devices", get(handle_get_devices))
            .route("/api/auth/devices/{device_id}", delete(handle_delete_device))
            .route("/api/auth/remote-access", get(handle_get_remote_access))
            .layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES));

        let authed_push = Router::new()
            .route(
                "/api/push/subscriptions",
                get(handle_list_push_subscriptions).post(handle_post_push_subscription_root),
            )
            .route(
                "/api/push/subscriptions/{id}",
                get(handle_get_push_subscription)
                    .put(handle_upsert_push_subscription)
                    .post(handle_upsert_push_subscription)
                    .delete(handle_delete_push_subscription),
            )
            .route("/api/push/delta", get(handle_get_push_delta))
            .layer(DefaultBodyLimit::max(MAX_PUSH_SUB_BODY_BYTES + 1));

        let authed_json = Router::new()
            .route("/api/v1/auth/exchange", post(handle_auth_exchange))
            .route(
                "/api/v1/tokens",
                post(handle_mint_token).get(handle_list_tokens),
            )
            .route("/api/v1/tokens/child", post(handle_mint_child_token))
            .route("/api/v1/tokens/{token_id}", delete(handle_revoke_scoped_token))
            .route(
                "/api/v1/tokens/directives",
                post(handle_mint_directive_token),
            )
            .route(
                "/api/v1/members/{principal}/revoke",
                post(handle_revoke_member),
            )
            .route(
                "/api/v1/invites",
                post(handle_create_invite).get(handle_list_invites),
            )
            .route("/api/v1/invites/{invite_id}", delete(handle_revoke_invite))
            .route("/api/v1/scopes", post(handle_create_scope))
            .route("/api/v1/scopes/{scope_id}", get(handle_get_scope))
            .route(
                "/api/v1/scopes/{scope_id}/epoch",
                post(handle_bump_scope_epoch),
            )
            .route("/api/v1/scope-tokens", post(handle_mint_scope_token))
            .route(
                "/api/v1/scope-tokens/attenuate",
                post(handle_attenuate_scope_token),
            )
            .route("/api/v1/commit", post(handle_commit))
            .route("/api/v1/read", post(handle_read))
            .route("/api/v1/table_revs", post(handle_table_revs))
            .route("/api/v1/query", post(handle_query))
            .route("/api/v1/ops/{client_op_id}", get(handle_op_status))
            .route("/api/v1/ops/reserve", post(handle_op_reserve))
            .route("/api/v1/ops/renew", post(handle_op_renew))
            .route("/api/v1/ops/complete", post(handle_op_complete))
            .route("/api/v1/ops/fail-unknown", post(handle_op_fail_unknown))
            .route("/api/v1/leases/acquire", post(handle_lease_acquire))
            .route("/api/v1/leases/renew", post(handle_lease_renew))
            .route("/api/v1/leases/release", post(handle_lease_release))
            .route("/api/v1/tables/ensure", post(handle_tables_ensure))
            .route("/api/v1/scratch", post(handle_scratch))
            .route("/api/v1/events", get(handle_events))
            .route(
                "/api/v1/traces",
                get(handle_traces_get).post(handle_traces_post),
            )
            .route("/api/v1/traces/stream", get(handle_traces_stream))
            .route(
                "/api/v1/relay/clients",
                get(handle_relay_get_clients).post(handle_relay_post_clients),
            )
            .route(
                "/api/v1/relay/clients/{tab_id}",
                delete(handle_relay_delete_client),
            )
            .route("/api/v1/relay/state", post(handle_relay_state))
            .route("/api/v1/relay/tools", post(handle_relay_tools))
            .route("/api/v1/relay/call", post(handle_relay_call))
            .route("/api/v1/relay/request", post(handle_relay_request))
            .route("/api/v1/relay/reply", post(handle_relay_reply))
            .route(
                "/api/v1/relay/turn-tokens",
                post(handle_relay_mint_turn_token),
            )
            .route("/api/v1/relay/events", get(handle_relay_events))
            .route("/api/v1/admin/export", post(handle_admin_export))
            .route("/api/v1/audit/export", get(handle_audit_export))
            .route(
                "/api/v1/admin/prune-events",
                post(handle_admin_prune_events),
            )
            .layer(DefaultBodyLimit::max(json_limit));

        let authed_blobs = Router::new()
            .route("/api/v1/blobs", post(handle_blob_post))
            .route(
                "/api/v1/blobs/{sha256}",
                get(handle_blob_get)
                    .head(handle_blob_head)
                    .put(handle_blob_put),
            )
            .layer(DefaultBodyLimit::max(blob_limit));

        let authed = authed_auth
            .merge(authed_push)
            .merge(authed_json)
            .merge(authed_blobs)
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ));

        let inner = public
            .merge(public_auth)
            .merge(authed)
            .layer(middleware::from_fn_with_state(
                state.clone(),
                cors_middleware,
            ))
            .with_state(state.clone());

        let router = if self.state.config.base_path.is_empty() {
            inner
        } else {
            Router::new().nest(&self.state.config.base_path, inner)
        };
        router.layer(middleware::from_fn_with_state(
            state,
            trusted_proxy_middleware,
        ))
    }

    /// Serves HTTP/SSE requests on `listener` until the shutdown token fires,
    /// bounding post-cancellation connection drain and checkpoint flush.
    pub async fn serve(self, listener: TcpListener) -> io::Result<()> {
        if let Ok(addr) = listener.local_addr() {
            self.state.bound_port.store(addr.port(), Ordering::Release);
        }
        let shutdown = self.state.shutdown.clone();
        self.state.sse_hub.ensure_tailer(
            self.state.store.clone(),
            self.state.server_auth.read_authorizer().cloned(),
            Duration::from_millis(self.state.config.sse_catchup_poll_ms),
            shutdown.clone(),
        );
        let router = self.router();
        let serve_fut = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .into_future();
        serve_with_bounded_shutdown(&self.state, serve_fut).await
    }

    /// Spawns [`Self::serve`] onto the current Tokio runtime and returns a
    /// [`StoreHttpHandle`] holding the bound address and shutdown controls.
    pub fn spawn(self, listener: TcpListener) -> io::Result<StoreHttpHandle> {
        let addr = listener.local_addr()?;
        self.state.bound_port.store(addr.port(), Ordering::Release);
        let server = self.clone();
        let task = tokio::spawn(async move { server.serve(listener).await });
        Ok(StoreHttpHandle {
            addr,
            server: self,
            task,
        })
    }

    /// Serves HTTP/SSE requests on a [`TailscaleServeUnixListener`] (`SO_PEERCRED`
    /// verified) until the shutdown token fires, bounding post-cancellation
    /// connection drain and checkpoint flush.
    pub async fn serve_tailscale_unix(
        self,
        listener: TailscaleServeUnixListener,
    ) -> io::Result<()> {
        let shutdown = self.state.shutdown.clone();
        self.state.sse_hub.ensure_tailer(
            self.state.store.clone(),
            self.state.server_auth.read_authorizer().cloned(),
            Duration::from_millis(self.state.config.sse_catchup_poll_ms),
            shutdown.clone(),
        );
        let router = self.router();
        let serve_fut = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<TailscaleUnixPeerCred>(),
        )
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .into_future();
        serve_with_bounded_shutdown(&self.state, serve_fut).await
    }

    /// Spawns [`Self::serve_tailscale_unix`] onto the current Tokio runtime.
    pub fn spawn_tailscale_unix(
        self,
        listener: TailscaleServeUnixListener,
    ) -> io::Result<StoreHttpUnixHandle> {
        let socket_path = listener.socket_path().to_path_buf();
        let server = self.clone();
        let task = tokio::spawn(async move { server.serve_tailscale_unix(listener).await });
        Ok(StoreHttpUnixHandle {
            socket_path,
            server: self,
            task,
        })
    }

    /// Spawns an internal Unix-socket Tailscale bridge listener for a
    /// supervised UI process that already terminated `tailscale serve` on its
    /// own `SO_PEERCRED`-verified [`TailscaleServeUnixListener`].
    ///
    /// Every request must match `listener.expected_uid()` via `SO_PEERCRED` AND
    /// present a single [`TAILSCALE_BRIDGE_TOKEN_HEADER`] matching `bridge_token`
    /// in constant time (preventing co-located same-UID agent children without
    /// the ephemeral token from forging Tailscale identity headers). The header
    /// is stripped before `self.router()` executes full `INV-CLOUD-04`
    /// validation (including Funnel rejection and live `tailscaled` `whois`).
    pub fn spawn_tailscale_unix_bridge(
        self,
        listener: TailscaleServeUnixListener,
        bridge_token: Zeroizing<String>,
    ) -> io::Result<StoreHttpUnixHandle> {
        if bridge_token.len() < MIN_TAILSCALE_BRIDGE_TOKEN_BYTES
            || bridge_token.bytes().any(|b| b <= 0x20 || b >= 0x7f)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Tailscale Unix bridge token must be at least {MIN_TAILSCALE_BRIDGE_TOKEN_BYTES} printable ASCII bytes"
                ),
            ));
        }
        let socket_path = listener.socket_path().to_path_buf();
        let bridge_state = TailscaleBridgeAuth {
            expected_bridge_uid: listener.expected_uid(),
            attested_daemon_uid: self
                .state
                .config
                .auth
                .tailscale
                .expected_daemon_uid
                .unwrap_or(0),
            token: Arc::new(bridge_token),
        };
        let server = self.clone();
        let task = tokio::spawn(async move {
            let shutdown = server.state.shutdown.clone();
            server.state.sse_hub.ensure_tailer(
                server.state.store.clone(),
                server.state.server_auth.read_authorizer().cloned(),
                Duration::from_millis(server.state.config.sse_catchup_poll_ms),
                shutdown.clone(),
            );
            let router = server.router().layer(middleware::from_fn_with_state(
                bridge_state,
                tailscale_unix_bridge_middleware,
            ));
            let serve_fut = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<TailscaleUnixPeerCred>(),
            )
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .into_future();
            serve_with_bounded_shutdown(&server.state, serve_fut).await
        });
        Ok(StoreHttpUnixHandle {
            socket_path,
            server: self,
            task,
        })
    }
}

/// Internal header authenticating requests forwarded from a supervised UI
/// process's `SO_PEERCRED`-verified Tailscale Serve Unix socket to
/// [`StoreHttpServer::spawn_tailscale_unix_bridge`].
pub const TAILSCALE_BRIDGE_TOKEN_HEADER: &str = "x-imp-tailscale-bridge-token";

/// Minimum length (in printable ASCII bytes) required for a Tailscale Unix
/// bridge token.
pub const MIN_TAILSCALE_BRIDGE_TOKEN_BYTES: usize = 32;

#[derive(Clone)]
struct TailscaleBridgeAuth {
    expected_bridge_uid: u32,
    attested_daemon_uid: u32,
    token: Arc<Zeroizing<String>>,
}

async fn tailscale_unix_bridge_middleware(
    axum::extract::State(auth): axum::extract::State<TailscaleBridgeAuth>,
    mut req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::extract::ConnectInfo;
    use axum::response::IntoResponse as _;

    let Some(cred) = req
        .extensions()
        .get::<ConnectInfo<TailscaleUnixPeerCred>>()
        .map(|ci| ci.0)
    else {
        return ApiError::forbidden_reason("missing Unix socket peer credentials").into_response();
    };
    if cred.uid != auth.expected_bridge_uid {
        return ApiError::forbidden_reason("untrusted Unix socket peer UID").into_response();
    }
    let token_ok = {
        let mut vals = req.headers().get_all(TAILSCALE_BRIDGE_TOKEN_HEADER).iter();
        match (vals.next(), vals.next()) {
            (Some(only), None) => crate::auth::ct_eq(only.as_bytes(), auth.token.as_bytes()),
            _ => false,
        }
    };
    req.headers_mut().remove(TAILSCALE_BRIDGE_TOKEN_HEADER);
    if !token_ok {
        return ApiError::forbidden_reason("invalid Tailscale Unix bridge token").into_response();
    }
    req.extensions_mut().insert(ConnectInfo(TailscaleUnixPeerCred {
        uid: auth.attested_daemon_uid,
        gid: cred.gid,
        pid: cred.pid,
    }));
    next.run(req).await
}

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const SHUTDOWN_TOTAL_BUDGET: Duration = Duration::from_millis(1_400);

async fn serve_with_bounded_shutdown<F>(state: &AppState, serve_fut: F) -> io::Result<()>
where
    F: Future<Output = io::Result<()>>,
{
    let (serve_res, deadline) = {
        tokio::pin!(serve_fut);
        tokio::select! {
            res = &mut serve_fut => (res, tokio::time::Instant::now() + SHUTDOWN_TOTAL_BUDGET),
            () = state.shutdown.cancelled() => {
                let deadline = tokio::time::Instant::now() + SHUTDOWN_TOTAL_BUDGET;
                let res = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut serve_fut)
                    .await
                    .unwrap_or(Ok(()));
                (res, deadline)
            }
        }
    };
    // `serve_fut` (and its bound listener) is dropped above before flushing the checkpoint.
    if let Some(dir) = state.rev_state_dir.clone() {
        let _ = tokio::time::timeout_at(deadline, async {
            let _ = state
                .sse_hub
                .catchup(&state.store, state.server_auth.read_authorizer())
                .await;
            let hub = Arc::clone(&state.sse_hub);
            let rev_epoch = state.rev_epoch.clone();
            let _ =
                tokio::task::spawn_blocking(move || hub.flush_checkpoint(&dir, &rev_epoch)).await;
        })
        .await;
    }
    serve_res
}

/// Handle to a spawned Unix-socket [`StoreHttpServer`].
pub struct StoreHttpUnixHandle {
    socket_path: PathBuf,
    server: StoreHttpServer,
    task: JoinHandle<io::Result<()>>,
}

impl StoreHttpUnixHandle {
    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.server.shutdown_token()
    }

    /// Signals graceful shutdown and awaits server exit.
    pub async fn shutdown(self) -> io::Result<()> {
        self.server.shutdown_token().cancel();
        self.task.await.map_err(io::Error::other)?
    }
}

/// Handle to a spawned [`StoreHttpServer`].
pub struct StoreHttpHandle {
    addr: SocketAddr,
    server: StoreHttpServer,
    task: JoinHandle<io::Result<()>>,
}

impl StoreHttpHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}{}", self.addr, self.server.config().base_path)
    }

    pub fn invalidate_acl(&self) {
        self.server.invalidate_acl();
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.server.shutdown_token()
    }

    /// Signals graceful shutdown and awaits server exit.
    pub async fn shutdown(self) -> io::Result<()> {
        self.server.shutdown_token().cancel();
        self.task.await.map_err(io::Error::other)?
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::{AuthContext, AuthScope, Principal, TokenGrant};
    use crate::device_auth_handlers::record_cloud_bootstrap_owner;
    use crate::handlers::CommitRequest;
    use crate::invites::{CreateInviteInput, RedeemInviteInput};
    use crate::rev_index::RevIndex;
    use crate::scoped_tokens::{
        full_store_members_table_spec, sync_revoked_members_after_commit,
    };
    use crate::sse::{drain_subscriber_once, SubscriberCursor};
    use crate::tailscale::{resolve_or_claim_tailscale_owner, TailscaleWhoisIdentity};
    use crate::traces::tests::fence_support::{
        decode_event, make_gate, make_state, peer_id, put_node, seed_member, Gate, HookBackend,
    };
    use axum::extract::{Extension, Path as AxumPath, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::Json;
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Node, Precondition, SqlVal, StoreEvent,
        StoreRead, StoreReadResult, StoreSubscription, StoreSyncMeta, TableSchema, TableSpec,
        WatchFilter,
    };
    use impromptu_store::{
        DeclarativePolicyEngine, MemoryBackend, ReadAuthContext, StoreReadFn, StoreSessionAuth,
        OMITTED_ACTOR,
    };
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum AclTrace {
        Invalidate {
            label: &'static str,
            epoch: u64,
            rev: Option<(bool, u64)>,
        },
        Event {
            label: &'static str,
            epoch: u64,
            matched: bool,
        },
        Marker(&'static str),
    }

    type InvalidateHook = Box<dyn Fn() + Send + Sync>;

    pub(crate) struct RecordingAcl {
        label: &'static str,
        hub: Mutex<Option<Arc<SseHub>>>,
        probe_meta: Mutex<Option<StoreSyncMeta>>,
        hidden: Mutex<BTreeSet<String>>,
        cache: Mutex<HashMap<String, bool>>,
        match_prefixes: Mutex<Vec<String>>,
        on_invalidate: Mutex<Option<InvalidateHook>>,
        on_event_gate: Mutex<Option<Gate>>,
        pub(crate) log: Arc<Mutex<Vec<AclTrace>>>,
    }

    impl RecordingAcl {
        pub(crate) fn new(label: &'static str) -> Self {
            Self::with_log(label, Arc::new(Mutex::new(Vec::new())))
        }

        pub(crate) fn with_log(label: &'static str, log: Arc<Mutex<Vec<AclTrace>>>) -> Self {
            Self {
                label,
                hub: Mutex::new(None),
                probe_meta: Mutex::new(None),
                hidden: Mutex::new(BTreeSet::new()),
                cache: Mutex::new(HashMap::new()),
                match_prefixes: Mutex::new(Vec::new()),
                on_invalidate: Mutex::new(None),
                on_event_gate: Mutex::new(None),
                log,
            }
        }

        pub(crate) fn attach_hub(&self, hub: Arc<SseHub>) {
            *self.hub.lock().unwrap() = Some(hub);
        }

        pub(crate) fn set_probe_meta(&self, meta: Option<StoreSyncMeta>) {
            *self.probe_meta.lock().unwrap() = meta;
        }

        pub(crate) fn set_match_prefixes(&self, prefixes: &[&str]) {
            *self.match_prefixes.lock().unwrap() =
                prefixes.iter().map(|s| (*s).to_string()).collect();
        }

        pub(crate) fn set_hidden(&self, ids: &[&str]) {
            *self.hidden.lock().unwrap() = ids.iter().map(|s| (*s).to_string()).collect();
        }

        pub(crate) fn prime_cached(&self, id: &str, allowed: bool) {
            self.cache.lock().unwrap().insert(id.to_string(), allowed);
        }

        pub(crate) fn check_cached(&self, id: &str) -> bool {
            let mut cache = self.cache.lock().unwrap();
            if let Some(&v) = cache.get(id) {
                return v;
            }
            let allowed = !self.hidden.lock().unwrap().contains(id);
            cache.insert(id.to_string(), allowed);
            allowed
        }

        pub(crate) fn set_on_invalidate(&self, cb: impl Fn() + Send + Sync + 'static) {
            *self.on_invalidate.lock().unwrap() = Some(Box::new(cb));
        }

        pub(crate) fn clear_log(&self) {
            self.log.lock().unwrap().clear();
        }

        pub(crate) fn invalidations(&self) -> Vec<(u64, Option<(bool, u64)>)> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter_map(|entry| match entry {
                    AclTrace::Invalidate { label, epoch, rev } if *label == self.label => {
                        Some((*epoch, *rev))
                    }
                    _ => None,
                })
                .collect()
        }
    }

    impl ReadAuthorizer for RecordingAcl {
        fn name(&self) -> &str {
            self.label
        }

        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(self.check_cached(&node.id))
        }

        fn on_event(&self, ev: &StoreEvent) -> bool {
            let matched = self
                .match_prefixes
                .lock()
                .unwrap()
                .iter()
                .any(|p| ev.target.contains(p));
            let epoch = self.hub.lock().unwrap().as_ref().map_or(0, |h| h.acl_epoch());
            self.log.lock().unwrap().push(AclTrace::Event {
                label: self.label,
                epoch,
                matched,
            });
            if matched {
                let gate = self.on_event_gate.lock().unwrap().take();
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    let _ = release.recv();
                }
            }
            matched
        }

        fn invalidate_all(&self) {
            self.cache.lock().unwrap().clear();
            let hub = self.hub.lock().unwrap().clone();
            let probe = self.probe_meta.lock().unwrap().clone();
            let epoch = hub.as_ref().map_or(0, |h| h.acl_epoch());
            let rev = match (hub.as_ref(), probe.as_ref()) {
                (Some(h), Some(m)) => Some(h.is_rev_caught_up(m)),
                _ => None,
            };
            if let Some(cb) = self.on_invalidate.lock().unwrap().as_ref() {
                cb();
            }
            self.log.lock().unwrap().push(AclTrace::Invalidate {
                label: self.label,
                epoch,
                rev,
            });
        }
    }

    type TraceLog = Arc<Mutex<Vec<AclTrace>>>;

    struct MetaBackend {
        inner: MemoryBackend,
        uid_override: Mutex<Option<String>>,
        schema_override: Mutex<Option<u64>>,
        head_cap: Mutex<Option<u64>>,
        fail_store_meta_commit: AtomicBool,
        log_member_query: Mutex<Option<TraceLog>>,
    }

    impl MetaBackend {
        fn new() -> Self {
            Self {
                inner: MemoryBackend::new(),
                uid_override: Mutex::new(None),
                schema_override: Mutex::new(None),
                head_cap: Mutex::new(None),
                fail_store_meta_commit: AtomicBool::new(false),
                log_member_query: Mutex::new(None),
            }
        }

        fn patch_meta(&self, m: &mut StoreSyncMeta) {
            if let Some(ref uid) = *self.uid_override.lock().unwrap() {
                m.store_uid = uid.clone();
            }
            if let Some(sv) = *self.schema_override.lock().unwrap() {
                m.schema_version = sv;
            }
            if let Some(cap) = *self.head_cap.lock().unwrap() {
                m.head_seq = cap;
            }
        }
    }

    impl StoreBackend for MetaBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
            if self.fail_store_meta_commit.load(Ordering::Acquire)
                && o.iter()
                    .any(|op| matches!(op, CommitOp::PutNode { id: Some(id), .. } if id == "store:meta"))
            {
                return Err(CommitError::Backend("injected store:meta failure".into()));
            }
            self.inner.commit(p, o)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let mut res = self.inner.read(req)?;
            match &mut res {
                StoreReadResult::SyncMeta(m) => self.patch_meta(m),
                StoreReadResult::Snapshot(snap) => {
                    let cap = *self.head_cap.lock().unwrap();
                    if let Some(ref uid) = *self.uid_override.lock().unwrap() {
                        snap.store_uid = uid.clone();
                    }
                    if let Some(sv) = *self.schema_override.lock().unwrap() {
                        snap.schema_version = sv;
                    }
                    if let Some(c) = cap {
                        snap.seq = c;
                    }
                    for item in &mut snap.results {
                        match item {
                            StoreReadResult::SyncMeta(m) => self.patch_meta(m),
                            StoreReadResult::Events(evs) => {
                                if let Some(c) = cap {
                                    evs.retain(|e| e.seq <= c);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            Ok(res)
        }
        fn try_read_table_spec(
            &self,
            s: &TableSpec,
            r: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if s.name == "store_members" && matches!(r, StoreRead::TableQuery { .. }) {
                if let Some(log) = self.log_member_query.lock().unwrap().as_ref() {
                    log.lock().unwrap().push(AclTrace::Marker("member_query"));
                }
            }
            self.inner.try_read_table_spec(s, r)
        }
        fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
            self.inner.prune_events_through(through_seq)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    fn make_auth_ctx(
        state: &AppState,
        principal: &str,
        scope: AuthScope,
        id_authz: Option<Arc<dyn ReadAuthorizer>>,
    ) -> AuthContext {
        let mut identity = peer_id(principal, scope);
        identity.read_authorizer = id_authz.clone();
        let mut sa = state.server_auth.clone();
        if let Some(a) = id_authz {
            let combined = compose_read_authorizers(sa.read_authorizer().cloned(), a);
            sa = sa.with_read_authorizer(combined);
        }
        let session = StoreSessionAuth::for_principal(sa, principal).unwrap();
        AuthContext {
            identity,
            session,
            scoped_store: None,
        }
    }

    #[tokio::test]
    async fn ec1_catchup_invalidates_before_epoch_and_rev_index_on_gaps_and_resets() {
        let be = Arc::new(MetaBackend::new());
        let store = Store::from_backend(Arc::clone(&be) as Arc<dyn StoreBackend>);
        let hub = Arc::new(SseHub::new(2, 2));
        let rec = Arc::new(RecordingAcl::new("srv"));
        rec.attach_hub(Arc::clone(&hub));
        rec.set_match_prefixes(&["acl:"]);
        let authz: Arc<dyn ReadAuthorizer> = rec.clone();

        // Contiguous initial catchup (reset_start_after == Some(0)) and contiguous delta: 0 calls.
        put_node(&be.inner, "n:1", &["doc"]);
        hub.catchup(&store, Some(&authz)).await.unwrap();
        put_node(&be.inner, "n:2", &["doc"]);
        hub.catchup(&store, Some(&authz)).await.unwrap();
        assert!(rec.invalidations().is_empty());
        assert_eq!(hub.acl_epoch(), 1);

        // (a) Ring-gap overflow (> capacity 2) with only non-ACL trailing events (!bumped).
        put_node(&be.inner, "acl:evicted", &["policy"]);
        put_node(&be.inner, "n:3", &["doc"]);
        put_node(&be.inner, "n:4", &["doc"]);
        let target = store.sync_meta().unwrap();
        rec.clear_log();
        rec.set_probe_meta(Some(target.clone()));
        rec.prime_cached("n:sec", true);
        rec.set_hidden(&["n:sec"]);
        hub.catchup(&store, Some(&authz)).await.unwrap();
        assert_eq!(hub.acl_epoch(), 2);
        assert_eq!(rec.invalidations(), vec![(1, Some((false, 1)))]);
        assert!(matches!(rec.log.lock().unwrap().first(), Some(AclTrace::Invalidate { .. })));
        assert!(!rec.check_cached("n:sec"));
        assert_eq!(hub.is_rev_caught_up(&target), (true, 2));

        // (b) Ring-gap overflow ending with a different ACL event (bumped == true).
        put_node(&be.inner, "acl:evicted2", &["policy"]);
        put_node(&be.inner, "n:5", &["doc"]);
        put_node(&be.inner, "acl:tail", &["policy"]);
        let target = store.sync_meta().unwrap();
        rec.clear_log();
        rec.set_probe_meta(Some(target.clone()));
        rec.prime_cached("n:sec", true);
        hub.catchup(&store, Some(&authz)).await.unwrap();
        assert_eq!(hub.acl_epoch(), 3);
        assert_eq!(rec.invalidations(), vec![(2, Some((false, 2)))]);
        {
            let entries = rec.log.lock().unwrap();
            assert!(matches!(entries.first(), Some(AclTrace::Invalidate { .. })));
            assert!(entries.iter().any(|e| matches!(e, AclTrace::Event { matched: true, .. })));
        }
        assert!(!rec.check_cached("n:sec"));

        // (c) as_of_seq < events_floor_seq prune (within capacity).
        let s_pruned = put_node(&be.inner, "acl:pruned", &["policy"]);
        put_node(&be.inner, "n:6", &["doc"]);
        be.prune_events_through(s_pruned).unwrap();
        let target = store.sync_meta().unwrap();
        rec.clear_log();
        rec.set_probe_meta(Some(target.clone()));
        hub.catchup(&store, Some(&authz)).await.unwrap();
        assert_eq!(hub.acl_epoch(), 4);
        assert_eq!(rec.invalidations(), vec![(3, Some((false, 3)))]);
        assert!(matches!(rec.log.lock().unwrap().first(), Some(AclTrace::Invalidate { .. })));

        // (d) seq_reset: store_uid change, schema_version change, and head_seq regression.
        let mut expected_ep = 4u64;
        *be.uid_override.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        for step in 0..3 {
            if step == 1 {
                *be.schema_override.lock().unwrap() = Some(target.schema_version + 1);
            } else if step == 2 {
                *be.head_cap.lock().unwrap() = Some(target.head_seq - 1);
            }
            let m = store.sync_meta().unwrap();
            rec.clear_log();
            rec.set_probe_meta(Some(m.clone()));
            let watch_rx = hub.subscribe_acl_epoch();
            rec.set_on_invalidate(move || {
                assert_eq!(*watch_rx.borrow(), expected_ep);
            });
            hub.catchup(&store, Some(&authz)).await.unwrap();
            assert_eq!(rec.invalidations(), vec![(expected_ep, Some((false, expected_ep)))]);
            expected_ep += 1;
            assert_eq!(hub.acl_epoch(), expected_ep);
            assert_eq!(hub.is_rev_caught_up(&m), (true, expected_ep));
        }

        // (d2) Ring-gap with authorizer: None preserves unchanged acl_epoch bump rule.
        let hub_none = Arc::new(SseHub::new(2, 2));
        let be_n = Arc::new(MemoryBackend::new());
        let store_n = Store::from_backend(Arc::clone(&be_n) as Arc<dyn StoreBackend>);
        put_node(be_n.as_ref(), "n:0", &["doc"]);
        hub_none.catchup(&store_n, None).await.unwrap();
        for i in 1..=4 {
            put_node(be_n.as_ref(), &format!("n:{i}"), &["doc"]);
        }
        hub_none.catchup(&store_n, None).await.unwrap();
        assert_eq!(hub_none.acl_epoch(), 1);

        // (e) Uninitialized first catchup with reset_start_after > Some(0): invalidates, no bump.
        let be_u = Arc::new(MemoryBackend::new());
        let store_u = Store::from_backend(Arc::clone(&be_u) as Arc<dyn StoreBackend>);
        for i in 0..4 {
            put_node(be_u.as_ref(), &format!("u:{i}"), &["doc"]);
        }
        let hub_u = Arc::new(SseHub::new(2, 2));
        let rec_u = Arc::new(RecordingAcl::new("uninit"));
        rec_u.attach_hub(Arc::clone(&hub_u));
        let meta_u = store_u.sync_meta().unwrap();
        rec_u.set_probe_meta(Some(meta_u.clone()));
        let authz_u: Arc<dyn ReadAuthorizer> = rec_u.clone();
        hub_u.catchup(&store_u, Some(&authz_u)).await.unwrap();
        assert_eq!(rec_u.invalidations(), vec![(1, Some((false, 1)))]);
        assert_eq!(hub_u.acl_epoch(), 1);
        assert_eq!(hub_u.is_rev_caught_up(&meta_u), (true, 1));

        // Checkpoint-initialized catchup with reset_start_after <= as_of_seq: 0 invalidations.
        let cp_meta = StoreSyncMeta {
            head_seq: meta_u.head_seq - 1,
            ..meta_u.clone()
        };
        let cp_idx = RevIndex::fresh_at(&cp_meta, RevIndexLimits::default());
        let hub_cp = Arc::new(SseHub::with_rev_state(2, 2, 5, Vec::new(), cp_meta.head_seq, cp_idx));
        let rec_cp = Arc::new(RecordingAcl::new("cp"));
        rec_cp.attach_hub(Arc::clone(&hub_cp));
        let authz_cp: Arc<dyn ReadAuthorizer> = rec_cp.clone();
        hub_cp.catchup(&store_u, Some(&authz_cp)).await.unwrap();
        assert!(rec_cp.invalidations().is_empty());
        assert_eq!(hub_cp.acl_epoch(), 5);
        // Also verify checkpointed boot with reset_start_after == as_of_seq: 0 invalidations.
        let cp_eq_meta = StoreSyncMeta {
            head_seq: meta_u.head_seq - 2,
            ..meta_u.clone()
        };
        let cp_eq_idx = RevIndex::fresh_at(&cp_eq_meta, RevIndexLimits::default());
        let hub_eq =
            Arc::new(SseHub::with_rev_state(2, 2, 5, Vec::new(), cp_eq_meta.head_seq, cp_eq_idx));
        let rec_eq = Arc::new(RecordingAcl::new("cp-eq"));
        rec_eq.attach_hub(Arc::clone(&hub_eq));
        let authz_eq: Arc<dyn ReadAuthorizer> = rec_eq.clone();
        hub_eq.catchup(&store_u, Some(&authz_eq)).await.unwrap();
        assert!(rec_eq.invalidations().is_empty());
        assert_eq!(hub_eq.acl_epoch(), 5);
    }

    #[tokio::test]
    async fn ec2_commit_orders_on_event_before_epoch_bump_and_member_sync() {
        let be = Arc::new(MetaBackend::new());
        seed_member(&be.inner, "human:alice", "owner", "active");
        seed_member(&be.inner, "human:bob", "admin", "active");
        let log = Arc::new(Mutex::new(Vec::new()));
        let srv = Arc::new(RecordingAcl::with_log("srv", Arc::clone(&log)));
        let id_acl = Arc::new(RecordingAcl::with_log("id", Arc::clone(&log)));
        srv.set_match_prefixes(&["acl:", "store_members"]);
        id_acl.set_match_prefixes(&["acl:", "store_members"]);
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, srv.clone());
        srv.attach_hub(Arc::clone(&state.sse_hub));
        id_acl.attach_hub(Arc::clone(&state.sse_hub));
        *be.log_member_query.lock().unwrap() = Some(Arc::clone(&log));
        let auth = make_auth_ctx(&state, "human:alice", AuthScope::Owner, Some(id_acl.clone()));

        // Multi-op non-store_members commit with two ACL events: both authorizers observe both
        // events at pre-commit epoch 1, then record_acl_events bumps once to 2.
        let req = CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("acl:one".into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("acl:two".into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
            ],
            ..Default::default()
        };
        let resp = handle_commit(
            State(state.clone()),
            Extension(auth.clone()),
            HeaderMap::new(),
            Ok(Json(req)),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(state.sse_hub.acl_epoch(), 2);
        {
            let entries = log.lock().unwrap();
            let evs: Vec<_> = entries
                .iter()
                .filter_map(|e| match e {
                    AclTrace::Event { label, epoch, matched } => Some((*label, *epoch, *matched)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                evs,
                vec![("srv", 1, true), ("srv", 1, true), ("id", 1, true), ("id", 1, true)]
            );
        }
        assert!(srv.invalidations().is_empty());

        // store_members demotion (admin -> member): both authorizers observe on_event at epoch 2
        // before record_acl_events (-> 3) and before sync_revoked_members_after_commit (invalidate
        // at 3 -> bump to 4 -> member_query).
        log.lock().unwrap().clear();
        let demote_vals = BTreeMap::from([
            ("principal".into(), SqlVal::Text("human:bob".into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text("member".into())),
            ("status".into(), SqlVal::Text("active".into())),
            ("invited_by".into(), SqlVal::Null),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(2)),
        ]);
        let demote = CommitRequest {
            ops: vec![CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                values: demote_vals,
                actor: "human:alice".into(),
                silent: false,
            }],
            ..Default::default()
        };
        let resp = handle_commit(
            State(state.clone()),
            Extension(auth),
            HeaderMap::new(),
            Ok(Json(demote)),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let entries = log.lock().unwrap().clone();
        let first_inv = entries
            .iter()
            .position(|e| matches!(e, AclTrace::Invalidate { .. }))
            .expect("sync_revoked_members_after_commit must invalidate");
        let last_ev = entries
            .iter()
            .rposition(|e| matches!(e, AclTrace::Event { .. }))
            .expect("on_event must fire");
        assert!(last_ev < first_inv, "on_event must precede sync invalidate: {entries:?}");
        let evs: Vec<_> = entries
            .iter()
            .filter_map(|e| match e {
                AclTrace::Event { label, epoch, matched } => Some((*label, *epoch, *matched)),
                _ => None,
            })
            .collect();
        assert_eq!(evs, vec![("srv", 2, true), ("id", 2, true)]);
        assert_eq!(srv.invalidations(), vec![(3, None)]);
        assert_eq!(state.sse_hub.acl_epoch(), 4);
        assert!(
            entries[first_inv + 1..].contains(&AclTrace::Marker("member_query")),
            "sync roster query must follow invalidate: {entries:?}"
        );

        // Direct sync_revoked_members_after_commit: unrelated event is a no-op; store_members
        // event invalidates strictly before bumping acl_epoch.
        log.lock().unwrap().clear();
        let unrelated = StoreEvent {
            seq: 90,
            kind: "node.put".into(),
            target: "node:n:1".into(),
            actor: "human:alice".into(),
            payload: json!({}),
            created_at: 1,
            client_op_id: None,
        };
        sync_revoked_members_after_commit(&state, &[unrelated]);
        assert!(srv.invalidations().is_empty());
        assert_eq!(state.sse_hub.acl_epoch(), 4);

        let member_ev = StoreEvent {
            seq: 91,
            kind: "table.put".into(),
            target: "table:store_members:human:bob".into(),
            actor: "human:alice".into(),
            payload: json!({ "table": "store_members", "pk": "human:bob" }),
            created_at: 2,
            client_op_id: None,
        };
        sync_revoked_members_after_commit(&state, &[member_ev]);
        assert_eq!(srv.invalidations(), vec![(4, None)]);
        assert_eq!(state.sse_hub.acl_epoch(), 5);
    }

    #[tokio::test]
    async fn ec3_direct_bump_sites_invalidate_before_epoch_increment() {
        // 1. handle_revoke_member with has_members == true: invalidates before cleanup_res
        // (observed via ScopedTokenStore clock) and again at the single acl_epoch bump.
        for has_members in [true, false] {
            let be = Arc::new(MemoryBackend::new());
            if has_members {
                seed_member(be.as_ref(), "human:alice", "owner", "active");
                seed_member(be.as_ref(), "human:bob", "member", "active");
            }
            let log = Arc::new(Mutex::new(Vec::new()));
            let rec = Arc::new(RecordingAcl::with_log("srv", Arc::clone(&log)));
            let mut state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, rec.clone());
            let uid = state.store.sync_meta().unwrap().store_uid;
            let log_c = Arc::clone(&log);
            let hub_c = Arc::clone(&state.sse_hub);
            let cleanup_epochs = Arc::new(Mutex::new(Vec::new()));
            let ce = Arc::clone(&cleanup_epochs);
            state.scoped_tokens = ScopedTokenStore::in_memory_with_clock(
                "inst_rev",
                &uid,
                ScopedTokenConfig::default(),
                Arc::new(move || {
                    ce.lock().unwrap().push(hub_c.acl_epoch());
                    log_c.lock().unwrap().push(AclTrace::Marker("cleanup"));
                    epoch_now_ms()
                }),
            )
            .unwrap();
            rec.attach_hub(Arc::clone(&state.sse_hub));
            rec.prime_cached("n:doc", true);
            rec.set_hidden(&["n:doc"]);
            let auth = make_auth_ctx(&state, "human:alice", AuthScope::Owner, None);
            let resp = handle_revoke_member(
                State(state.clone()),
                Extension(auth),
                AxumPath("human:bob".into()),
            )
            .await
            .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(state.sse_hub.acl_epoch(), 2);
            assert_eq!(*cleanup_epochs.lock().unwrap(), vec![1]);
            assert!(!rec.check_cached("n:doc"));
            let inv = AclTrace::Invalidate {
                label: "srv",
                epoch: 1,
                rev: None,
            };
            let expected = if has_members {
                vec![inv.clone(), AclTrace::Marker("cleanup"), inv]
            } else {
                vec![AclTrace::Marker("cleanup"), inv]
            };
            assert_eq!(*log.lock().unwrap(), expected, "has_members={has_members}");
        }

        // 2. Invite redemption (both store_members commit and set_multi_user Ok(true)).
        let be = Arc::new(MemoryBackend::new());
        let rec = Arc::new(RecordingAcl::new("srv"));
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, rec.clone());
        rec.attach_hub(Arc::clone(&state.sse_hub));
        let inv = state
            .invites
            .create_invite(CreateInviteInput {
                role: "owner".into(),
                ttl_secs: 300,
                max_uses: 1,
                allowed_domain: None,
                bound_principal: None,
                label: None,
                base_url: None,
                created_by: "human:alice".into(),
            })
            .unwrap();
        rec.prime_cached("n:doc", true);
        rec.set_hidden(&["n:doc"]);
        state
            .invites
            .redeem_invite(
                &state,
                RedeemInviteInput {
                    raw_invite: &inv.invite_token,
                    raw_principal: "human:alice",
                    expected_store_uid: None,
                    verified_email_domain: None,
                    external_identity: None,
                    requested_mode: None,
                    requested_ttl_secs: None,
                    profile: &std::collections::BTreeMap::new(),
                },
            )
            .unwrap();
        assert_eq!(rec.invalidations(), vec![(1, None)]);
        assert_eq!(state.sse_hub.acl_epoch(), 2);
        assert!(!rec.check_cached("n:doc"));

        // 3. Cloud bootstrap (store_members commit at epoch 1; store:meta is no longer written).
        let be = Arc::new(MetaBackend::new());
        let rec = Arc::new(RecordingAcl::new("srv"));
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, rec.clone());
        rec.attach_hub(Arc::clone(&state.sse_hub));
        be.fail_store_meta_commit.store(true, Ordering::Release);
        rec.prime_cached("n:doc", true);
        rec.set_hidden(&["n:doc"]);
        record_cloud_bootstrap_owner(&state, "human:alice").unwrap();
        assert_eq!(rec.invalidations(), vec![(1, None)]);
        assert_eq!(state.sse_hub.acl_epoch(), 2);
        assert!(!rec.check_cached("n:doc"));

        // 4. Tailscale first-owner claim (commit at epoch 1, set_multi_user Ok(true) at 2).
        let be = Arc::new(MemoryBackend::new());
        let rec = Arc::new(RecordingAcl::new("srv"));
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, rec.clone());
        state
            .store
            .commit_as(
                &impromptu_core::state::Caller::store(),
                &[],
                &[impromptu_core::state::CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: "human:alice".into(),
                    body: serde_json::json!({
                        "display_name": "Alice Saved",
                        "bio": "Keep me",
                    }),
                }],
            )
            .unwrap();
        rec.attach_hub(Arc::clone(&state.sse_hub));
        rec.prime_cached("n:doc", true);
        rec.set_hidden(&["n:doc"]);
        let whois = TailscaleWhoisIdentity {
            login_name: "alice@example.com".into(),
            display_name: Some("Alice".into()),
            user_id: Some(1),
            node_id: Some(2),
            node_stable_id: None,
            node_name: None,
            tags: Vec::new(),
        };
        resolve_or_claim_tailscale_owner(&state, &whois).unwrap();
        let claimed = crate::scoped_tokens::read_live_node(be.as_ref(), "human:alice")
            .unwrap()
            .expect("claimed human:alice node");
        assert_eq!(claimed.body["display_name"], "Alice Saved");
        assert_eq!(claimed.body["bio"], "Keep me");
        assert_eq!(claimed.body["tailscale_login"], "alice@example.com");
        assert_eq!(rec.invalidations(), vec![(1, None)]);
        assert_eq!(state.sse_hub.acl_epoch(), 2);
        assert!(!rec.check_cached("n:doc"));
        // Second claim when already pinned does not bump or invalidate.
        resolve_or_claim_tailscale_owner(&state, &whois).unwrap();
        assert_eq!(rec.invalidations().len(), 1);
        assert_eq!(state.sse_hub.acl_epoch(), 2);

        // 5. authorizer: None parity for StoreHttpServer::invalidate_acl and cloud bootstrap.
        let be = Arc::new(MemoryBackend::new());
        be.ensure_table_spec(&full_store_members_table_spec()).unwrap();
        let auth = Arc::new(DigestTokenAuthBackend::new("inst_none"));
        auth.insert(
            "tok",
            TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
        )
        .unwrap();
        let server = StoreHttpServer::builder(be)
            .auth_backend(auth)
            .build()
            .unwrap();
        assert_eq!(server.state.sse_hub.acl_epoch(), 1);
        server.invalidate_acl();
        assert_eq!(server.state.sse_hub.acl_epoch(), 2);
        record_cloud_bootstrap_owner(&server.state, "human:alice").unwrap();
        assert_eq!(server.state.sse_hub.acl_epoch(), 3);
    }

    #[tokio::test]
    async fn ec4_sse_drain_invalidates_identity_authorizer_before_send_resync() {
        let be = Arc::new(MemoryBackend::new());
        seed_member(be.as_ref(), "human:alice", "member", "active");
        let srv = Arc::new(RecordingAcl::new("srv"));
        let id_acl = Arc::new(RecordingAcl::new("id"));
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, srv.clone());
        let base = state
            .sse_hub
            .catchup(&state.store, state.server_auth.read_authorizer())
            .await
            .unwrap();
        let auth = make_auth_ctx(&state, "human:alice", AuthScope::Peer, Some(id_acl.clone()));
        let mut sub = SubscriberCursor {
            cursor: base.head_seq,
            expected_uid: base.store_uid,
            expected_schema: base.schema_version,
            acl_epoch: state.sse_hub.acl_epoch(),
            cache: HashMap::new(),
            identity: auth.identity.clone(),
            scoped_store: None,
            scope_epoch_rx: None,
            revoke_token: None,
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        // Unchanged acl_epoch: 0 invalidations.
        assert!(
            drain_subscriber_once(&state, &auth.session.read_policy(), &[], &[], None, &mut sub, &tx)
                .await
        );
        assert!(id_acl.invalidations().is_empty());

        // Bump acl_epoch: invalidate_all runs while tx is still empty (strictly before send_resync).
        let tx_probe = tx.clone();
        id_acl.attach_hub(Arc::clone(&state.sse_hub));
        id_acl.set_on_invalidate(move || {
            assert_eq!(tx_probe.capacity(), 4, "resync must not be queued before invalidate_all");
        });
        id_acl.prime_cached("n:sec", true);
        id_acl.set_hidden(&["n:sec"]);
        state.sse_hub.bump_acl_epoch();
        assert!(
            drain_subscriber_once(&state, &auth.session.read_policy(), &[], &[], None, &mut sub, &tx)
                .await
        );
        assert_eq!(id_acl.invalidations(), vec![(2, None)]);
        assert!(!id_acl.check_cached("n:sec"));
        let (name, _, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!(name, "resync");
        assert_eq!(data["reason"], "acl_changed");
    }

    #[derive(Clone, Copy)]
    enum SnapshotGapMode {
        Normal,
        EmptyEvents,
        DropFirst,
        KeepFirst,
        BumpHead(u64),
    }

    struct SnapshotGapBackend {
        inner: MemoryBackend,
        mode: Mutex<SnapshotGapMode>,
        node_reads: AtomicUsize,
        snapshot_reads: AtomicUsize,
    }

    impl SnapshotGapBackend {
        fn new() -> Self {
            Self {
                inner: MemoryBackend::new(),
                mode: Mutex::new(SnapshotGapMode::Normal),
                node_reads: AtomicUsize::new(0),
                snapshot_reads: AtomicUsize::new(0),
            }
        }

        fn set_mode(&self, mode: SnapshotGapMode) {
            *self.mode.lock().unwrap() = mode;
        }
        fn reset_reads(&self) {
            self.node_reads.store(0, Ordering::Release);
            self.snapshot_reads.store(0, Ordering::Release);
        }
        fn reads(&self) -> (usize, usize) {
            (self.node_reads.load(Ordering::Acquire), self.snapshot_reads.load(Ordering::Acquire))
        }
    }

    impl StoreBackend for SnapshotGapBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(p, o)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Node { .. } => {
                    self.node_reads.fetch_add(1, Ordering::AcqRel);
                }
                StoreRead::Snapshot { .. } => {
                    self.snapshot_reads.fetch_add(1, Ordering::AcqRel);
                }
                _ => {}
            }
            let mut res = self.inner.read(req)?;
            let mode = *self.mode.lock().unwrap();
            if let StoreReadResult::Snapshot(snap) = &mut res {
                if let SnapshotGapMode::BumpHead(head) = mode {
                    snap.seq = head;
                }
                for item in &mut snap.results {
                    match (mode, item) {
                        (SnapshotGapMode::BumpHead(head), StoreReadResult::SyncMeta(m)) => {
                            m.head_seq = head;
                        }
                        (SnapshotGapMode::EmptyEvents, StoreReadResult::Events(evs)) => {
                            evs.clear();
                        }
                        (SnapshotGapMode::DropFirst, StoreReadResult::Events(evs)) => {
                            if !evs.is_empty() {
                                evs.remove(0);
                            }
                        }
                        (SnapshotGapMode::KeepFirst, StoreReadResult::Events(evs)) => {
                            evs.truncate(1);
                        }
                        _ => {}
                    }
                }
            }
            Ok(res)
        }
        fn try_read_table_spec(
            &self,
            s: &TableSpec,
            r: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(s, r)
        }
        fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
            self.inner.prune_events_through(through_seq)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    /// Emits a `note.ping` whose `payload.id` is `note.pub` (matching
    /// `WatchFilter::include_prefixes = ["note."]`, which inspects `target`,
    /// `payload.id`, and `payload.node_id`, not `kind`) while targeting `target`
    /// so `node.*` mutations on `doc-1` / `missing-thr` stay unmatched.
    fn emit_note(backend: &dyn StoreBackend, target: &str, mut payload: Value) -> u64 {
        payload.as_object_mut().unwrap().insert("id".into(), json!("note.pub"));
        let op = CommitOp::EmitEvent {
            kind: "note.ping".into(),
            actor: "human:alice".into(),
            target: target.into(),
            payload,
        };
        backend.commit(&[], &[op]).unwrap().events.last().unwrap().seq
    }

    fn note_filter() -> WatchFilter {
        WatchFilter { include_prefixes: vec!["note.".into()], ..Default::default() }
            .normalized()
            .unwrap()
    }

    fn make_sub(
        state: &AppState,
        meta: &StoreSyncMeta,
        auth: &AuthContext,
        cursor: u64,
    ) -> SubscriberCursor {
        SubscriberCursor {
            cursor,
            expected_uid: meta.store_uid.clone(),
            expected_schema: meta.schema_version,
            acl_epoch: state.sse_hub.acl_epoch(),
            cache: HashMap::new(),
            identity: auth.identity.clone(),
            scoped_store: None,
            scope_epoch_rx: None,
            revoke_token: None,
        }
    }

    fn event_count(rec: &RecordingAcl) -> usize {
        rec.log
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, AclTrace::Event { label, .. } if *label == rec.label))
            .count()
    }

    async fn catchup_hub(state: &AppState) -> StoreSyncMeta {
        state.sse_hub.catchup(&state.store, state.server_auth.read_authorizer()).await.unwrap()
    }

    async fn drain_note_seqs(
        state: &AppState,
        auth: &AuthContext,
        filter: &WatchFilter,
        sub: &mut SubscriberCursor,
    ) -> Vec<u64> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let pol = auth.session.read_policy();
        assert!(drain_subscriber_once(state, &pol, &[], &[], Some(filter), sub, &tx).await);
        drop(tx);
        let mut seqs = Vec::new();
        while let Some(item) = rx.recv().await {
            let (name, id, _) = decode_event(item.unwrap()).await;
            assert_eq!(name, "store_event");
            seqs.push(id.unwrap());
        }
        seqs
    }

    #[tokio::test]
    async fn sse_unmatched_node_events_evict_cache_and_skip_empty_cache_repass() {
        let be = Arc::new(SnapshotGapBackend::new());
        seed_member(&be.inner, "human:alice", "owner", "active");
        seed_member(&be.inner, "human:bob", "member", "active");
        let srv = Arc::new(RecordingAcl::new("srv"));
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, srv.clone());
        put_node(&be.inner, "doc-1", &["doc"]);
        put_node(&be.inner, "note.pub", &["doc"]);
        let base = catchup_hub(&state).await;
        let auth = make_auth_ctx(&state, "human:bob", AuthScope::Peer, None);
        let filter = note_filter();
        let mut sub = make_sub(&state, &base, &auth, base.head_seq);

        // Empty cache + all-unmatched batch returns early with 0 extra on_event calls and 0 reads.
        put_node(&be.inner, "doc-other", &["doc"]);
        put_node(&be.inner, "doc-other2", &["doc"]);
        catchup_hub(&state).await;
        srv.clear_log();
        be.reset_reads();
        assert!(drain_note_seqs(&state, &auth, &filter, &mut sub).await.is_empty());
        assert_eq!(event_count(&srv), 2, "pre-pass only when cache is empty");
        assert_eq!(be.reads(), (0, 0));
        assert!(sub.cache.is_empty());

        // Prime cache with doc-1=true, note.pub=true, and an absent marker for missing-thr.
        let s_prime = emit_note(&be.inner, "doc-1", json!({ "thread_id": "missing-thr" }));
        let s_pub = emit_note(&be.inner, "note.pub", json!({}));
        catchup_hub(&state).await;
        assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_prime, s_pub]);
        assert_eq!(sub.cache.get("doc-1"), Some(&true));
        assert_eq!(sub.cache.get("note.pub"), Some(&true));
        assert!(sub.cache.keys().any(|k| k.ends_with("missing-thr")));

        // Cross-batch all-unmatched node.put evicts doc-1 and missing-thr with 0 Node/Snapshot reads.
        put_node(&be.inner, "doc-1", &["doc", "visibility:private"]);
        put_node(&be.inner, "missing-thr", &["doc", "visibility:private"]);
        catchup_hub(&state).await;
        be.reset_reads();
        assert!(drain_note_seqs(&state, &auth, &filter, &mut sub).await.is_empty());
        assert_eq!(be.reads(), (0, 0));
        assert!(!sub.cache.contains_key("doc-1"));
        assert!(!sub.cache.keys().any(|k| k.ends_with("missing-thr")));
        assert_eq!(sub.cache.get("note.pub"), Some(&true));

        // Subsequent matched pings to doc-1, thread_id=doc-1, and thread_id=missing-thr are hidden.
        emit_note(&be.inner, "doc-1", json!({}));
        emit_note(&be.inner, "note.pub", json!({ "thread_id": "doc-1" }));
        emit_note(&be.inner, "note.pub", json!({ "thread_id": "missing-thr" }));
        let s_sib1 = emit_note(&be.inner, "note.pub", json!({}));
        catchup_hub(&state).await;
        assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_sib1]);
        assert_eq!(sub.cache.get("doc-1"), Some(&false));

        // Same-batch private -> public evicts stale false so next ping is delivered.
        put_node(&be.inner, "doc-1", &["doc"]);
        let s_reopen = emit_note(&be.inner, "doc-1", json!({}));
        catchup_hub(&state).await;
        assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_reopen]);
        assert_eq!(sub.cache.get("doc-1"), Some(&true));

        // Also verify same-batch public -> private, owner_only, and DeleteNode hide following ping.
        for tags in [&["doc", "visibility:private"][..], &["doc", "visibility:owner_only"][..]] {
            put_node(&be.inner, "doc-1", tags);
            emit_note(&be.inner, "doc-1", json!({}));
            let s_sib = emit_note(&be.inner, "note.pub", json!({}));
            catchup_hub(&state).await;
            assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_sib]);
            put_node(&be.inner, "doc-1", &["doc"]);
            let s_ok = emit_note(&be.inner, "doc-1", json!({}));
            catchup_hub(&state).await;
            assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_ok]);
        }
        let del = CommitOp::DeleteNode { id: "doc-1".into(), actor: "human:alice".into() };
        be.inner.commit(&[], &[del]).unwrap();
        emit_note(&be.inner, "doc-1", json!({}));
        let s_sib3 = emit_note(&be.inner, "note.pub", json!({}));
        catchup_hub(&state).await;
        assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_sib3]);
    }

    #[tokio::test]
    async fn sse_heartbeat_duplicate_observe_and_acl_changed_precedence() {
        let be = Arc::new(MemoryBackend::new());
        seed_member(be.as_ref(), "human:alice", "owner", "active");
        seed_member(be.as_ref(), "human:bob", "member", "active");
        let engine = Arc::new(DeclarativePolicyEngine::new());
        let state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, engine.read_authorizer());
        put_node(be.as_ref(), "note.pub", &["doc"]);
        // Warm the policy bundle cache before observing agent:hb v1 so principal tags are tracked.
        let rf = |req| be.read(req);
        assert!(!state.server_auth.read_authorizer().unwrap().enforces_rbac(Some(&rf)).unwrap());
        let id_engine = Arc::new(DeclarativePolicyEngine::new());
        let id_authz = id_engine.read_authorizer();
        assert!(!id_authz.enforces_rbac(Some(&rf)).unwrap());
        let v1_ev = be
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:hb".into()),
                    tags: vec!["agent".into(), "status:idle".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                }],
            )
            .unwrap()
            .events
            .pop()
            .unwrap();
        assert!(id_authz.on_event(&v1_ev));
        let base = catchup_hub(&state).await;
        let auth = make_auth_ctx(&state, "human:bob", AuthScope::Peer, Some(id_authz));
        let filter = note_filter();
        let mut sub = make_sub(&state, &base, &auth, base.head_seq);
        sub.cache.insert("keep:key".into(), true);
        let ep_before = state.sse_hub.acl_epoch();

        // Unchanged-auth-tag agent:hb v2 and v3 (seq > 0) + matched note.ping:
        // pre-pass + filter_watch_events re-observation must not resync or clear cache.
        put_node(be.as_ref(), "agent:hb", &["agent", "status:busy"]);
        put_node(be.as_ref(), "agent:hb", &["agent", "status:idle"]);
        let s_ping = emit_note(be.as_ref(), "note.pub", json!({ "n": 1 }));
        catchup_hub(&state).await;
        assert_eq!(state.sse_hub.acl_epoch(), ep_before);
        assert_eq!(drain_note_seqs(&state, &auth, &filter, &mut sub).await, vec![s_ping]);
        assert_eq!(sub.cache.get("keep:key"), Some(&true));
        assert_eq!(sub.cache.get("note.pub"), Some(&true));

        // ACL-invalidating event in a batch with a later matched event must emit resync,
        // never silently delivering the post-ACL matched event.
        let be2 = Arc::new(MemoryBackend::new());
        seed_member(be2.as_ref(), "human:bob", "member", "active");
        let (state2, id_acl) = make_gap_acl_fixture(Arc::clone(&be2) as Arc<dyn StoreBackend>);
        put_node(be2.as_ref(), "note.pub", &["doc"]);
        let base2 = catchup_hub(&state2).await;
        put_node(be2.as_ref(), "acl:flip", &["policy"]);
        let s_after = emit_note(be2.as_ref(), "note.pub", json!({ "post": true }));
        catchup_hub(&state2).await;
        let auth2 = make_auth_ctx(&state2, "human:bob", AuthScope::Peer, Some(id_acl));
        let mut sub2 = make_sub(&state2, &base2, &auth2, base2.head_seq);
        sub2.cache.insert("note.pub".into(), true);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let pol2 = auth2.session.read_policy();
        assert!(drain_subscriber_once(&state2, &pol2, &[], &[], Some(&filter), &mut sub2, &tx).await);
        drop(tx);
        let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((name.as_str(), id), ("resync", Some(s_after)));
        assert_eq!(data["reason"], "acl_changed");
        assert!(rx.recv().await.is_none() && sub2.cache.is_empty());
    }

    #[tokio::test]
    async fn sse_all_resync_branches_invalidate_before_send_and_guard_dropped_rx() {
        #[derive(Clone, Copy, Debug)]
        enum Case {
            EpochChanged,
            Ahead,
            BehindRingGap,
            BehindSnapGap,
            BehindEmptyEvs,
            BehindFirstSeqGap,
            HitStoreChanged,
            HitSchemaChanged,
            FilteredAclJump,
        }
        let cases = [
            Case::EpochChanged,
            Case::Ahead,
            Case::BehindRingGap,
            Case::BehindSnapGap,
            Case::BehindEmptyEvs,
            Case::BehindFirstSeqGap,
            Case::HitStoreChanged,
            Case::HitSchemaChanged,
            Case::FilteredAclJump,
        ];
        let filter = note_filter();
        let mut failures = Vec::new();
        for case in cases {
            for drop_rx in [false, true] {
                let be = Arc::new(SnapshotGapBackend::new());
                seed_member(&be.inner, "human:alice", "owner", "active");
                seed_member(&be.inner, "human:bob", "member", "active");
                let srv = Arc::new(RecordingAcl::new("srv"));
                let id_acl = Arc::new(RecordingAcl::new("id"));
                let mut state = make_state(Arc::clone(&be) as Arc<dyn StoreBackend>, srv);
                state.sse_hub = Arc::new(SseHub::new(2, 10));
                id_acl.attach_hub(Arc::clone(&state.sse_hub));

                // Seed doc-1 (public) and note.pub, then advance past ring cap 2 while flipping
                // doc-1 private inside the gap (one catchup per 2 events avoids rev_skip bumps).
                put_node(&be.inner, "doc-1", &["doc"]);
                put_node(&be.inner, "note.pub", &["doc"]);
                let s_base = catchup_hub(&state).await.head_seq;
                put_node(&be.inner, "acl:first", &["doc"]);
                put_node(&be.inner, "doc-1", &["doc", "visibility:private"]);
                catchup_hub(&state).await;
                put_node(&be.inner, "pad:1", &["doc"]);
                put_node(&be.inner, "pad:2", &["doc"]);
                let meta = catchup_hub(&state).await;

                let auth =
                    make_auth_ctx(&state, "human:bob", AuthScope::Peer, Some(id_acl.clone()));
                let mut sub = make_sub(&state, &meta, &auth, s_base);
                let mut expected_head = meta.head_seq;
                let expected_reason = match case {
                    Case::EpochChanged => {
                        sub.expected_uid = "old-uid".into();
                        sub.expected_schema = meta.schema_version + 7;
                        state.sse_hub.bump_acl_epoch();
                        "acl_changed"
                    }
                    Case::Ahead => {
                        sub.cursor = meta.head_seq + 5;
                        "cursor_ahead"
                    }
                    Case::BehindRingGap => {
                        state.sse_hub.advance_floor(s_base + 1);
                        "gap_exceeded"
                    }
                    Case::BehindSnapGap => {
                        expected_head = s_base + 20;
                        be.set_mode(SnapshotGapMode::BumpHead(expected_head));
                        "gap_exceeded"
                    }
                    Case::BehindEmptyEvs => {
                        be.set_mode(SnapshotGapMode::EmptyEvents);
                        "gap_exceeded"
                    }
                    Case::BehindFirstSeqGap => {
                        be.set_mode(SnapshotGapMode::DropFirst);
                        "gap_exceeded"
                    }
                    Case::HitStoreChanged => {
                        sub.cursor = meta.head_seq;
                        sub.expected_uid = "old-uid".into();
                        "store_changed"
                    }
                    Case::HitSchemaChanged => {
                        sub.cursor = meta.head_seq;
                        sub.expected_schema = meta.schema_version + 1;
                        "schema_changed"
                    }
                    Case::FilteredAclJump => {
                        // KeepFirst yields only acl:first (covered_through < meta.head_seq);
                        // RecordingAcl does not clear its cache in on_event.
                        id_acl.set_match_prefixes(&["acl:"]);
                        be.set_mode(SnapshotGapMode::KeepFirst);
                        "acl_changed"
                    }
                };

                sub.cache.insert("doc-1".into(), true);
                sub.cache.insert("note.pub".into(), true);
                id_acl.prime_cached("doc-sec", true);
                id_acl.set_hidden(&["doc-sec"]);
                id_acl.clear_log();
                be.reset_reads();
                let pre = (sub.cursor, sub.expected_uid.clone(), sub.expected_schema, sub.acl_epoch);
                let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                let tx_probe = tx.clone();
                id_acl.set_on_invalidate(move || {
                    assert_eq!(
                        tx_probe.capacity(),
                        4,
                        "{case:?} drop_rx={drop_rx}: resync queued before invalidate_all"
                    );
                });
                let pol = auth.session.read_policy();
                if drop_rx {
                    drop(rx);
                    let ok =
                        drain_subscriber_once(&state, &pol, &[], &[], Some(&filter), &mut sub, &tx)
                            .await;
                    assert!(!ok, "{case:?}: dropped rx must return false");
                    if !sub.cache.is_empty()
                        || id_acl.invalidations().len() != 1
                        || id_acl.check_cached("doc-sec")
                        || (sub.cursor, sub.expected_uid, sub.expected_schema, sub.acl_epoch) != pre
                    {
                        failures.push(format!("{case:?}/drop_rx"));
                    }
                    continue;
                }

                let ok =
                    drain_subscriber_once(&state, &pol, &[], &[], Some(&filter), &mut sub, &tx)
                        .await;
                assert!(ok, "{case:?}: resync must succeed");
                let cache_ok = sub.cache.is_empty();
                let inv_ok = id_acl.invalidations().len() == 1 && !id_acl.check_cached("doc-sec");
                if !cache_ok || !inv_ok {
                    failures.push(format!("{case:?}(cache_ok={cache_ok},inv_ok={inv_ok})"));
                }
                if matches!(case, Case::FilteredAclJump) {
                    assert_eq!(event_count(&id_acl), 1, "jumped past uninspected tail");
                    assert_eq!(sub.acl_epoch, pre.3);
                }
                let expected_snaps = usize::from(matches!(
                    case,
                    Case::BehindSnapGap
                        | Case::BehindEmptyEvs
                        | Case::BehindFirstSeqGap
                        | Case::FilteredAclJump
                ));
                assert_eq!(be.reads().1, expected_snaps, "{case:?}: snapshot reads");
                assert_eq!(sub.cursor, expected_head, "{case:?}: cursor");
                assert_eq!(sub.expected_uid, meta.store_uid, "{case:?}: uid");
                assert_eq!(sub.expected_schema, meta.schema_version, "{case:?}: schema");
                assert_eq!(sub.acl_epoch, state.sse_hub.acl_epoch(), "{case:?}: acl_epoch");
                let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                assert_eq!((name.as_str(), id), ("resync", Some(expected_head)), "{case:?}");
                assert_eq!(data["reason"], expected_reason, "{case:?}");
                assert_eq!(data["requested_since"], pre.0, "{case:?}");
                assert!(rx.try_recv().is_err(), "{case:?}: single resync frame");

                // For GapExceeded and jump paths, a subsequent ping to doc-1 (flipped private
                // inside the gap) must stay hidden while note.pub arrives.
                if matches!(
                    case,
                    Case::BehindRingGap
                        | Case::BehindSnapGap
                        | Case::BehindEmptyEvs
                        | Case::BehindFirstSeqGap
                        | Case::FilteredAclJump
                ) {
                    be.set_mode(SnapshotGapMode::Normal);
                    for i in 0..(expected_head - meta.head_seq) {
                        put_node(&be.inner, &format!("snap-pad:{i}"), &["doc"]);
                        catchup_hub(&state).await;
                    }
                    emit_note(&be.inner, "doc-1", json!({}));
                    let s_pub = emit_note(&be.inner, "note.pub", json!({}));
                    catchup_hub(&state).await;
                    let got = drain_note_seqs(&state, &auth, &filter, &mut sub).await;
                    if got != vec![s_pub] {
                        failures.push(format!("{case:?}/leak({got:?}!=[{s_pub}])"));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "resync branch failures: {failures:?}");
    }

    fn make_gap_acl_fixture(
        be: Arc<dyn StoreBackend>,
    ) -> (AppState, Arc<RecordingAcl>) {
        let srv = Arc::new(RecordingAcl::new("srv"));
        let id_acl = Arc::new(RecordingAcl::new("id"));
        id_acl.set_match_prefixes(&["acl:"]);
        (make_state(be, srv), id_acl)
    }

    #[tokio::test]
    async fn sse_filtered_acl_changed_mid_filter_bump_and_inactive_member() {
        // (a) Mid-filter acl_epoch bump + newer commit: active member loops through catchup and
        // gets fresh head_seq; revoked/suspended member closes with 0 frames.
        for status in ["active", "revoked", "suspended"] {
            let be = Arc::new(MemoryBackend::new());
            seed_member(be.as_ref(), "human:bob", "member", "active");
            let (state, id_acl) = make_gap_acl_fixture(Arc::clone(&be) as Arc<dyn StoreBackend>);
            let base = catchup_hub(&state).await;
            put_node(be.as_ref(), "acl:1", &["doc"]);
            let stale_head = catchup_hub(&state).await.head_seq;
            let auth = make_auth_ctx(&state, "human:bob", AuthScope::Peer, Some(id_acl.clone()));
            let mut sub = make_sub(&state, &base, &auth, base.head_seq);
            sub.cache.insert("stale".into(), true);
            let (gate, entered, release) = make_gate();
            *id_acl.on_event_gate.lock().unwrap() = Some(gate);
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            let st = state.clone();
            let pol = auth.session.read_policy();
            let handle = tokio::spawn(async move {
                let ok = drain_subscriber_once(&st, &pol, &[], &[], None, &mut sub, &tx).await;
                (ok, sub)
            });
            entered.await.unwrap();
            let fresh_head = put_node(be.as_ref(), "n:newer", &["doc"]);
            assert!(fresh_head > stale_head);
            if status != "active" {
                seed_member(be.as_ref(), "human:bob", "member", status);
            }
            let new_epoch = state.sse_hub.bump_acl_epoch();
            release.send(()).unwrap();
            let (ok, sub) = handle.await.unwrap();
            if status == "active" {
                assert!(ok && sub.cache.is_empty());
                assert_eq!((sub.cursor, sub.acl_epoch), (fresh_head, new_epoch));
                assert_eq!(id_acl.invalidations().len(), 1);
                let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                assert_eq!((name.as_str(), id), ("resync", Some(fresh_head)));
                assert_eq!(data["reason"], "acl_changed");
                assert_eq!(data["requested_since"], base.head_seq);
                assert!(rx.recv().await.is_none());
            } else {
                assert!(!ok, "{status}: must close");
                assert!(rx.recv().await.is_none(), "{status}: 0 frames");
            }
        }

        // (b) observed_acl == sub.acl_epoch with revoked/suspended member closes with 0 frames.
        for status in ["revoked", "suspended"] {
            let be = Arc::new(MemoryBackend::new());
            seed_member(be.as_ref(), "human:bob", "member", "active");
            let (state, id_acl) = make_gap_acl_fixture(Arc::clone(&be) as Arc<dyn StoreBackend>);
            let base = catchup_hub(&state).await;
            put_node(be.as_ref(), "acl:1", &["doc"]);
            catchup_hub(&state).await;
            seed_member(be.as_ref(), "human:bob", "member", status);
            let auth = make_auth_ctx(&state, "human:bob", AuthScope::Peer, Some(id_acl));
            let mut sub = make_sub(&state, &base, &auth, base.head_seq);
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            let pol = auth.session.read_policy();
            let ok = drain_subscriber_once(&state, &pol, &[], &[], None, &mut sub, &tx).await;
            assert!(!ok, "{status}: must close");
            drop(tx);
            assert!(rx.recv().await.is_none(), "{status}: 0 frames");
        }

        // (c) Post-check acl_epoch() != observed_acl guard when bumped during member liveness.
        let be = Arc::new(HookBackend::new(1_000));
        seed_member(&be.inner, "human:bob", "member", "active");
        let (state, id_acl) = make_gap_acl_fixture(Arc::clone(&be) as Arc<dyn StoreBackend>);
        let base = catchup_hub(&state).await;
        put_node(&be.inner, "acl:1", &["doc"]);
        catchup_hub(&state).await;
        let auth = make_auth_ctx(&state, "human:bob", AuthScope::Peer, Some(id_acl));
        let mut sub = make_sub(&state, &base, &auth, base.head_seq);
        let (gate, entered, release) = make_gate();
        *be.post_member_get_gate.lock().unwrap() = Some(gate);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let st = state.clone();
        let pol = auth.session.read_policy();
        let handle = tokio::spawn(async move {
            let ok = drain_subscriber_once(&st, &pol, &[], &[], None, &mut sub, &tx).await;
            (ok, sub)
        });
        entered.await.unwrap();
        let fresh_head = put_node(&be.inner, "n:after-check", &["doc"]);
        let new_epoch = state.sse_hub.bump_acl_epoch();
        release.send(()).unwrap();
        let (ok, sub) = handle.await.unwrap();
        assert!(ok && sub.cursor == fresh_head && sub.acl_epoch == new_epoch);
        let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((name.as_str(), id), ("resync", Some(fresh_head)));
        assert_eq!(data["reason"], "acl_changed");
        assert_eq!(data["requested_since"], base.head_seq);
        assert!(rx.recv().await.is_none());
    }
}
