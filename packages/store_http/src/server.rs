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
    pub(crate) shutdown: CancellationToken,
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
        if let Some(authz) = self.state.server_auth.read_authorizer() {
            authz.invalidate_all();
        }
        self.state.sse_hub.bump_acl_epoch();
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
