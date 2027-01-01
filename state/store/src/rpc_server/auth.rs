//! Server-side HMAC-SHA256 authentication, per-session caller authorization,
//! [`SessionReadPolicy`] visibility/table scoping, and `SessionScopedBackend` for
//! [`super`] (`store/*` RPC server).

pub use super::read_policy::{SessionReadPolicy, MAX_EVENT_PAGE_SCAN_EVENTS};
use super::read_policy::RESTRICTED_AGENT_TABLES;
use crate::backend::{
    advance_events_page_cursor, canonical_caller_principal, is_actor_principal, is_human_principal,
    validate_multi_user_principal, validate_sibling_filename,
    validate_store_relative_path, Caller,
    CommitError, CommitOp, EventsPageQuery, EventsPageResult, Handle, IncomingTreeQuery,
    IncomingTreeResult, Node, StoreBackend,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    TaggedPageQuery, TaggedPageResult, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::hooks::StoreHooks;
use crate::pipeline::{ReadAuthorizer, ReadAuthorizerHandle};
use crate::policy::{
    ct_eq_32, decode_hex_32, generate_store_secret, read_admin_token_env, read_admin_token_file,
    socket_admin_token_path, verify_store_auth_token, write_admin_token_file,
};
use crate::rpc::{
    commit_error_to_rpc, METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT,
    METHOD_STORE_COMPLETE_OP, METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE,
    METHOD_STORE_ENSURE_TABLES, METHOD_STORE_EVENTS_PAGE, METHOD_STORE_EXPORT,
    METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN,
    METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS,
    METHOD_STORE_READ, METHOD_STORE_RENEW_OP, METHOD_STORE_RESERVE_OP, METHOD_STORE_SIMULATE_SCRATCH,
    METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
    METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY, METHOD_STORE_TABLE_REVS,
    METHOD_STORE_TAGGED_PAGE,
    METHOD_STORE_TRY_READ_TABLE, METHOD_STORE_WATCH,
};
use crate::scratch::ScratchCommitRequest;
use crate::Store;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub use impromptu_core::state::STORE_AUTH_SCOPE_ENV;
pub const STORE_ALLOWED_SIBLINGS_ENV: &str = "IMP_STORE_ALLOWED_SIBLINGS";
pub const STORE_RESTRICTED_TABLES_ENV: &str = "IMP_STORE_RESTRICTED_TABLES";
pub const DEFAULT_ALLOWED_SIBLING_DB: &str = "telemetry.db";
/// Default periodic `cron.tick` cadence on live non-readonly authoritative stores that have at
/// least one installed store hook subscribing to `"cron.tick"` (e.g. `AttentionCap` coalesced wake
/// flush, `ActorLiveness` stale-heartbeat sweep, and `PathLocks` lease TTL sweep). Idle ticks emit
/// zero writes; stores with no `"cron.tick"` subscribers spawn no background task.
pub const DEFAULT_STORE_CRON_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Host-supplied initializer run on each authoritative hooked [`Store`] opened by the RPC server
/// (e.g. registering first-party [`crate::GraphSchemaProvider`]s and enabling strict enforcement)
/// while keeping `state/store` 100% domain-free.
pub type StoreInitFn = Arc<dyn Fn(&Store, Option<&Path>) -> Result<(), String> + Send + Sync>;

/// Server-side HMAC-SHA256 authentication & OOP store-plugin hosting configuration shared by
/// `impromptu-store` (SQLite/memory) and external store servers.
#[derive(Clone, Default)]
pub struct StoreServerAuth {
    secret: Option<[u8; 32]>,
    scope: Option<String>,
    config_path: Option<PathBuf>,
    plugin_roots: Vec<PathBuf>,
    preinstalled_hooks: Option<Arc<StoreHooks>>,
    store_initializer: Option<StoreInitFn>,
    cron_tick_interval: Option<Duration>,
    shutdown: Option<CancellationToken>,
    allowed_siblings: Option<BTreeSet<String>>,
    restricted_tables: Option<BTreeSet<String>>,
    primary_target: Option<String>,
    primary_scope: Option<String>,
    multi_user: bool,
    auth_resolver: Option<crate::backend::CommitAuthResolver>,
    read_authorizer: Option<Arc<dyn ReadAuthorizer>>,
}

pub(super) fn read_store_path_from_config(cfg_path: &Path) -> Option<String> {
    if !cfg_path.is_file() {
        return None;
    }
    let sc: crate::adapter::StoreConfig =
        crate::daemon::local_io::try_load_config_section(cfg_path, "store").ok()?;
    let raw = sc.path.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let low = raw.to_ascii_lowercase();
    if matches!(low.as_str(), "memory" | "memory://" | ":memory:" | "noop" | "noop://" | ":noop:")
        || raw.contains("://")
    {
        return Some(raw.to_string());
    }
    let resolved = crate::daemon::local_io::resolve_path(raw)?;
    if resolved.is_relative() {
        if let Some(parent) = cfg_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            return Some(parent.join(resolved).to_string_lossy().into_owned());
        }
    }
    Some(resolved.to_string_lossy().into_owned())
}

impl StoreServerAuth {
    /// Local/in-process unarmed configuration (still rejects external `"store"` principal
    /// unconditionally).
    pub fn unarmed() -> Self {
        Self::default()
    }

    pub fn with_secret(secret: [u8; 32], scope: Option<String>) -> Self {
        Self { secret: Some(secret), scope, ..Self::default() }
    }

    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        fn env_or_process(
            env: &std::collections::BTreeMap<String, String>,
            key: &str,
        ) -> Option<String> {
            env.get(key).cloned().or_else(|| std::env::var(key).ok())
        }
        let scope = env_or_process(env, STORE_AUTH_SCOPE_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let config_path = env_or_process(env, "IMP_CONFIG_PATH")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let plugin_roots = env
            .get(impromptu_core::state::STORE_PLUGIN_ROOTS_ENV)
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os(impromptu_core::state::STORE_PLUGIN_ROOTS_ENV))
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect::<Vec<PathBuf>>()
            })
            .unwrap_or_default();
        let secret = match env.get(crate::policy::STORE_ADMIN_TOKEN_ENV) {
            Some(raw) => crate::policy::decode_hex_32(raw),
            None => read_admin_token_env(),
        };
        let allowed_siblings = env_or_process(env, STORE_ALLOWED_SIBLINGS_ENV).map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<BTreeSet<String>>()
        });
        let restricted_tables = env_or_process(env, STORE_RESTRICTED_TABLES_ENV).map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
                .collect::<BTreeSet<String>>()
        });
        let primary_target = env_or_process(env, "IMP_STORE_TARGET")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                env_or_process(env, "IMP_STORE_PATH")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| config_path.as_deref().and_then(read_store_path_from_config));
        Self {
            secret,
            scope,
            config_path,
            plugin_roots,
            preinstalled_hooks: None,
            store_initializer: None,
            cron_tick_interval: None,
            shutdown: None,
            allowed_siblings,
            restricted_tables,
            primary_target,
            primary_scope: None,
            multi_user: false,
            auth_resolver: None,
            read_authorizer: None,
        }
    }

    /// Loads `IMP_STORE_ADMIN_TOKEN` or creates/reads the `0600 <socket_path>.token` sidecar.
    /// Returns `(auth, created_token_file)` so the server cleans up only token files it created.
    pub fn for_unix_socket(socket_path: &Path) -> Result<(Self, Option<PathBuf>), String> {
        let mut auth = Self::from_env();
        if auth.secret.is_some() {
            return Ok((auth, None));
        }
        let tok_path = socket_admin_token_path(socket_path);
        if let Some(existing) = read_admin_token_file(&tok_path) {
            auth.secret = Some(existing);
            return Ok((auth, None));
        }
        let fresh = generate_store_secret()?;
        write_admin_token_file(&tok_path, &fresh)?;
        auth.secret = Some(fresh);
        Ok((auth, Some(tok_path)))
    }

    pub fn with_config_path(mut self, cfg: Option<PathBuf>) -> Self {
        self.config_path = cfg;
        self
    }

    pub fn with_plugin_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.plugin_roots = roots;
        self
    }

    pub fn with_preinstalled_hooks(mut self, hooks: Arc<StoreHooks>) -> Self {
        self.preinstalled_hooks = Some(hooks);
        self
    }

    pub fn with_cron_tick_interval(mut self, interval: Duration) -> Self {
        self.cron_tick_interval = Some(interval);
        self
    }

    pub fn with_shutdown(mut self, shutdown: CancellationToken) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    /// Attaches `shutdown` only if no server-scoped shutdown token was already configured (so
    /// multi-client Unix-socket servers preserve their server-wide token across per-client closes).
    pub fn with_default_shutdown(mut self, shutdown: CancellationToken) -> Self {
        if self.shutdown.is_none() {
            self.shutdown = Some(shutdown);
        }
        self
    }

    pub fn cron_tick_interval(&self) -> Duration {
        self.cron_tick_interval.unwrap_or(DEFAULT_STORE_CRON_TICK_INTERVAL)
    }

    pub fn shutdown(&self) -> Option<&CancellationToken> {
        self.shutdown.as_ref()
    }

    pub fn secret(&self) -> Option<&[u8; 32]> {
        self.secret.as_ref()
    }

    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    pub fn is_armed(&self) -> bool {
        self.secret.is_some()
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    pub fn plugin_roots(&self) -> &[PathBuf] {
        &self.plugin_roots
    }

    pub fn preinstalled_hooks(&self) -> Option<&Arc<StoreHooks>> {
        self.preinstalled_hooks.as_ref()
    }

    pub fn with_allowed_siblings<I, S>(mut self, siblings: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_siblings = Some(
            siblings
                .into_iter()
                .map(Into::into)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        self
    }

    pub fn allowed_siblings(&self) -> BTreeSet<String> {
        self.allowed_siblings
            .clone()
            .unwrap_or_else(|| [DEFAULT_ALLOWED_SIBLING_DB.to_string()].into_iter().collect())
    }

    /// Configures the restricted table set denied to non-admin `agent:*` / `human:*` sessions
    /// (replacing the default [`RESTRICTED_AGENT_TABLES`] list when supplied).
    pub fn with_restricted_tables<I, S>(mut self, tables: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.restricted_tables = Some(
            tables
                .into_iter()
                .map(Into::into)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        self
    }

    pub fn restricted_tables(&self) -> BTreeSet<String> {
        self.restricted_tables
            .clone()
            .unwrap_or_else(|| RESTRICTED_AGENT_TABLES.iter().map(|s| (*s).to_string()).collect())
    }

    /// Anchors this armed store server to a single primary target (`sqlite` path, `:memory:`, or
    /// remote store URI) so non-admin sessions can open that target (and allowlisted siblings)
    /// even when `StoreServerOpener::default_store()` returns `None`.
    pub fn with_primary_target(mut self, target: impl Into<String>) -> Self {
        let t = target.into().trim().to_string();
        self.primary_target = (!t.is_empty()).then_some(t);
        self
    }

    pub fn primary_target(&self) -> Option<&str> {
        self.primary_target.as_deref()
    }

    /// Optional backend scope/namespace anchored alongside [`Self::primary_target`].
    pub fn with_primary_scope(mut self, scope: impl Into<String>) -> Self {
        let s = scope.into().trim().to_string();
        self.primary_scope = (!s.is_empty()).then_some(s);
        self
    }

    pub fn primary_scope(&self) -> Option<&str> {
        self.primary_scope.as_deref()
    }

    /// Enables or disables strict multi-user caller checks on RPC sessions (`specs/multi-user.md` §5.4).
    pub fn with_multi_user(mut self, multi_user: bool) -> Self {
        self.multi_user = multi_user;
        self
    }

    pub fn is_multi_user(&self) -> bool {
        self.multi_user
    }

    pub fn with_auth_resolver(mut self, resolver: crate::backend::CommitAuthResolver) -> Self {
        self.auth_resolver = Some(resolver);
        self
    }

    pub fn auth_resolver(&self) -> Option<&crate::backend::CommitAuthResolver> {
        self.auth_resolver.as_ref()
    }

    /// Attaches a domain-free [`ReadAuthorizer`] evaluated alongside
    /// [`SessionReadPolicy`] for every principal-bound session.
    pub fn with_read_authorizer(mut self, authorizer: Arc<dyn ReadAuthorizer>) -> Self {
        self.read_authorizer = Some(authorizer);
        self
    }

    pub fn read_authorizer(&self) -> Option<&Arc<dyn ReadAuthorizer>> {
        self.read_authorizer.as_ref()
    }

    /// Attaches a host-supplied [`StoreInitFn`] invoked on each newly constructed authoritative
    /// hooked [`Store`] (whenever `ProtectedWrites` is active).
    pub fn with_store_initializer(mut self, init: StoreInitFn) -> Self {
        self.store_initializer = Some(init);
        self
    }

    pub fn store_initializer(&self) -> Option<&StoreInitFn> {
        self.store_initializer.as_ref()
    }

    /// Attaches this server's [`crate::backend::CommitAuthResolver`] to `store`'s hook context
    /// when `store` is hooked and does not already carry one.
    pub fn attach_auth_resolver(&self, store: &Store) -> Result<(), String> {
        use crate::backend::CommitAuthResolver;
        let (Some(res), Some(hooks)) = (self.auth_resolver.as_ref(), store.hooks()) else {
            return Ok(());
        };
        if hooks.context_snapshot().extensions.get::<CommitAuthResolver>().is_some() {
            return Ok(());
        }
        let res = res.clone();
        hooks.mutate_context(|ctx| {
            if ctx.extensions.get::<CommitAuthResolver>().is_none() {
                ctx.extensions.insert(res);
            }
            Ok(())
        })
    }
}

fn verify_remote_multi_user_sync(store: &Store) -> Result<(), RpcError> {
    let is_mu = store
        .is_multi_user()
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    if is_mu {
        Ok(())
    } else {
        Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: remote RPC store is not configured for multi_user tenancy",
        ))
    }
}

pub(super) async fn verify_remote_store_multi_user(store: &Store) -> Result<(), RpcError> {
    let st = store.clone();
    super::run_blocking(move || verify_remote_multi_user_sync(&st)).await
}

pub(crate) fn ensure_store_multi_user_sync(store: &Store) -> Result<bool, RpcError> {
    if store.backend().is_remote_rpc() {
        verify_remote_multi_user_sync(store)?;
        return Ok(false);
    }
    store.set_multi_user(true).map_err(commit_error_to_rpc)
}

pub(super) async fn ensure_store_multi_user(store: &Store) -> Result<bool, RpcError> {
    let st = store.clone();
    super::run_blocking(move || ensure_store_multi_user_sync(&st)).await
}

/// Propagates `MultiUser` tenancy (from `server_multi_user`, `primary`'s `store:meta`, or a
/// populated `store_members` table) onto an opened `sibling` store, returning its updated `head_seq`.
pub async fn propagate_sibling_multi_user(
    primary: &Store,
    sibling: &Store,
    server_multi_user: bool,
    head_seq: u64,
) -> Result<u64, RpcError> {
    let (ps, ss) = (primary.clone(), sibling.clone());
    super::run_blocking(move || {
        let is_mu = server_multi_user
            || crate::policy::is_effective_multi_user_store(&ps)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        if !is_mu {
            return Ok(head_seq);
        }
        if ensure_store_multi_user_sync(&ss)? {
            super::head_seq_sync(ss.backend().as_ref())
        } else {
            Ok(head_seq)
        }
    })
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionIdentity {
    /// Armed server, client did not present a valid `HelloParams.auth_token`.
    Unauthenticated,
    /// Armed server, client presented a valid HMAC-SHA256 token scoped to one canonical principal.
    Principal(String),
    /// Armed server, client presented the `0600` admin token (local host/UI supervisor).
    Admin,
    /// Unarmed in-process test harness (still forbids external `"store"`).
    Unarmed,
}

/// Per-connection authenticated caller state populated on `plugin/hello` and enforced on every
/// mutating RPC (`store/commit`, `store/ensure_table`, and non-read `tools/call`).
#[derive(Clone)]
pub struct StoreSessionAuth {
    server: StoreServerAuth,
    identity: Arc<Mutex<SessionIdentity>>,
    rostered_principal: bool,
}

impl StoreSessionAuth {
    pub fn new(server: StoreServerAuth) -> Self {
        let initial = if server.is_armed() {
            SessionIdentity::Unauthenticated
        } else {
            SessionIdentity::Unarmed
        };
        Self {
            server,
            identity: Arc::new(Mutex::new(initial)),
            rostered_principal: false,
        }
    }

    /// Constructs a session strictly bound to one already-authenticated canonical
    /// principal (for example from an HTTP auth backend).
    ///
    /// Rejects empty, omitted, and reserved `"store"` principals, enforces
    /// [`validate_multi_user_principal`] when `server.is_multi_user()` is true,
    /// and never returns an unarmed session even when `server.secret()` is `None`.
    pub fn for_principal(server: StoreServerAuth, principal: &str) -> Result<Self, CommitError> {
        Self::for_principal_inner(server, principal, false)
    }

    /// Constructs a session bound to an already-authenticated principal whose
    /// explicit active `store_members` row was verified by the caller (allowing
    /// an explicitly rostered exact `human:owner` per ADR 0001 §4.1).
    pub fn for_rostered_principal(
        server: StoreServerAuth,
        principal: &str,
    ) -> Result<Self, CommitError> {
        Self::for_principal_inner(server, principal, true)
    }

    fn for_principal_inner(
        server: StoreServerAuth,
        principal: &str,
        rostered_principal: bool,
    ) -> Result<Self, CommitError> {
        let trimmed = principal.trim();
        if trimmed.is_empty() || trimmed == OMITTED_ACTOR {
            return Err(CommitError::PermissionDenied(
                "permission denied: session principal must be non-empty".into(),
            ));
        }
        if trimmed == STORE_PRINCIPAL {
            return Err(CommitError::PermissionDenied(
                "permission denied: external caller cannot authenticate as reserved principal 'store'"
                    .into(),
            ));
        }
        let canon = if server.is_multi_user() {
            if rostered_principal && trimmed == DEFAULT_HUMAN_PRINCIPAL {
                DEFAULT_HUMAN_PRINCIPAL.to_string()
            } else {
                validate_multi_user_principal("session principal", trimmed)?
            }
        } else {
            canonical_caller_principal(trimmed).map_err(CommitError::Validation)?
        };
        if canon == STORE_PRINCIPAL {
            return Err(CommitError::PermissionDenied(
                "permission denied: external caller cannot authenticate as reserved principal 'store'"
                    .into(),
            ));
        }
        Ok(Self {
            server,
            identity: Arc::new(Mutex::new(SessionIdentity::Principal(canon))),
            rostered_principal,
        })
    }

    pub fn server(&self) -> &StoreServerAuth {
        &self.server
    }

    /// Validates `HelloParams.auth_token` (plus optional `store_scope` hint) using constant-time
    /// HMAC-SHA256 verification. Never logs or echoes token contents.
    pub fn verify_hello(
        &self,
        auth_token: Option<&str>,
        _scope_override: Option<&str>,
    ) -> Result<(), RpcError> {
        let token = auth_token.map(str::trim).filter(|s| !s.is_empty());
        let Some(secret) = self.server.secret() else {
            let mut guard = self.identity.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, SessionIdentity::Principal(_)) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: principal-bound session cannot downgrade to unarmed",
                ));
            }
            *guard = SessionIdentity::Unarmed;
            return Ok(());
        };
        let Some(raw) = token else {
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()) =
                SessionIdentity::Unauthenticated;
            return Ok(());
        };
        if let Some(candidate) = decode_hex_32(raw) {
            if ct_eq_32(&candidate, secret) {
                *self.identity.lock().unwrap_or_else(|e| e.into_inner()) = SessionIdentity::Admin;
                return Ok(());
            }
        }
        let eff_scope = self.server.scope();
        if let Ok(principal) = verify_store_auth_token(secret, eff_scope, raw) {
            if principal == STORE_PRINCIPAL {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: external caller cannot authenticate as 'store'",
                ));
            }
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()) =
                SessionIdentity::Principal(principal);
            return Ok(());
        }
        *self.identity.lock().unwrap_or_else(|e| e.into_inner()) = SessionIdentity::Unauthenticated;
        Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: invalid store auth_token",
        ))
    }

    pub fn allows_admin_config(&self) -> bool {
        matches!(
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()),
            SessionIdentity::Admin | SessionIdentity::Unarmed
        )
    }

    pub fn is_unauthenticated(&self) -> bool {
        matches!(
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()),
            SessionIdentity::Unauthenticated
        )
    }

    pub fn require_write_session(&self) -> Result<(), RpcError> {
        let id = self.identity.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if matches!(id, SessionIdentity::Unauthenticated) {
            return Err(commit_error_to_rpc(CommitError::PermissionDenied(
                "permission denied: unauthenticated store client cannot mutate store".into(),
            )));
        }
        Ok(())
    }

    /// Resolves and authorizes the `(Caller, delegated_tags)` for an incoming `store/commit`.
    /// Unconditionally rejects external `"store"` claims regardless of token tier.
    pub fn is_admin_or_unarmed(&self) -> bool {
        matches!(
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()),
            SessionIdentity::Admin | SessionIdentity::Unarmed
        )
    }

    pub fn authorize_commit(
        &self,
        requested_caller: Option<&str>,
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<(Caller, Vec<String>), CommitError> {
        self.authorize_commit_with_mode(
            requested_caller,
            ops,
            delegated_tags,
            self.server.is_multi_user(),
        )
    }

    pub fn authorize_commit_with_mode(
        &self,
        requested_caller: Option<&str>,
        ops: &[CommitOp],
        delegated_tags: &[String],
        store_multi_user: bool,
    ) -> Result<(Caller, Vec<String>), CommitError> {
        let strict_multi_user = self.server.is_multi_user() || store_multi_user;
        let req_trimmed = requested_caller
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != OMITTED_ACTOR);
        if req_trimmed == Some(STORE_PRINCIPAL) || ops_claim_reserved_store(ops) {
            return Err(CommitError::PermissionDenied(
                "permission denied: external caller cannot authenticate as reserved principal 'store'"
                    .into(),
            ));
        }
        let id = self.identity.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match id {
            SessionIdentity::Unauthenticated => Err(CommitError::PermissionDenied(
                "permission denied: unauthenticated store client cannot commit".into(),
            )),
            SessionIdentity::Principal(bound) => {
                if !delegated_tags.is_empty() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: principal '{bound}' cannot pass delegated_tags"
                    )));
                }
                if strict_multi_user
                    && !(self.rostered_principal && bound == DEFAULT_HUMAN_PRINCIPAL)
                {
                    validate_multi_user_principal("session principal", &bound)?;
                }
                if let Some(req) = req_trimmed {
                    let canon = if strict_multi_user {
                        if self.rostered_principal && req == DEFAULT_HUMAN_PRINCIPAL {
                            DEFAULT_HUMAN_PRINCIPAL.to_string()
                        } else {
                            validate_multi_user_principal("caller", req)?
                        }
                    } else {
                        canonical_caller_principal(req).map_err(CommitError::Validation)?
                    };
                    if canon != bound {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: session bound to '{bound}' cannot commit as '{canon}'"
                        )));
                    }
                }
                Ok((Caller::raw(bound), Vec::new()))
            }
            SessionIdentity::Admin | SessionIdentity::Unarmed => {
                let principal = match req_trimmed {
                    Some(req) if strict_multi_user => {
                        validate_multi_user_principal("caller", req)?
                    }
                    Some(req) => {
                        canonical_caller_principal(req).map_err(CommitError::Validation)?
                    }
                    None => match infer_ops_actor(ops) {
                        Some(p) if strict_multi_user => {
                            validate_multi_user_principal("caller", &p)?
                        }
                        Some(p) => p,
                        None if strict_multi_user => {
                            return Err(CommitError::PermissionDenied(
                                "permission denied: explicit canonical caller is required on multi-user store"
                                    .into(),
                            ));
                        }
                        None => DEFAULT_HUMAN_PRINCIPAL.to_string(),
                    },
                };
                if principal == STORE_PRINCIPAL {
                    return Err(CommitError::PermissionDenied(
                        "permission denied: external caller cannot authenticate as reserved principal 'store'"
                            .into(),
                    ));
                }
                Ok((Caller::raw(principal), delegated_tags.to_vec()))
            }
        }
    }

    /// Authorizes the effective `Caller` for a write `tools/call`.
    pub fn authorize_tool_caller(&self, fallback: &Caller) -> Result<Caller, RpcError> {
        self.authorize_tool_caller_with_mode(fallback, self.server.is_multi_user())
    }

    pub fn authorize_tool_caller_with_mode(
        &self,
        fallback: &Caller,
        store_multi_user: bool,
    ) -> Result<Caller, RpcError> {
        let (caller, _) = self
            .authorize_commit_with_mode(Some(&fallback.principal), &[], &[], store_multi_user)
            .map_err(commit_error_to_rpc)?;
        Ok(caller)
    }

    /// Authorizes a commit/op caller strictly first (zero `store:meta` reads on canonical
    /// callers or when the server is already armed as `MultiUser`), consulting `store:meta`
    /// once on a blocking thread (fail-closed) only when strict validation fails.
    pub async fn authorize_commit_for_store(
        &self,
        store: Option<&Store>,
        requested_caller: Option<&str>,
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<(Caller, Vec<String>), RpcError> {
        match self.authorize_commit_with_mode(requested_caller, ops, delegated_tags, true) {
            Ok(ok) => Ok(ok),
            Err(strict_err) => {
                if self.server.is_multi_user() {
                    return Err(commit_error_to_rpc(strict_err));
                }
                let relaxed =
                    self.authorize_commit_with_mode(requested_caller, ops, delegated_tags, false);
                if relaxed.as_ref().err() == Some(&strict_err) {
                    return Err(commit_error_to_rpc(strict_err));
                }
                let store_mu = match store {
                    Some(st) => {
                        let st = st.clone();
                        super::run_blocking(move || {
                            crate::policy::is_effective_multi_user_store(&st)
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                        })
                        .await?
                    }
                    None => false,
                };
                if store_mu {
                    Err(commit_error_to_rpc(strict_err))
                } else {
                    relaxed.map_err(commit_error_to_rpc)
                }
            }
        }
    }

    /// Strips untrusted client-supplied provenance/privilege on principal-bound sessions and
    /// stamps server-verified bounds (capping remote `agent:<owner>--*` at `<= Request` unless
    /// bound to a verified server-minted wake token).
    pub fn stamp_commit_meta(
        &self,
        caller: &Caller,
        store: &Store,
        raw: crate::backend::CommitMeta,
    ) -> Result<crate::backend::CommitMeta, CommitError> {
        let bound = match self.identity.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            SessionIdentity::Unauthenticated => {
                return Err(CommitError::PermissionDenied(
                    "permission denied: unauthenticated store client cannot commit".into(),
                ));
            }
            SessionIdentity::Admin | SessionIdentity::Unarmed => None,
            SessionIdentity::Principal(b) => Some(b),
        };
        let ctx = crate::rpc::CommitStampCtx {
            secret: self.server.secret(),
            scope: self.server.scope(),
            server_multi_user: self.server.is_multi_user(),
            resolver: self.server.auth_resolver.as_ref(),
        };
        crate::rpc::stamp_rpc_commit_meta(&ctx, bound, caller, store, raw)
    }

    pub async fn stamp_commit_meta_for_store(
        &self,
        caller: &Caller,
        store: &Store,
        raw: crate::backend::CommitMeta,
    ) -> Result<crate::backend::CommitMeta, RpcError> {
        if self.is_admin_or_unarmed() && raw.wake_token.is_none() {
            return self.stamp_commit_meta(caller, store, raw).map_err(commit_error_to_rpc);
        }
        let (sess, c, st) = (self.clone(), caller.clone(), store.clone());
        super::run_blocking(move || sess.stamp_commit_meta(&c, &st, raw).map_err(commit_error_to_rpc)).await
    }

    pub fn read_policy(&self) -> SessionReadPolicy {
        match self.identity.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            SessionIdentity::Admin | SessionIdentity::Unarmed => SessionReadPolicy::AllowAll,
            SessionIdentity::Unauthenticated => SessionReadPolicy::DenyAll,
            SessionIdentity::Principal(bound) => {
                let is_human = is_human_principal(&bound);
                SessionReadPolicy::Principal {
                    bound,
                    is_human,
                    restricted_tables: self.server.restricted_tables(),
                    multi_user: self.server.is_multi_user(),
                    authorizer: self
                        .server
                        .read_authorizer
                        .clone()
                        .map(ReadAuthorizerHandle::new),
                }
            }
        }
    }

    /// Wraps `store` with this session's [`SessionReadPolicy`] (including any
    /// attached [`ReadAuthorizer`]) and allowed-sibling set for scoped scratch
    /// simulations and projections.
    pub fn scoped_store(&self, store: Store) -> Store {
        let resolver = super::store_auth_resolver(self, &store);
        SessionScopedBackend::wrap_store(
            store,
            self.read_policy(),
            self.server.allowed_siblings(),
            resolver,
            false,
        )
    }
}

/// Authorization tier governing each `METHOD_STORE_*` RPC constant in [`crate::rpc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMethodAuthTier {
    /// Target-anchored `store/open`; unauthenticated sessions are forced read-only
    /// without file creation and cannot supply `config_path`.
    OpenAnchored,
    /// `SessionReadPolicy`-scoped `store/read`; unauthenticated sessions may read
    /// only `StoreRead::HeadSeq`.
    ScopedReadHeadSeq,
    /// Authenticated `SessionReadPolicy`-scoped read, stream, scratch, sibling, or
    /// file operation; unauthenticated (`DenyAll`) sessions fail closed with `Forbidden`.
    ScopedRead,
    /// Authenticated write session (admin/unarmed or bound principal), paired with
    /// per-handler caller, table, and visibility checks.
    ScopedWrite,
    /// Admin or unarmed session only; scoped principals and unauthenticated sessions
    /// fail closed with `Forbidden`.
    AdminOnly,
    /// Host-side plugin table-bridge RPC (`store_host_methods()`), mediated by the
    /// host plugin bridge rather than the backend `store/*` RPC registry.
    HostBridge,
}

impl StoreMethodAuthTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAnchored => "open_anchored",
            Self::ScopedReadHeadSeq => "scoped_read_head_seq",
            Self::ScopedRead => "scoped_read",
            Self::ScopedWrite => "scoped_write",
            Self::AdminOnly => "admin_only",
            Self::HostBridge => "host_bridge",
        }
    }
}

/// Canonical authorization tier table covering every `METHOD_STORE_*` constant.
/// Kept in 1:1 lockstep with `rpc.rs`, `rpc_server.rs`, `rpc_backend.rs`, and
/// `state/store/verifiers/contract_matrix.toml` by `store-contract-parity`.
pub const STORE_METHOD_AUTH_TIERS: &[(&str, StoreMethodAuthTier)] = &[
    (METHOD_STORE_OPEN, StoreMethodAuthTier::OpenAnchored),
    (METHOD_STORE_OPEN_SIBLING, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_CLOSE, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_ENSURE_TABLE, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_DROP_TABLE, StoreMethodAuthTier::AdminOnly),
    (METHOD_STORE_READ, StoreMethodAuthTier::ScopedReadHeadSeq),
    (METHOD_STORE_ACTIVE_NODES_PAGE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_TAGGED_PAGE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_INCOMING_TREE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_EVENTS_PAGE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_TRY_READ_TABLE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_TABLE_REVS, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_COMMIT, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_SIMULATE_SCRATCH, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_FILE_ACTION, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_RESERVE_OP, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_RENEW_OP, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_COMPLETE_OP, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_FAIL_OP_UNKNOWN, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_OP_STATUS, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_PRUNE_EVENTS, StoreMethodAuthTier::AdminOnly),
    (METHOD_STORE_EXPORT, StoreMethodAuthTier::AdminOnly),
    (METHOD_STORE_WATCH, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_ENSURE_TABLES, StoreMethodAuthTier::HostBridge),
    (METHOD_STORE_TABLE_QUERY, StoreMethodAuthTier::HostBridge),
    (METHOD_STORE_TABLE_GET, StoreMethodAuthTier::HostBridge),
    (METHOD_STORE_TABLE_PUT, StoreMethodAuthTier::HostBridge),
    (METHOD_STORE_TABLE_PATCH, StoreMethodAuthTier::HostBridge),
    (METHOD_STORE_TABLE_DELETE, StoreMethodAuthTier::HostBridge),
];

/// Returns the registered [`StoreMethodAuthTier`] for `method`, or `None` if unknown.
pub fn store_method_auth_tier(method: &str) -> Option<StoreMethodAuthTier> {
    STORE_METHOD_AUTH_TIERS
        .iter()
        .find_map(|(name, tier)| (*name == method).then_some(*tier))
}

impl StoreSessionAuth {
    /// Enforces the baseline [`StoreMethodAuthTier`] gate for `method` (fail-closed on
    /// unknown and host-bridge-only methods) before handler-specific scoping checks run.
    pub fn require_method_auth(&self, method: &str) -> Result<(), RpcError> {
        let Some(tier) = store_method_auth_tier(method) else {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: unregistered store RPC method '{method}'"),
            ));
        };
        match tier {
            StoreMethodAuthTier::OpenAnchored | StoreMethodAuthTier::ScopedReadHeadSeq => Ok(()),
            StoreMethodAuthTier::ScopedRead => {
                if self.is_unauthenticated() {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: unauthenticated store client cannot call {method}"
                        ),
                    ))
                } else {
                    Ok(())
                }
            }
            StoreMethodAuthTier::ScopedWrite => self.require_write_session(),
            StoreMethodAuthTier::AdminOnly => {
                if self.is_admin_or_unarmed() {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("permission denied: {method} requires admin or unarmed session"),
                    ))
                }
            }
            StoreMethodAuthTier::HostBridge => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: {method} is restricted to the host plugin bridge"),
            )),
        }
    }
}

fn closed_subscription() -> StoreSubscription {
    let hub = crate::pubsub::PublishHub::default();
    hub.close();
    hub.subscribe(&[], false)
}

pub(super) struct SessionScopedBackend {
    pub(super) inner: Arc<dyn StoreBackend>,
    pub(super) policy: SessionReadPolicy,
    pub(super) allowed_siblings: BTreeSet<String>,
    pub(super) auth_resolver: Option<crate::backend::CommitAuthResolver>,
    pub(super) is_sibling: bool,
}

impl SessionScopedBackend {
    pub(super) fn wrap_store(
        store: Store,
        policy: SessionReadPolicy,
        allowed_siblings: BTreeSet<String>,
        auth_resolver: Option<crate::backend::CommitAuthResolver>,
        is_sibling: bool,
    ) -> Store {
        if matches!(policy, SessionReadPolicy::AllowAll) {
            return store;
        }
        let pw = store.clone_live_protected_writes();
        let hooks = store.hooks().cloned();
        let scoped: Arc<dyn StoreBackend> = Arc::new(Self {
            inner: store.backend().clone(),
            policy,
            allowed_siblings,
            auth_resolver,
            is_sibling,
        });
        let wrapped = Store::from_backend_unhooked(scoped).with_protected_writes(pw);
        match hooks {
            Some(h) => wrapped.with_hooks(h),
            None => wrapped,
        }
    }

    fn notify_events(&self, res: &crate::backend::CommitResult) {
        for ev in &res.events {
            self.policy.observe_event(ev);
        }
    }

    fn require_admin(&self, op: &str) -> Result<(), String> {
        if matches!(self.policy, SessionReadPolicy::AllowAll) {
            Ok(())
        } else {
            Err(format!("permission denied: {op} requires admin or unarmed session"))
        }
    }

    fn authorize_op_caller(
        &self,
        caller: &str,
        delegated_tags: &[String],
    ) -> Result<String, CommitError> {
        match &self.policy {
            SessionReadPolicy::AllowAll => Ok(caller.to_string()),
            SessionReadPolicy::DenyAll => Err(CommitError::PermissionDenied(
                "permission denied: unauthenticated store client cannot invoke caller-scoped ops"
                    .into(),
            )),
            SessionReadPolicy::Principal { bound, .. } => {
                if caller.trim() == STORE_PRINCIPAL {
                    return Err(CommitError::PermissionDenied(
                        "permission denied: external caller cannot authenticate as reserved principal 'store'"
                            .into(),
                    ));
                }
                if !delegated_tags.is_empty() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: principal '{bound}' cannot pass delegated_tags"
                    )));
                }
                let canon = canonical_caller_principal(caller).map_err(CommitError::Validation)?;
                if canon != *bound {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: session bound to '{bound}' cannot act as '{canon}'"
                    )));
                }
                Ok(bound.clone())
            }
        }
    }
}

impl SessionScopedBackend {
    fn read_events_via_pages(&self, mut cur: EventsPageQuery) -> Result<StoreReadResult, String> {
        let cap = cur.clamped_limit();
        let mut out = Vec::new();
        loop {
            let page = self.query_events_page(&cur)?;
            out.extend(page.events);
            if !page.has_more || out.len() >= cap {
                if out.len() > cap {
                    out.truncate(cap);
                }
                return Ok(StoreReadResult::Events(out));
            }
            advance_events_page_cursor(&mut cur, page.next_seq, cap - out.len())?;
        }
    }
}

impl StoreBackend for SessionScopedBackend {
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if matches!(self.policy, SessionReadPolicy::Principal { .. }) {
            match req {
                StoreRead::EventsSince { since_seq, limit } => {
                    return self.read_events_via_pages(EventsPageQuery {
                        since_seq,
                        limit,
                        ..Default::default()
                    });
                }
                StoreRead::EventsQuery { query } => {
                    return self.read_events_via_pages(EventsPageQuery::from(query));
                }
                other => {
                    return self
                        .policy
                        .execute_read(self.inner.as_ref(), other)
                        .map_err(|e| e.message);
                }
            }
        }
        self.policy
            .execute_read(self.inner.as_ref(), req)
            .map_err(|e| e.message)
    }
    fn commit(
        &self,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
    ) -> Result<crate::backend::CommitResult, CommitError> {
        if !matches!(self.policy, SessionReadPolicy::AllowAll) {
            return Err(CommitError::PermissionDenied(
                "permission denied: scoped store session requires caller-bound commit".into(),
            ));
        }
        let res = self.inner.commit(preconditions, ops)?;
        self.notify_events(&res);
        Ok(res)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
        meta: &crate::backend::CommitMeta,
    ) -> Result<crate::backend::CommitResult, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &meta.delegated_tags)?;
        self.policy.authorize_commit_tables_for_backend(self.inner.as_ref(), preconditions, ops)?;
        self.policy.authorize_commit_nodes(self.inner.as_ref(), preconditions, ops)?;
        let res = self.inner.commit_with_meta(&eff_caller, preconditions, ops, meta)?;
        self.notify_events(&res);
        Ok(res)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<crate::backend::CommitResult, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, delegated_tags)?;
        self.policy.authorize_commit_tables_for_backend(self.inner.as_ref(), preconditions, ops)?;
        self.policy.authorize_commit_nodes(self.inner.as_ref(), preconditions, ops)?;
        let res = self.inner.commit_as_caller(&eff_caller, preconditions, ops, delegated_tags)?;
        self.notify_events(&res);
        Ok(res)
    }
    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<crate::backend::CommitResult>, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &[])?;
        self.inner.lookup_commit_dedupe(&eff_caller, client_op_id, request_hash)
    }
    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<crate::backend::OpReserveResult, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &[])?;
        self.inner.reserve_op(&eff_caller, client_op_id, boot_id, request_hash)
    }
    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<crate::backend::OpStatusRecord, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &[])?;
        self.inner.renew_op(&eff_caller, client_op_id, boot_id)
    }
    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: crate::backend::OpCompletion,
    ) -> Result<crate::backend::OpStatusRecord, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &[])?;
        self.inner.complete_op(&eff_caller, client_op_id, boot_id, completion)
    }
    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<crate::backend::OpStatusRecord>, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &[])?;
        self.inner.fail_op_unknown(&eff_caller, client_op_id, boot_id)
    }
    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<crate::backend::OpStatusRecord>, String> {
        let eff_caller = self.authorize_op_caller(caller, &[]).map_err(|e| e.to_string())?;
        self.inner.op_status(&eff_caller, client_op_id, current_boot_id)
    }
    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        self.require_admin("prune_events")?;
        self.inner.prune_events_through(through_seq)
    }
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.policy
            .authorize_ensure_table_for_backend(self.inner.as_ref(), schema.name)
            .map_err(|e| e.message)?;
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &crate::backend::TableSpec) -> Result<(), String> {
        self.policy
            .authorize_ensure_table_for_backend(self.inner.as_ref(), &spec.name)
            .map_err(|e| e.message)?;
        self.inner.ensure_table_spec(spec)
    }
    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.policy
            .execute_try_read_table(
                self.inner.as_ref(),
                &crate::backend::TableSpec::from(schema),
                req,
            )
            .map_err(|e| e.message)
    }
    fn try_read_table_spec(
        &self,
        spec: &crate::backend::TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.policy
            .execute_try_read_table(self.inner.as_ref(), spec, req)
            .map_err(|e| e.message)
    }
    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        self.policy
            .execute_table_revs(self.inner.as_ref(), tables)
            .map_err(|e| e.message)
    }
    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        self.policy
            .execute_active_nodes_page(self.inner.as_ref(), after_id, limit)
            .map_err(|e| e.message)
    }
    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        self.policy
            .execute_tagged_page(self.inner.as_ref(), req)
            .map_err(|e| e.message)
    }
    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        self.policy
            .execute_incoming_tree(self.inner.as_ref(), req)
            .map_err(|e| e.message)
    }
    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        self.policy
            .execute_events_page(self.inner.as_ref(), req)
            .map_err(|e| e.message)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return closed_subscription();
        }
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return closed_subscription();
        }
        self.inner.subscribe_all()
    }
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return closed_subscription();
        }
        self.inner.subscribe_filtered(handles, filter)
    }
    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        if matches!(self.policy, SessionReadPolicy::AllowAll) {
            self.inner.deleted_node_tags(id)
        } else {
            None
        }
    }
    fn isolate_edge_kind(&self, kind: &str) {
        if matches!(self.policy, SessionReadPolicy::AllowAll) {
            self.inner.isolate_edge_kind(kind);
        }
    }
    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.inner.isolated_edge_kinds()
    }
    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
    fn after_cursor(&self) -> Result<u64, String> {
        self.inner.after_cursor()
    }
    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        self.require_admin("advance_after_cursor")?;
        self.inner.advance_after_cursor(seq)
    }
    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        self.require_admin("advance_after_cursor_fenced")
            .map_err(CommitError::PermissionDenied)?;
        self.inner.advance_after_cursor_fenced(seq, lease_key, fencing_token)
    }
    fn is_distributed(&self) -> bool {
        self.inner.is_distributed()
    }
    fn is_remote_rpc(&self) -> bool {
        self.inner.is_remote_rpc()
    }
    fn simulate_scratch(
        &self,
        known_tables: &[crate::backend::TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        self.policy
            .authorize_scratch_request_for_backend(self.inner.as_ref(), req)
            .map_err(|e| e.message)?;
        if matches!(self.policy, SessionReadPolicy::AllowAll) {
            self.inner.simulate_scratch(known_tables, req)
        } else {
            crate::scratch::simulate_scratch_on_backend(Some(self), known_tables, req)
        }
    }
    fn simulate_scratch_empty(
        &self,
        known_tables: &[crate::backend::TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        self.policy
            .authorize_scratch_request_for_backend(self.inner.as_ref(), req)
            .map_err(|e| e.message)?;
        self.inner.simulate_scratch_empty(known_tables, req)
    }
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        if self.is_sibling {
            self.require_admin("file_action on sibling store")?;
        }
        let rel = validate_store_relative_path(path)?;
        match action {
            StoreFileAction::Write { overwrite: true, .. } | StoreFileAction::Delete => {
                self.require_admin("file overwrite/delete")?;
            }
            StoreFileAction::Write { overwrite: false, .. } => {
                self.policy
                    .authorize_file_write_noclobber_for_backend(
                        self.inner.as_ref(),
                        &rel,
                        self.auth_resolver.as_ref(),
                    )
                    .map_err(|e| e.message)?;
            }
            StoreFileAction::Read | StoreFileAction::Exists => {
                self.policy
                    .authorize_file_read_for_backend(
                        self.inner.as_ref(),
                        &rel,
                        self.auth_resolver.as_ref(),
                    )
                    .map_err(|e| e.message)?;
            }
        }
        self.inner.file_action(&rel, action)
    }
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        if self.is_sibling {
            self.require_admin("open_sibling from sibling store")?;
        }
        let primary_base = self
            .inner
            .path()
            .and_then(|pp| pp.file_name())
            .and_then(|n| n.to_str());
        let clean = validate_sibling_filename(filename, primary_base)?;
        self.policy
            .authorize_open_sibling_for_backend(
                self.inner.as_ref(),
                &self.allowed_siblings,
                &clean,
                self.auth_resolver.as_ref(),
            )
            .map_err(|e| e.message)?;
        Ok(self
            .inner
            .open_sibling(&clean)?
            .map(|b| Arc::new(Self {
                inner: b,
                policy: self.policy.clone(),
                allowed_siblings: self.allowed_siblings.clone(),
                auth_resolver: self.auth_resolver.clone(),
                is_sibling: true,
            }) as Arc<dyn StoreBackend>))
    }
    fn drop_table(&self, table: &str) -> Result<bool, String> {
        self.require_admin("drop_table")?;
        self.inner.drop_table(table)
    }
    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        self.require_admin("store/export")?;
        self.inner.export(req)
    }
    fn cancel_reconnect(&self) {
        if matches!(self.policy, SessionReadPolicy::AllowAll) {
            self.inner.cancel_reconnect();
        }
    }
    fn mutable_tag_prefixes(&self) -> Vec<String> {
        self.inner.mutable_tag_prefixes()
    }
    fn explicit_caller(&self) -> Option<Caller> {
        self.inner.explicit_caller()
    }
}

fn ops_claim_reserved_store(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| {
        let raw = match op {
            CommitOp::PutNode { owner, .. } => owner.as_str(),
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor.as_str(),
        };
        raw.trim() == STORE_PRINCIPAL
    })
}

fn infer_ops_actor(ops: &[CommitOp]) -> Option<String> {
    let mut seen: Option<String> = None;
    for op in ops {
        let raw = match op {
            CommitOp::PutNode { owner, .. } => owner.as_str(),
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor.as_str(),
        };
        let t = raw.trim();
        if t.is_empty() || t == OMITTED_ACTOR || t == STORE_PRINCIPAL || t == "human" {
            return None;
        }
        let canon = if is_actor_principal(t) {
            t.to_string()
        } else if !t.contains(':') && crate::backend::validate_id("principal", t).is_ok() {
            format!("agent:{t}")
        } else {
            return None;
        };
        match &seen {
            None => seen = Some(canon),
            Some(prev) if prev == &canon => {}
            Some(_) => return None,
        }
    }
    seen
}

#[cfg(test)]
mod session_scoped_backend_tests {
    use super::{SessionReadPolicy, SessionScopedBackend};
    use crate::backend::{StoreBackend, StoreFileAction, StoreRead, StoreReadResult};
    use crate::{MemoryBackend, Store};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    #[test]
    fn session_scoped_backend_enforces_file_action_authz() {
        let inner: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        inner.file_action("blobs/existing.txt", StoreFileAction::Write {
            data: b"orig".to_vec(),
            overwrite: false,
        }).unwrap();
        let store = Store::from_backend_unhooked(inner);
        let policy = SessionReadPolicy::Principal {
            bound: "agent:w1".into(),
            is_human: false,
            restricted_tables: BTreeSet::new(),
            multi_user: false,
            authorizer: None,
        };
        let wrapped = SessionScopedBackend::wrap_store(store, policy, BTreeSet::new(), None, false);

        let err_ow = wrapped
            .backend()
            .file_action("blobs/existing.txt", StoreFileAction::Write {
                data: b"clobber".to_vec(),
                overwrite: true,
            })
            .unwrap_err();
        assert!(err_ow.contains("permission denied"), "err={err_ow}");

        let err_del = wrapped
            .backend()
            .file_action("blobs/existing.txt", StoreFileAction::Delete)
            .unwrap_err();
        assert!(err_del.contains("permission denied"), "err={err_del}");

        let err_secret = wrapped
            .backend()
            .file_action("secrets/key.txt", StoreFileAction::Write {
                data: b"bad".to_vec(),
                overwrite: false,
            })
            .unwrap_err();
        assert!(err_secret.contains("permission denied"), "err={err_secret}");

        assert!(wrapped
            .backend()
            .file_action("blobs/new.txt", StoreFileAction::Write {
                data: b"ok".to_vec(),
                overwrite: false,
            })
            .is_ok());
    }

    #[test]
    fn is_event_visible_filters_inline_node_put_body_visibility_even_after_delete() {
        use crate::backend::Caller;
        use std::collections::HashMap;

        let inner = crate::memory::MemoryBackend::new();
        let owner = Caller::new("human:owner");
        let w1 = Caller::new("agent:w1");
        let store = Store::from_backend_unhooked(Arc::new(inner));

        // Create and delete restricted nodes so live-node lookup returns None; inline `payload.body`
        // visibility markers (and `payload.owner` when updated by `store`) must still gate replay.
        store
            .node_put(
                &owner,
                crate::backend::NodePutReq {
                    id: Some("del-owner".into()),
                    tags: vec!["note".into()],
                    body: serde_json::json!({"visibility": "owner_only", "secret": "s1"}),
                    expected_version: None,
                },
            )
            .unwrap();
        store.node_delete(&owner, "del-owner", None).unwrap();

        store
            .node_put(
                &w1,
                crate::backend::NodePutReq {
                    id: Some("del-priv".into()),
                    tags: vec!["note".into()],
                    body: serde_json::json!({"visibility": "private", "secret": "s2"}),
                    expected_version: None,
                },
            )
            .unwrap();
        // Update by privileged `store` keeps `owner: agent:w1` while setting `actor: store`.
        store
            .node_put(
                &Caller::new("store"),
                crate::backend::NodePutReq {
                    id: Some("del-priv".into()),
                    tags: vec!["note".into()],
                    body: serde_json::json!({"visibility": "private", "secret": "s2-v2"}),
                    expected_version: Some(1),
                },
            )
            .unwrap();
        store.node_delete(&w1, "del-priv", None).unwrap();

        let evs = store.events_since(0, Some(20)).unwrap();
        let w1_pol = SessionReadPolicy::Principal {
            bound: "agent:w1".into(),
            is_human: false,
            restricted_tables: BTreeSet::new(),
            multi_user: false,
            authorizer: None,
        };
        let w2_pol = SessionReadPolicy::Principal {
            bound: "agent:w2".into(),
            is_human: false,
            restricted_tables: BTreeSet::new(),
            multi_user: false,
            authorizer: None,
        };
        let owner_pol = SessionReadPolicy::Principal {
            bound: "human:owner".into(),
            is_human: true,
            restricted_tables: BTreeSet::new(),
            multi_user: false,
            authorizer: None,
        };

        let visible_puts = |pol: &SessionReadPolicy| -> Vec<(String, u64)> {
            let mut cache = HashMap::new();
            evs.iter()
                .filter(|e| {
                    e.kind == "node.put"
                        && pol.is_event_visible(store.backend().as_ref(), e, &mut cache).unwrap()
                })
                .map(|e| (e.target.clone(), e.payload["version"].as_u64().unwrap()))
                .collect()
        };

        assert_eq!(visible_puts(&w1_pol), vec![("del-priv".into(), 1), ("del-priv".into(), 2)]);
        assert!(visible_puts(&w2_pol).is_empty());
        assert_eq!(visible_puts(&owner_pol), vec![("del-owner".into(), 1)]);

        // `EventsQuery { omit_payload_body: true }` (direct and inside `Snapshot`) must still
        // filter using inline `payload.body` visibility markers, then strip `body` on survivors.
        let eq_req = StoreRead::EventsQuery {
            query: crate::backend::EventQuery {
                since_seq: 0,
                any_of: vec![crate::backend::EventFilter {
                    kinds: vec!["node.put".into()],
                    ..Default::default()
                }],
                omit_payload_body: true,
                limit: Some(20),
                ..Default::default()
            },
        };
        let query_puts = |pol: &SessionReadPolicy, in_snapshot: bool| -> Vec<(String, u64)> {
            let req = if in_snapshot {
                StoreRead::Snapshot { reads: vec![eq_req.clone()] }
            } else {
                eq_req.clone()
            };
            let res = pol.execute_read(store.backend().as_ref(), req).unwrap();
            let evs = match res {
                StoreReadResult::Events(v) => v,
                StoreReadResult::Snapshot(mut s) => match s.results.pop().unwrap() {
                    StoreReadResult::Events(v) => v,
                    other => panic!("unexpected snapshot item: {other:?}"),
                },
                other => panic!("unexpected result: {other:?}"),
            };
            for ev in &evs {
                assert!(ev.payload.get("body").is_none(), "body must be stripped: {ev:?}");
            }
            evs.into_iter()
                .map(|e| (e.target, e.payload["version"].as_u64().unwrap()))
                .collect()
        };
        for in_snap in [false, true] {
            assert_eq!(
                query_puts(&w1_pol, in_snap),
                vec![("del-priv".into(), 1), ("del-priv".into(), 2)]
            );
            assert!(query_puts(&w2_pol, in_snap).is_empty());
            assert_eq!(query_puts(&owner_pol, in_snap), vec![("del-owner".into(), 1)]);
            assert_eq!(query_puts(&SessionReadPolicy::AllowAll, in_snap).len(), 3);
        }
    }

    #[test]
    fn session_scoped_backend_allow_all_passes_conformance_and_matches_memory() {
        use crate::conformance::{
            assert_snapshot_parity, run_conformance_with_clock, BackendCapabilities,
            CONFORMANCE_INITIAL_CLOCK_MS,
        };
        use std::sync::atomic::{AtomicI64, Ordering};

        let caps = BackendCapabilities {
            persistent: true,
            has_path: false,
            is_distributed: false,
            is_remote_rpc: false,
            dynamic_table_ddl: true,
            commit_dedupe: true,
            op_reservation: true,
            prune_events: true,
            deleted_node_tags: true,
            advance_after_cursor: true,
            simulate_scratch: true,
            file_action: true,
            open_sibling: true,
            drop_table: true,
            table_revs: true,
            export: true,
            isolate_edge_kind: true,
            push_watch_filter: true,
        };

        let c_mem = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
        let cm = Arc::clone(&c_mem);
        let mem: Arc<dyn StoreBackend> =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cm.load(Ordering::SeqCst))));
        let mem_rep = run_conformance_with_clock(mem, caps, Some(&c_mem)).expect("memory");

        // Construct directly (bypassing wrap_store's AllowAll shortcut) so all
        // 39 forwarded StoreBackend methods execute through SessionScopedBackend.
        let c_sc = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
        let cs = Arc::clone(&c_sc);
        let inner: Arc<dyn StoreBackend> =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cs.load(Ordering::SeqCst))));
        let scoped: Arc<dyn StoreBackend> = Arc::new(SessionScopedBackend {
            inner,
            policy: SessionReadPolicy::AllowAll,
            allowed_siblings: BTreeSet::new(),
            auth_resolver: None,
            is_sibling: false,
        });
        let sc_rep =
            run_conformance_with_clock(scoped, caps, Some(&c_sc)).expect("session_scoped");
        assert_snapshot_parity("memory", &mem_rep.snapshot, "session_scoped", &sc_rep.snapshot)
            .expect("snapshot parity");
    }

    #[test]
    fn session_scoped_backend_enforces_principal_and_deny_all_on_forwarded_ops() {
        use crate::backend::{
            sha256_hex_json, CommitError, CommitMeta, CommitOp, OpCompletion, OpReserveResult,
            OpStatusKind, StoreRead, StoreReadResult,
        };
        use crate::export::StoreExportRequest;
        use crate::scratch::ScratchCommitRequest;
        use serde_json::json;

        let inner: Arc<dyn StoreBackend> =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(|| 1_700_000_123_000)));
        inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("priv-w2".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w2".into(),
                    body: json!({"visibility": "private", "secret": "hidden"}),
                }],
            )
            .unwrap();
        let w1 = SessionScopedBackend {
            inner: Arc::clone(&inner),
            policy: SessionReadPolicy::Principal {
                bound: "agent:w1".into(),
                is_human: false,
                restricted_tables: BTreeSet::new(),
                multi_user: false,
                authorizer: None,
            },
            allowed_siblings: BTreeSet::new(),
            auth_resolver: None,
            is_sibling: false,
        };
        assert_eq!(w1.now_ms(), 1_700_000_123_000);
        assert!(!w1.is_distributed() && !w1.is_remote_rpc());

        // Caller-scoped commit & two-phase op leases work for bound principal only.
        let put_w1 = CommitOp::PutNode {
            id: Some("pub-w1".into()),
            tags: vec!["note".into()],
            owner: "agent:w1".into(),
            body: json!({"ok": true}),
        };
        assert!(w1
            .commit_as_caller("agent:w1", &[], std::slice::from_ref(&put_w1), &[])
            .is_ok());
        assert!(matches!(
            w1.commit_as_caller("agent:w2", &[], std::slice::from_ref(&put_w1), &[]),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            w1.commit_as_caller("store", &[], std::slice::from_ref(&put_w1), &[]),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            w1.commit_as_caller(
                "agent:w1",
                &[],
                std::slice::from_ref(&put_w1),
                &["role:dev".into()]
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            w1.commit_with_meta("agent:w2", &[], &[put_w1], &CommitMeta::with_client_op_id("op1")),
            Err(CommitError::PermissionDenied(_))
        ));

        let h = sha256_hex_json(&json!({"op": 1}));
        assert_eq!(w1.reserve_op("agent:w1", "op-a", "b1", &h).unwrap(), OpReserveResult::Reserved);
        assert_eq!(w1.renew_op("agent:w1", "op-a", "b1").unwrap().status, OpStatusKind::Pending);
        assert!(matches!(
            w1.renew_op("agent:w2", "op-a", "b1"),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            w1.reserve_op("agent:w2", "op-b", "b1", &h),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            w1.lookup_commit_dedupe("agent:w2", "op-a", &h),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(w1.op_status("agent:w2", "op-a", "b1").unwrap_err().contains("permission denied"));
        let done = w1
            .complete_op(
                "agent:w1",
                "op-a",
                "b1",
                OpCompletion::Committed { seq: None, outcome: json!({}) },
            )
            .unwrap();
        assert_eq!(done.status, OpStatusKind::Committed);
        w1.reserve_op("agent:w1", "op-u", "b1", &h).unwrap();
        assert_eq!(
            w1.fail_op_unknown("agent:w1", "op-u", "b1").unwrap().unwrap().status,
            OpStatusKind::Unknown
        );

        // Admin-only ops fail closed; non-admin isolate_edge_kind / cancel_reconnect are no-ops.
        assert!(w1.prune_events_through(1).unwrap_err().contains("permission denied"));
        assert!(w1.drop_table("some_tbl").unwrap_err().contains("permission denied"));
        assert!(w1.advance_after_cursor(1).unwrap_err().contains("permission denied"));
        assert!(matches!(
            w1.advance_after_cursor_fenced(1, "lease:store:after_loop", 1),
            Err(CommitError::PermissionDenied(_))
        ));
        assert_eq!(inner.after_cursor().unwrap(), 0);
        assert!(w1
            .export(StoreExportRequest::Manifest { include_blobs: false })
            .unwrap_err()
            .contains("permission denied"));
        w1.isolate_edge_kind("conf_iso");
        assert!(inner.isolated_edge_kinds().is_empty());
        w1.cancel_reconnect();

        // Scoped simulate_scratch must not leak another principal's private node.
        let sreq = ScratchCommitRequest {
            reads: vec![StoreRead::Node { id: "priv-w2".into() }],
            ..Default::default()
        };
        let sresp = w1.simulate_scratch(&[], &sreq).unwrap();
        assert_eq!(
            sresp.reads.first().and_then(|o| o.result.as_ref()),
            Some(&StoreReadResult::Node(None))
        );
        assert!(w1.simulate_scratch_empty(&[], &sreq).unwrap().ok);

        // Non-AllowAll sessions must not observe deleted node tags.
        inner
            .commit(
                &[],
                &[CommitOp::DeleteNode { id: "priv-w2".into(), actor: "agent:w2".into() }],
            )
            .unwrap();
        assert_eq!(inner.deleted_node_tags("priv-w2"), Some(vec!["note".into()]));
        assert_eq!(w1.deleted_node_tags("priv-w2"), None);

        // DenyAll rejects caller-scoped, scratch, and admin ops.
        let deny = SessionScopedBackend {
            inner,
            policy: SessionReadPolicy::DenyAll,
            allowed_siblings: BTreeSet::new(),
            auth_resolver: None,
            is_sibling: false,
        };
        assert!(matches!(
            deny.reserve_op("agent:w1", "op-d", "b1", &h),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            deny.renew_op("agent:w1", "op-d", "b1"),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(deny.simulate_scratch_empty(&[], &sreq).is_err());
        assert!(deny.export(StoreExportRequest::Manifest { include_blobs: false }).is_err());
        assert!(deny.advance_after_cursor(1).unwrap_err().contains("permission denied"));
        assert!(matches!(
            deny.advance_after_cursor_fenced(1, "lease:store:after_loop", 1),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(deny.table_revs(&[]).unwrap_err().contains("permission denied"));
        assert!(deny
            .query_events_page(&crate::backend::EventsPageQuery::default())
            .unwrap_err()
            .contains("permission denied"));
        assert_eq!(deny.deleted_node_tags("priv-w2"), None);
    }
}
