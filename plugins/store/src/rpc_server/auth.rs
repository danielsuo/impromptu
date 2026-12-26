//! Server-side HMAC-SHA256 authentication, per-session caller authorization,
//! [`SessionReadPolicy`] visibility/table scoping, and `SessionScopedBackend` for
//! [`super`] (`store/*` RPC server).

use crate::backend::{
    canonical_caller_principal, is_actor_principal, is_human_principal,
    validate_multi_user_principal, validate_sibling_filename, validate_store_relative_path, Caller,
    CommitError, CommitOp, Handle, IncomingSummary, IncomingTreeQuery, IncomingTreeResult, Node,
    Precondition, StoreBackend, StoreEvent, StoreFileAction, StoreFileResult, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema, TaggedPageQuery, TaggedPageResult,
    DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::hooks::StoreHooks;
use crate::policy::{
    ct_eq_32, decode_hex_32, generate_store_secret, read_admin_token_env, read_admin_token_file,
    socket_admin_token_path, verify_store_auth_token, write_admin_token_file,
};
use crate::rpc::{
    commit_error_to_rpc, METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT,
    METHOD_STORE_COMPLETE_OP, METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE,
    METHOD_STORE_ENSURE_TABLES, METHOD_STORE_EXPORT, METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN,
    METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS,
    METHOD_STORE_READ, METHOD_STORE_RESERVE_OP, METHOD_STORE_SIMULATE_SCRATCH,
    METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
    METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY, METHOD_STORE_TAGGED_PAGE,
    METHOD_STORE_TRY_READ_TABLE, METHOD_STORE_WATCH,
};
use crate::scratch::ScratchCommitRequest;
use crate::Store;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const STORE_AUTH_SCOPE_ENV: &str = "IMP_STORE_AUTH_SCOPE";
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
/// while keeping `plugins/store` 100% domain-free.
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
}

pub(super) fn read_store_path_from_config(cfg_path: &Path) -> Option<String> {
    if !cfg_path.is_file() {
        return None;
    }
    let sc: crate::adapter::StoreConfig =
        impromptu_core::config::try_load_config_section(cfg_path, "store").ok()?;
    let raw = sc.path.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let low = raw.to_ascii_lowercase();
    if matches!(low.as_str(), "memory" | "memory://" | ":memory:" | "noop" | "noop://" | ":noop:")
        || raw.contains("://")
    {
        return Some(raw.to_string());
    }
    let resolved = impromptu_core::config::resolve_path(raw)?;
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
        use impromptu_core::plugin::env_or_process;
        let scope = env_or_process(env, STORE_AUTH_SCOPE_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let config_path = env_or_process(env, "IMP_CONFIG_PATH")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let plugin_roots = env
            .get("IMP_STORE_PLUGIN_ROOTS")
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("IMP_STORE_PLUGIN_ROOTS"))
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

    /// Attaches a host-supplied [`StoreInitFn`] invoked on each newly constructed authoritative
    /// hooked [`Store`] (whenever `ProtectedWrites` is active).
    pub fn with_store_initializer(mut self, init: StoreInitFn) -> Self {
        self.store_initializer = Some(init);
        self
    }

    pub fn store_initializer(&self) -> Option<&StoreInitFn> {
        self.store_initializer.as_ref()
    }
}

pub(super) async fn ensure_store_multi_user(store: &Store) -> Result<bool, RpcError> {
    let st = store.clone();
    super::run_blocking(move || st.set_multi_user(true).map_err(commit_error_to_rpc)).await
}

pub(super) async fn propagate_sibling_multi_user(
    primary: &Store,
    sibling: &Store,
    server_multi_user: bool,
    head_seq: u64,
) -> Result<u64, RpcError> {
    let (ps, ss) = (primary.clone(), sibling.clone());
    super::run_blocking(move || {
        let is_mu = server_multi_user
            || ps
                .is_multi_user()
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        if is_mu && ss.set_multi_user(true).map_err(commit_error_to_rpc)? {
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
}

impl StoreSessionAuth {
    pub fn new(server: StoreServerAuth) -> Self {
        let initial = if server.is_armed() {
            SessionIdentity::Unauthenticated
        } else {
            SessionIdentity::Unarmed
        };
        Self { server, identity: Arc::new(Mutex::new(initial)) }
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
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()) = SessionIdentity::Unarmed;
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
                if strict_multi_user {
                    validate_multi_user_principal("session principal", &bound)?;
                }
                if let Some(req) = req_trimmed {
                    let canon = if strict_multi_user {
                        validate_multi_user_principal("caller", req)?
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
    pub(super) async fn authorize_commit_for_store(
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
                            st.is_multi_user()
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
                }
            }
        }
    }
}

const RESTRICTED_AGENT_TABLES: &[&str] =
    &["devices", "pairings", "device_auth", "sessions", "access_tokens", "op_dedupe"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionReadPolicy {
    AllowAll,
    DenyAll,
    Principal {
        bound: String,
        is_human: bool,
        restricted_tables: BTreeSet<String>,
    },
}

fn has_visibility_marker(node: &Node, marker: &str) -> bool {
    crate::policy::node_has_visibility_marker(node, marker)
}

fn value_has_visibility_marker(val: &Value, marker: &str) -> bool {
    let tagged = format!("visibility:{marker}");
    if val
        .get("visibility")
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(marker))
    {
        return true;
    }
    val.get("tags").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|t| t.trim().eq_ignore_ascii_case(&tagged))
    })
}

fn retain_event_payload_body(req: StoreRead) -> StoreRead {
    match req {
        StoreRead::EventsQuery { mut query } => {
            query.omit_payload_body = false;
            StoreRead::EventsQuery { query }
        }
        StoreRead::Snapshot { reads } => StoreRead::Snapshot {
            reads: reads
                .into_iter()
                .map(|sub| match sub {
                    StoreRead::EventsQuery { mut query } => {
                        query.omit_payload_body = false;
                        StoreRead::EventsQuery { query }
                    }
                    other => other,
                })
                .collect(),
        },
        other => other,
    }
}

fn payload_has_visibility_marker(payload: &Value, marker: &str) -> bool {
    value_has_visibility_marker(payload, marker)
        || payload
            .get("body")
            .filter(|b| b.is_object())
            .is_some_and(|b| value_has_visibility_marker(b, marker))
}

fn backend_node_visible(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    node_id: &str,
    cache: &mut HashMap<String, bool>,
) -> Result<bool, RpcError> {
    if matches!(policy, SessionReadPolicy::AllowAll) {
        return Ok(true);
    }
    if matches!(policy, SessionReadPolicy::DenyAll) {
        return Ok(false);
    }
    let clean = node_id.strip_prefix("node:").unwrap_or(node_id);
    if let Some(&cached) = cache.get(clean) {
        return Ok(cached);
    }
    let visible = match backend.read(StoreRead::Node { id: clean.to_string() }) {
        Ok(StoreReadResult::Node(Some(node))) => policy.is_node_visible(&node),
        Ok(StoreReadResult::Node(None)) => true,
        Ok(_) => false,
        Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
    };
    cache.insert(clean.to_string(), visible);
    Ok(visible)
}

impl SessionReadPolicy {
    pub(crate) fn allows_owner_only(&self) -> bool {
        match self {
            Self::AllowAll => true,
            Self::DenyAll => false,
            Self::Principal { is_human, .. } => *is_human,
        }
    }

    pub(crate) fn is_node_visible(&self, node: &Node) -> bool {
        match self {
            Self::AllowAll => true,
            Self::DenyAll => false,
            Self::Principal { bound, is_human, .. } => {
                if has_visibility_marker(node, "owner_only") && !*is_human {
                    return false;
                }
                if (has_visibility_marker(node, "private") || has_visibility_marker(node, "self"))
                    && node.owner != *bound
                {
                    return false;
                }
                true
            }
        }
    }

    pub(crate) fn is_table_readable(&self, table: &str) -> bool {
        match self {
            Self::AllowAll => true,
            Self::DenyAll => false,
            Self::Principal { restricted_tables, .. } => {
                let low = table.trim().to_ascii_lowercase();
                !restricted_tables.contains(&low)
            }
        }
    }

    pub fn authorize_ensure_table(&self, table: &str) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot mutate table schemas",
            )),
            Self::Principal { bound, .. } => {
                if self.is_table_readable(table) {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot create or modify restricted table '{table}'"
                        ),
                    ))
                }
            }
        }
    }

    pub fn authorize_commit_tables(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        let who = match self {
            Self::Principal { bound, .. } => bound.as_str(),
            Self::DenyAll => "unauthenticated",
            Self::AllowAll => unreachable!(),
        };
        for p in preconditions {
            if let Precondition::TableVersion { table, .. } = p {
                if !self.is_table_readable(table) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: '{who}' cannot check precondition on restricted table '{table}'"
                    )));
                }
            }
        }
        for op in ops {
            let table = match op {
                CommitOp::TablePut { table, .. }
                | CommitOp::TablePatch { table, .. }
                | CommitOp::TableDelete { table, .. } => Some(table.as_str()),
                _ => None,
            };
            if let Some(table) = table {
                if !self.is_table_readable(table) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: '{who}' cannot mutate restricted table '{table}'"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Rejects commits whose `PutNode`/`PatchNode`/`DeleteNode`/`AddTags`/`RemoveTags` ops or
    /// `Precondition::NodeVersion`/`Precondition::EdgeExists` preconditions reference an existing
    /// active node invisible to this session (`visibility:owner_only` or foreign
    /// `visibility:private`/`visibility:self`), preventing exfiltration, declassification,
    /// overwrite, deletion, and existence/version probing.
    pub fn authorize_commit_nodes(
        &self,
        backend: &dyn StoreBackend,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        let who = match self {
            Self::Principal { bound, .. } => bound.as_str(),
            Self::DenyAll => {
                return Err(CommitError::PermissionDenied(
                    "permission denied: unauthenticated store client cannot commit".into(),
                ));
            }
            Self::AllowAll => unreachable!(),
        };
        let mut checked = BTreeSet::new();
        let mut check_id = |raw: &str| -> Result<(), CommitError> {
            let nid = raw.trim().strip_prefix("node:").unwrap_or(raw.trim());
            if nid.is_empty() || !checked.insert(nid.to_string()) {
                return Ok(());
            }
            match backend.read(StoreRead::Node { id: nid.to_string() }) {
                Ok(StoreReadResult::Node(Some(node))) => {
                    if !self.is_node_visible(&node) {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: '{who}' cannot access restricted node '{nid}'"
                        )));
                    }
                    Ok(())
                }
                Ok(StoreReadResult::Node(None)) | Ok(_) => Ok(()),
                Err(e) => Err(CommitError::Backend(e)),
            }
        };
        for p in preconditions {
            match p {
                Precondition::NodeVersion { id, .. } => check_id(id)?,
                Precondition::EdgeExists { src, dst, .. } => {
                    check_id(src)?;
                    if let Handle::Node(id) = dst {
                        check_id(id)?;
                    }
                }
                Precondition::TableVersion { .. } => {}
            }
        }
        for op in ops {
            match op {
                CommitOp::PutNode { id: Some(id), .. }
                | CommitOp::PatchNode { id, .. }
                | CommitOp::DeleteNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => check_id(id)?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn authorize_scratch_request(
        &self,
        req: &ScratchCommitRequest,
    ) -> Result<(), RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot run scratch simulations",
            ));
        }
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        self.authorize_commit_tables(&req.preconditions, &req.ops)
            .map_err(commit_error_to_rpc)?;
        for spec in &req.tables {
            if !self.is_table_readable(&spec.name) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "permission denied: cannot access restricted table '{}' in scratch",
                        spec.name
                    ),
                ));
            }
        }
        for rd in &req.reads {
            self.authorize_read_req(rd)?;
        }
        Ok(())
    }

    pub(crate) fn authorize_open_sibling(
        &self,
        allowed: &BTreeSet<String>,
        clean_filename: &str,
    ) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot open sibling stores",
            )),
            Self::Principal { bound, .. } => {
                if allowed.contains(clean_filename) {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot open sibling store '{clean_filename}'"
                        ),
                    ))
                }
            }
        }
    }

    pub(crate) fn authorize_file_read(&self, rel: &str) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot read store files",
            )),
            Self::Principal { is_human, bound, .. } => {
                if *is_human || rel.starts_with("blobs/") || rel.starts_with("artifacts/") {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot read store file '{rel}'"
                        ),
                    ))
                }
            }
        }
    }

    pub(crate) fn authorize_file_write_noclobber(&self, rel: &str) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot write store files",
            )),
            Self::Principal { is_human, bound, .. } => {
                if *is_human || rel.starts_with("blobs/") || rel.starts_with("artifacts/") {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot write store file '{rel}'"
                        ),
                    ))
                }
            }
        }
    }

    pub fn authorize_read_req(&self, req: &StoreRead) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => match req {
                StoreRead::HeadSeq => Ok(()),
                _ => Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: unauthenticated store client cannot read store data",
                )),
            },
            Self::Principal { bound, .. } => match req {
                StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                    if self.is_table_readable(table) {
                        Ok(())
                    } else {
                        Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "permission denied: principal '{bound}' cannot read restricted table '{table}'"
                            ),
                        ))
                    }
                }
                StoreRead::Snapshot { reads } => {
                    for r in reads {
                        self.authorize_read_req(r)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            },
        }
    }

    pub fn is_event_visible(
        &self,
        backend: &dyn StoreBackend,
        ev: &StoreEvent,
        cache: &mut HashMap<String, bool>,
    ) -> Result<bool, RpcError> {
        match self {
            Self::AllowAll => Ok(true),
            Self::DenyAll => Ok(false),
            Self::Principal { bound, is_human, .. } => {
                if ev.kind.starts_with("node.") {
                    if !ev.target.trim().is_empty() {
                        let clean = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
                        cache.remove(clean);
                    }
                    for key in ["id", "node_id"] {
                        if let Some(id) = ev.payload.get(key).and_then(Value::as_str) {
                            let clean = id.strip_prefix("node:").unwrap_or(id);
                            cache.remove(clean);
                        }
                    }
                }
                if let Some(rest) = ev.target.trim().strip_prefix("table:") {
                    let tbl = rest.split(':').next().unwrap_or("").trim();
                    if !tbl.is_empty() && !self.is_table_readable(tbl) {
                        return Ok(false);
                    }
                }
                if let Some(tbl) = ev.payload.get("table").and_then(Value::as_str) {
                    if !tbl.trim().is_empty() && !self.is_table_readable(tbl) {
                        return Ok(false);
                    }
                }
                if (payload_has_visibility_marker(&ev.payload, "owner_only")
                    || payload_has_visibility_marker(&ev.payload, "owner-only"))
                    && !*is_human
                {
                    return Ok(false);
                }
                if (payload_has_visibility_marker(&ev.payload, "private")
                    || payload_has_visibility_marker(&ev.payload, "self"))
                    && ev
                        .payload
                        .get("owner")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&ev.actor)
                        != *bound
                {
                    return Ok(false);
                }
                if !ev.target.trim().is_empty()
                    && !backend_node_visible(self, backend, &ev.target, cache)?
                {
                    return Ok(false);
                }
                for key in ["id", "node_id", "src", "dst", "root_id"] {
                    if let Some(id) = ev.payload.get(key).and_then(Value::as_str) {
                        if !id.trim().is_empty() && !backend_node_visible(self, backend, id, cache)? {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
        }
    }

    pub(crate) fn filter_read_result(
        &self,
        backend: &dyn StoreBackend,
        req: &StoreRead,
        res: StoreReadResult,
        cache: &mut HashMap<String, bool>,
    ) -> Result<StoreReadResult, RpcError> {
        if matches!(self, Self::AllowAll) {
            return Ok(res);
        }
        match res {
            StoreReadResult::Node(Some(node)) => {
                if self.is_node_visible(&node) {
                    Ok(StoreReadResult::Node(Some(node)))
                } else {
                    let who = match self {
                        Self::Principal { bound, .. } => bound.as_str(),
                        _ => "unauthenticated",
                    };
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: '{who}' cannot read restricted node '{}'",
                            node.id
                        ),
                    ))
                }
            }
            StoreReadResult::Nodes(nodes) => Ok(StoreReadResult::Nodes(
                nodes.into_iter().filter(|n| self.is_node_visible(n)).collect(),
            )),
            StoreReadResult::TagCounts(counts) => {
                if self.allows_owner_only() {
                    Ok(StoreReadResult::TagCounts(counts))
                } else {
                    // Strip `visibility:owner_only` marker itself; aggregate counts for ordinary
                    // tags avoid full-table scans here while `Nodes`/`NodeTagEntries` filter per-node.
                    Ok(StoreReadResult::TagCounts(
                        counts
                            .into_iter()
                            .filter(|tc| !tc.tag.eq_ignore_ascii_case("visibility:owner_only"))
                            .collect(),
                    ))
                }
            }
            StoreReadResult::NodeTagEntries(entries) => {
                let mut out = Vec::with_capacity(entries.len());
                for entry in entries {
                    if !self.allows_owner_only()
                        && entry.tag.eq_ignore_ascii_case("visibility:owner_only")
                    {
                        continue;
                    }
                    if backend_node_visible(self, backend, &entry.node_id, cache)? {
                        out.push(entry);
                    }
                }
                Ok(StoreReadResult::NodeTagEntries(out))
            }
            StoreReadResult::Edges(edges) => {
                let mut out = Vec::with_capacity(edges.len());
                for e in edges {
                    if backend_node_visible(self, backend, &e.src, cache)?
                        && backend_node_visible(self, backend, &e.dst, cache)?
                    {
                        out.push(e);
                    }
                }
                Ok(StoreReadResult::Edges(out))
            }
            StoreReadResult::Events(events) => {
                let project_query = match req {
                    StoreRead::EventsQuery { query } if query.omit_payload_body => Some(query),
                    _ => None,
                };
                let mut out = Vec::with_capacity(events.len());
                for mut ev in events {
                    if self.is_event_visible(backend, &ev, cache)? {
                        if let Some(q) = project_query {
                            q.project(&mut ev);
                        }
                        out.push(ev);
                    }
                }
                Ok(StoreReadResult::Events(out))
            }
            StoreReadResult::Snapshot(mut snap) => {
                let reqs = match req {
                    StoreRead::Snapshot { reads } => reads.as_slice(),
                    _ => &[],
                };
                let mut filtered = Vec::with_capacity(snap.results.len());
                for (idx, item) in snap.results.into_iter().enumerate() {
                    let sub_req = reqs.get(idx).unwrap_or(&StoreRead::HeadSeq);
                    filtered.push(self.filter_read_result(backend, sub_req, item, cache)?);
                }
                snap.results = filtered;
                Ok(StoreReadResult::Snapshot(snap))
            }
            other => Ok(other),
        }
    }

    pub fn execute_read(
        &self,
        backend: &dyn StoreBackend,
        req: StoreRead,
    ) -> Result<StoreReadResult, RpcError> {
        self.authorize_read_req(&req)?;
        // Non-AllowAll sessions inspect inline `payload.body` visibility markers in
        // `is_event_visible`, so retain `body` during the backend read and strip it
        // inside `filter_read_result` only after visibility succeeds.
        let backend_req = if matches!(self, Self::AllowAll) {
            req.clone()
        } else {
            retain_event_payload_body(req.clone())
        };
        let res = backend
            .read(backend_req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let mut cache = HashMap::new();
        self.filter_read_result(backend, &req, res, &mut cache)
    }

    pub(crate) fn execute_active_nodes_page(
        &self,
        backend: &dyn StoreBackend,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, RpcError> {
        match self {
            Self::AllowAll => backend
                .active_nodes_page(after_id, limit)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e)),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot read nodes",
            )),
            Self::Principal { .. } => {
                let cap = limit.clamp(1, 5000);
                let mut cursor = after_id.map(str::to_string);
                let mut out = Vec::new();
                while out.len() < cap {
                    let batch = backend
                        .active_nodes_page(cursor.as_deref(), cap)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    if batch.is_empty() {
                        break;
                    }
                    let done = batch.len() < cap;
                    cursor = batch.last().map(|n| n.id.clone());
                    for n in batch {
                        if self.is_node_visible(&n) {
                            out.push(n);
                            if out.len() >= cap {
                                break;
                            }
                        }
                    }
                    if done {
                        break;
                    }
                }
                Ok(out)
            }
        }
    }

    pub(crate) fn execute_tagged_page(
        &self,
        backend: &dyn StoreBackend,
        req: &TaggedPageQuery,
    ) -> Result<TaggedPageResult, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot query tagged pages",
            ));
        }
        if matches!(self, Self::AllowAll) {
            return backend
                .query_tagged_page(req)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e));
        }
        let want = req.limit.unwrap_or(100).clamp(1, 500);
        let mut cur_ts = req.before_ts;
        let mut cur_id = req.before_id.clone();
        let mut visible = Vec::with_capacity(want + 1);
        let mut cache = HashMap::new();
        let mut backend_exhausted = false;

        while visible.len() <= want {
            let batch_lim = (want + 1 - visible.len()).clamp(32, 500);
            let batch_req = TaggedPageQuery {
                before_ts: cur_ts,
                before_id: cur_id.clone(),
                limit: Some(batch_lim),
                ..req.clone()
            };
            let raw_page = backend
                .query_tagged_page(&batch_req)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let raw_empty = raw_page.items.is_empty();
            let next_cursor = (
                raw_page.next_before_ts.or_else(|| raw_page.items.last().map(|it| it.created_at)),
                raw_page
                    .next_before_id
                    .clone()
                    .or_else(|| raw_page.items.last().map(|it| it.node.id.clone())),
            );

            for mut item in raw_page.items {
                if !self.is_node_visible(&item.node) {
                    continue;
                }
                if !self.allows_owner_only() {
                    item.tag_entries
                        .retain(|e| !e.tag.eq_ignore_ascii_case("visibility:owner_only"));
                }
                let mut filtered_edges = Vec::with_capacity(item.out_edges.len());
                for edge in item.out_edges {
                    if backend_node_visible(self, backend, &edge.dst, &mut cache)? {
                        filtered_edges.push(edge);
                    }
                }
                item.out_edges = filtered_edges;
                if let Some(spec) = req.incoming_summary.as_ref().filter(|_| item.incoming_summary.is_some()) {
                    let tree = self.execute_incoming_tree(
                        backend,
                        &IncomingTreeQuery {
                            root_id: item.node.id.clone(),
                            edge_kinds: spec.edge_kinds.clone(),
                            exclusion: spec.exclusion.clone(),
                            max_nodes: spec.max_descendants,
                            limit: Some(500),
                            ..Default::default()
                        },
                    )?;
                    if tree.items.is_empty() {
                        item.incoming_summary = None;
                    } else {
                        let max_owners = spec.max_owners.min(16);
                        let mut owners = Vec::new();
                        for it in &tree.items {
                            if owners.len() >= max_owners {
                                break;
                            }
                            if !owners.contains(&it.node.owner) {
                                owners.push(it.node.owner.clone());
                            }
                        }
                        let last = tree.items.last();
                        item.incoming_summary = Some(IncomingSummary {
                            count: tree.items.len(),
                            last_created_at: last.map(|it| it.edge.created_at),
                            last_id: last.map(|it| it.node.id.clone()),
                            owners,
                        });
                    }
                }
                visible.push(item);
                if visible.len() > want {
                    break;
                }
            }

            if raw_page.exhausted || raw_empty {
                backend_exhausted = true;
                break;
            }
            if visible.len() > want {
                break;
            }
            if next_cursor.0.is_none()
                || next_cursor.1.is_none()
                || (next_cursor.0 == cur_ts && next_cursor.1 == cur_id)
            {
                backend_exhausted = true;
                break;
            }
            cur_ts = next_cursor.0;
            cur_id = next_cursor.1;
        }

        let has_more = visible.len() > want;
        if has_more {
            visible.truncate(want);
        }
        let exhausted = !has_more && backend_exhausted;
        let (next_before_ts, next_before_id) = if exhausted {
            (None, None)
        } else {
            visible
                .last()
                .map(|it| (Some(it.created_at), Some(it.node.id.clone())))
                .unwrap_or((None, None))
        };
        Ok(TaggedPageResult { items: visible, exhausted, next_before_ts, next_before_id })
    }

    pub(crate) fn execute_incoming_tree(
        &self,
        backend: &dyn StoreBackend,
        req: &IncomingTreeQuery,
    ) -> Result<IncomingTreeResult, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot query incoming trees",
            ));
        }
        let mut cache = HashMap::new();
        if !matches!(self, Self::AllowAll)
            && !backend_node_visible(self, backend, &req.root_id, &mut cache)?
        {
            let who = match self {
                Self::Principal { bound, .. } => bound.as_str(),
                _ => "unauthenticated",
            };
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!(
                    "permission denied: '{who}' cannot read restricted root node '{}'",
                    req.root_id
                ),
            ));
        }
        let mut tree = backend
            .query_incoming_tree(req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        if matches!(self, Self::AllowAll) {
            return Ok(tree);
        }
        tree.items.retain(|item| self.is_node_visible(&item.node));
        let mut visible_tags = Vec::with_capacity(tree.tag_entries.len());
        for entry in tree.tag_entries {
            if !self.allows_owner_only() && entry.tag.eq_ignore_ascii_case("visibility:owner_only")
            {
                continue;
            }
            if backend_node_visible(self, backend, &entry.node_id, &mut cache)? {
                visible_tags.push(entry);
            }
        }
        tree.tag_entries = visible_tags;
        Ok(tree)
    }

    pub fn execute_try_read_table(
        &self,
        backend: &dyn StoreBackend,
        spec: &crate::backend::TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot read tables",
            ));
        }
        if !self.is_table_readable(&spec.name) {
            let who = match self {
                Self::Principal { bound, .. } => bound.as_str(),
                _ => "unauthenticated",
            };
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!(
                    "permission denied: '{who}' cannot read restricted table '{}'",
                    spec.name
                ),
            ));
        }
        self.authorize_read_req(&req)?;
        backend
            .try_read_table_spec(spec, req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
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
/// `plugins/store/verifiers/contract_matrix.toml` by `store-contract-parity`.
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
    (METHOD_STORE_TRY_READ_TABLE, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_COMMIT, StoreMethodAuthTier::ScopedWrite),
    (METHOD_STORE_SIMULATE_SCRATCH, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_FILE_ACTION, StoreMethodAuthTier::ScopedRead),
    (METHOD_STORE_RESERVE_OP, StoreMethodAuthTier::ScopedWrite),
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

pub(super) struct SessionScopedBackend {
    pub(super) inner: Arc<dyn StoreBackend>,
    pub(super) policy: SessionReadPolicy,
    pub(super) allowed_siblings: BTreeSet<String>,
}

impl SessionScopedBackend {
    pub(super) fn wrap_store(
        store: Store,
        policy: SessionReadPolicy,
        allowed_siblings: BTreeSet<String>,
    ) -> Store {
        if matches!(policy, SessionReadPolicy::AllowAll) {
            return store;
        }
        let pw = store.protected_writes().clone();
        let hooks = store.hooks().cloned();
        let scoped: Arc<dyn StoreBackend> = Arc::new(Self {
            inner: store.backend().clone(),
            policy,
            allowed_siblings,
        });
        let wrapped = Store::from_backend_unhooked(scoped).with_protected_writes(pw);
        match hooks {
            Some(h) => wrapped.with_hooks(h),
            None => wrapped,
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

impl StoreBackend for SessionScopedBackend {
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.policy
            .execute_read(self.inner.as_ref(), req)
            .map_err(|e| e.message)
    }
    fn commit(
        &self,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
    ) -> Result<crate::backend::CommitResult, CommitError> {
        self.policy.authorize_commit_tables(preconditions, ops)?;
        self.policy.authorize_commit_nodes(self.inner.as_ref(), preconditions, ops)?;
        self.inner.commit(preconditions, ops)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
        meta: &crate::backend::CommitMeta,
    ) -> Result<crate::backend::CommitResult, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, &meta.delegated_tags)?;
        self.policy.authorize_commit_tables(preconditions, ops)?;
        self.policy.authorize_commit_nodes(self.inner.as_ref(), preconditions, ops)?;
        self.inner.commit_with_meta(&eff_caller, preconditions, ops, meta)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[crate::backend::Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<crate::backend::CommitResult, CommitError> {
        let eff_caller = self.authorize_op_caller(caller, delegated_tags)?;
        self.policy.authorize_commit_tables(preconditions, ops)?;
        self.policy.authorize_commit_nodes(self.inner.as_ref(), preconditions, ops)?;
        self.inner.commit_as_caller(&eff_caller, preconditions, ops, delegated_tags)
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
        self.policy.authorize_ensure_table(schema.name).map_err(|e| e.message)?;
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &crate::backend::TableSpec) -> Result<(), String> {
        self.policy.authorize_ensure_table(&spec.name).map_err(|e| e.message)?;
        self.inner.ensure_table_spec(spec)
    }
    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return Err("permission denied: unauthenticated store client cannot read tables".into());
        }
        if !self.policy.is_table_readable(schema.name) {
            return Err(format!("permission denied: cannot read restricted table '{}'", schema.name));
        }
        self.policy.authorize_read_req(&req).map_err(|e| e.message)?;
        self.inner.try_read_table(schema, req)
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
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        self.inner.subscribe_filtered(handles, filter)
    }
    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        self.inner.deleted_node_tags(id)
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
        self.inner.advance_after_cursor(seq)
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
        self.policy.authorize_scratch_request(req).map_err(|e| e.message)?;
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
        self.policy.authorize_scratch_request(req).map_err(|e| e.message)?;
        self.inner.simulate_scratch_empty(known_tables, req)
    }
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let rel = validate_store_relative_path(path)?;
        match action {
            StoreFileAction::Write { overwrite: true, .. } | StoreFileAction::Delete => {
                self.require_admin("file overwrite/delete")?;
            }
            StoreFileAction::Write { overwrite: false, .. } => {
                self.policy.authorize_file_write_noclobber(&rel).map_err(|e| e.message)?;
            }
            StoreFileAction::Read | StoreFileAction::Exists => {
                self.policy.authorize_file_read(&rel).map_err(|e| e.message)?;
            }
        }
        self.inner.file_action(&rel, action)
    }
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let primary_base = self
            .inner
            .path()
            .and_then(|pp| pp.file_name())
            .and_then(|n| n.to_str());
        let clean = validate_sibling_filename(filename, primary_base)?;
        self.policy
            .authorize_open_sibling(&self.allowed_siblings, &clean)
            .map_err(|e| e.message)?;
        Ok(self
            .inner
            .open_sibling(&clean)?
            .map(|b| Arc::new(Self {
                inner: b,
                policy: self.policy.clone(),
                allowed_siblings: self.allowed_siblings.clone(),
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
        };
        let wrapped = SessionScopedBackend::wrap_store(store, policy, BTreeSet::new());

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
        };
        let w2_pol = SessionReadPolicy::Principal {
            bound: "agent:w2".into(),
            is_human: false,
            restricted_tables: BTreeSet::new(),
        };
        let owner_pol = SessionReadPolicy::Principal {
            bound: "human:owner".into(),
            is_human: true,
            restricted_tables: BTreeSet::new(),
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
        // 36 forwarded StoreBackend methods execute through SessionScopedBackend.
        let c_sc = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
        let cs = Arc::clone(&c_sc);
        let inner: Arc<dyn StoreBackend> =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cs.load(Ordering::SeqCst))));
        let scoped: Arc<dyn StoreBackend> = Arc::new(SessionScopedBackend {
            inner,
            policy: SessionReadPolicy::AllowAll,
            allowed_siblings: BTreeSet::new(),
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
            },
            allowed_siblings: BTreeSet::new(),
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

        // DenyAll rejects caller-scoped, scratch, and admin ops.
        let deny = SessionScopedBackend {
            inner,
            policy: SessionReadPolicy::DenyAll,
            allowed_siblings: BTreeSet::new(),
        };
        assert!(matches!(
            deny.reserve_op("agent:w1", "op-d", "b1", &h),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(deny.simulate_scratch_empty(&[], &sreq).is_err());
        assert!(deny.export(StoreExportRequest::Manifest { include_blobs: false }).is_err());
    }
}
