//! Backend-agnostic `core::rpc` server for `store/*` shared by `impromptu-store` and external
//! [`StoreBackend`] plugins.

use crate::adapter::DEFAULT_STORE_ALIAS;
use crate::backend::{
    canonical_caller_principal, is_actor_principal, validate_droppable_table,
    validate_sibling_filename, validate_store_relative_path, Caller, CommitError, CommitOp, Handle,
    StoreBackend, StoreFileAction, StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL,
    MAX_STORE_FILE_ACTION_BYTES, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::hooks::StoreHooks;
use crate::policy::{
    ct_eq_32, decode_hex_32, generate_store_secret, read_admin_token_env,
    read_admin_token_file, socket_admin_token_path, verify_store_auth_token,
    write_admin_token_file,
};
use crate::pubsub::event_matches_handles_isolated;
use crate::rpc::{
    commit_error_to_rpc, StoreCloseParams, StoreCloseResult, StoreCommitParams,
    StoreCompleteOpParams, StoreDropTableParams, StoreDropTableResult, StoreEnsureTableParams,
    StoreFailOpUnknownParams, StoreFileActionParams, StoreOpStatusParams, StoreOpStatusResult,
    StoreOpenParams, StoreOpenResult, StoreOpenSiblingParams, StoreOpenSiblingResult,
    StorePruneEventsParams, StorePruneEventsResult, StoreReadParams, StoreReserveOpParams,
    StoreSimulateScratchParams, StoreTryReadTableParams, StoreTryReadTableResult, StoreWatchEnded,
    StoreWatchParams, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT, METHOD_STORE_COMPLETE_OP,
    METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE, METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_OPEN, METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS,
    METHOD_STORE_PRUNE_EVENTS, METHOD_STORE_READ, METHOD_STORE_RESERVE_OP,
    METHOD_STORE_SIMULATE_SCRATCH, METHOD_STORE_TRY_READ_TABLE, METHOD_STORE_WATCH,
};
use crate::scratch::simulate_scratch_commit;
#[cfg(feature = "sqlite")]
use crate::sqlite::SqliteBackend;
use crate::tools::{StoreRouter, StoreSlot};
use crate::{MemoryBackend, NoopBackend, Store};
use crate::rpc::StoreOkResult;
use impromptu_core::plugin::{
    register_plugin_lifecycle,
    HostContext,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::ToolCallResult;
use impromptu_core::child::{arm_parent_death_signal, spawn_signal_shutdown};
#[cfg(unix)]
use impromptu_core::child::{is_die_with_parent_enabled, parent_pid};
use impromptu_core::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_turn::DoorClass;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

pub const STORE_AUTH_SCOPE_ENV: &str = "IMP_STORE_AUTH_SCOPE";
/// Default periodic `cron.tick` cadence on live non-readonly authoritative stores that have at
/// least one installed store hook subscribing to `"cron.tick"` (e.g. `AttentionCap` coalesced wake
/// flush, `ActorLiveness` stale-heartbeat sweep, and `PathLocks` lease TTL sweep). Idle ticks emit
/// zero writes; stores with no `"cron.tick"` subscribers spawn no background task.
pub const DEFAULT_STORE_CRON_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Server-side HMAC-SHA256 authentication & OOP store-plugin hosting configuration shared by
/// `impromptu-store` (SQLite/memory) and external store servers.
#[derive(Clone, Default)]
pub struct StoreServerAuth {
    secret: Option<[u8; 32]>,
    scope: Option<String>,
    config_path: Option<PathBuf>,
    plugin_roots: Vec<PathBuf>,
    preinstalled_hooks: Option<Arc<StoreHooks>>,
    cron_tick_interval: Option<Duration>,
    shutdown: Option<CancellationToken>,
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
        Self {
            secret,
            scope,
            config_path,
            plugin_roots,
            preinstalled_hooks: None,
            cron_tick_interval: None,
            shutdown: None,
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
        let req_trimmed = requested_caller.map(str::trim).filter(|s| !s.is_empty());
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
                if let Some(req) = req_trimmed {
                    let canon =
                        canonical_caller_principal(req).map_err(CommitError::Validation)?;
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
                    Some(req) => {
                        canonical_caller_principal(req).map_err(CommitError::Validation)?
                    }
                    None => infer_ops_actor(ops)
                        .unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.to_string()),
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
        let (caller, _) = self
            .authorize_commit(Some(&fallback.principal), &[], &[])
            .map_err(commit_error_to_rpc)?;
        Ok(caller)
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

/// Builds an authoritative hooked [`Store`] over `backend`, loads any configured `scope = "store"`
/// OOP plugins via [`impromptu_turn::plugin::ExecPlugins`], and replays unapplied
/// `events.seq > after_cursor` through `store.commit.after`.
///
/// When `auth.is_armed()` is true, client-supplied `open_config_path` is rejected unless called
/// via [`build_authoritative_store_for_session`] with an authenticated `SessionIdentity::Admin`
/// session (preventing `agent:*` or unauthenticated callers from disabling `ProtectedWrites` or
/// loading untrusted `[plugins]`).
pub async fn build_authoritative_store(
    store_key: String,
    backend: Arc<dyn StoreBackend>,
    shared_hooks: Option<Arc<StoreHooks>>,
    auth: &StoreServerAuth,
    open_config_path: Option<&str>,
    read_only: bool,
) -> Result<Store, String> {
    build_authoritative_store_inner(
        store_key,
        backend,
        shared_hooks,
        auth,
        open_config_path,
        !auth.is_armed(),
        read_only,
    )
    .await
}

/// Session-aware variant of [`build_authoritative_store`] enforcing `session.allows_admin_config()`
/// before honoring any client-supplied `open_config_path` on an armed store server.
pub async fn build_authoritative_store_for_session(
    store_key: String,
    backend: Arc<dyn StoreBackend>,
    shared_hooks: Option<Arc<StoreHooks>>,
    session: &StoreSessionAuth,
    open_config_path: Option<&str>,
    read_only: bool,
) -> Result<Store, String> {
    build_authoritative_store_inner(
        store_key,
        backend,
        shared_hooks,
        session.server(),
        open_config_path,
        session.allows_admin_config(),
        read_only,
    )
    .await
}

async fn build_authoritative_store_inner(
    store_key: String,
    backend: Arc<dyn StoreBackend>,
    shared_hooks: Option<Arc<StoreHooks>>,
    auth: &StoreServerAuth,
    open_config_path: Option<&str>,
    allow_client_config: bool,
    read_only: bool,
) -> Result<Store, String> {
    let raw_override = open_config_path.map(str::trim).filter(|s| !s.is_empty());
    if !allow_client_config && (open_config_path.is_some() || raw_override.is_some()) {
        return Err(
            "permission denied: only admin callers may supply config_path on an armed store"
                .into(),
        );
    }
    if let Some(hooks) = auth.preinstalled_hooks().cloned() {
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        if !read_only {
            store.replay_after_cursor().await?;
            store.start_periodic_cron_tick(auth.cron_tick_interval(), auth.shutdown().cloned());
        }
        return Ok(store);
    }
    let cfg_override = if allow_client_config {
        raw_override.map(PathBuf::from)
    } else {
        None
    };
    let cfg_path = cfg_override.as_deref().or_else(|| auth.config_path());
    // When the operator armed the server with an explicit `auth.config_path()`, `ProtectedWrites`
    // enablement is governed strictly by the operator's server config (never weakened by a
    // per-request `store/open` override); otherwise admin/unarmed `cfg_path` applies.
    let pw_cfg_path = if auth.is_armed() && auth.config_path().is_some() {
        auth.config_path()
    } else {
        cfg_path
    };
    let disable_protected_writes = match pw_cfg_path {
        Some(p) if p.is_file() => {
            let root_val = impromptu_core::config::load_config_json(p)?;
            let root_obj = root_val.as_object();
            if let Some(obj) = root_obj {
                impromptu_core::config::reject_legacy_plugin_config_keys(obj, Some(p))?;
            }
            let entry = impromptu_core::plugin::resolve_named_plugin_group(
                root_obj,
                "store",
                "protected_writes",
                true,
                None,
                None,
            )?;
            if let Some(obj) = entry.config.as_object().filter(|m| !m.is_empty()) {
                let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                return Err(format!(
                    "invalid [plugins.protected_writes] config in {}: unexpected keys {:?}",
                    p.display(),
                    keys
                ));
            }
            !entry.enabled
        }
        _ => false,
    };
    let store = match shared_hooks {
        Some(hooks) => Store::from_backend_unhooked(backend).with_hooks(hooks),
        None => {
            let mut s = Store::from_backend_unhooked(backend);
            if disable_protected_writes {
                s = s.without_protected_writes();
            }
            s.ensure_hooks(store_key.clone())?
        }
    };
    if !read_only && (cfg_path.is_some() || !auth.plugin_roots().is_empty()) {
        let roots = auth.plugin_roots().to_vec();
        let host_ctx = HostContext {
            store_target: Some(store_key),
            principal: Some(STORE_PRINCIPAL.to_string()),
            ..Default::default()
        };
        if let Some(hooks) = store.hooks() {
            hooks.load_oop_store_plugins(cfg_path, &roots, host_ctx).await?;
        }
    }
    if !read_only {
        store.replay_after_cursor().await?;
        store.start_periodic_cron_tick(auth.cron_tick_interval(), auth.shutdown().cloned());
    }
    Ok(store)
}

pub struct OpenedStore {
    pub backend: Arc<dyn StoreBackend>,
    pub backend_name: String,
    pub path: Option<String>,
    pub shared_hooks: Option<Arc<StoreHooks>>,
}

pub trait StoreServerOpener: Send + Sync + 'static {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError>;

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        Ok(None)
    }
}

#[cfg(feature = "sqlite")]
#[derive(Debug, Default, Clone, Copy)]
pub struct SqliteStoreOpener;

#[cfg(feature = "sqlite")]
impl StoreServerOpener for SqliteStoreOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let raw = params.target.trim();
        if raw.is_empty() {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, "store target must be non-empty"));
        }
        if raw == "memory" || raw == "memory://" {
            return Ok(OpenedStore {
                backend: Arc::new(MemoryBackend::new()),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            });
        }
        if raw.contains("://") && !raw.starts_with("sqlite://") {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!("unsupported sqlite store target '{raw}'"),
            ));
        }
        let path_str = raw.strip_prefix("sqlite://").unwrap_or(raw);
        let backend = SqliteBackend::open(Path::new(path_str))
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        Ok(OpenedStore {
            backend: Arc::new(backend),
            backend_name: "sqlite".into(),
            path: Some(path_str.to_string()),
            shared_hooks: None,
        })
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let target = std::env::var("IMP_STORE_TARGET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("IMP_STORE_PATH").ok().filter(|s| !s.trim().is_empty()));
        let Some(target) = target else { return Ok(None) };
        let opened = self.open(&StoreOpenParams { target, ..Default::default() })?;
        Ok(Some(("default".into(), opened)))
    }
}

/// Pure in-memory opener (always available even without the `sqlite` feature).
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryStoreServerOpener;

impl StoreServerOpener for MemoryStoreServerOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let raw = params.target.trim();
        let low = raw.to_ascii_lowercase();
        if matches!(low.as_str(), "memory" | "memory://" | ":memory:") {
            return Ok(OpenedStore {
                backend: Arc::new(MemoryBackend::new()),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            });
        }
        if matches!(low.as_str(), "noop" | "noop://" | ":noop:") {
            return Ok(OpenedStore {
                backend: Arc::new(NoopBackend::new()),
                backend_name: "noop".into(),
                path: None,
                shared_hooks: None,
            });
        }
        Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("memory store opener cannot open '{raw}'"),
        ))
    }
}

fn normalize_store_cache_key(path_str: &str) -> PathBuf {
    let p = Path::new(path_str);
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()).join(name)
        }
        _ => p.to_path_buf(),
    }
}

type SharedStoreCache =
    Mutex<HashMap<PathBuf, (Weak<dyn StoreBackend>, Weak<StoreHooks>, String)>>;

/// Wraps a [`StoreServerOpener`] to share one [`StoreBackend`] + one [`StoreHooks`] (commit gate,
/// single-flight `.after` queue, and [`PublishHub`]) per canonical file path across concurrent
/// `store/open` RPC clients.
pub struct SharedStoreOpener<T> {
    inner: T,
    cache: SharedStoreCache,
}

impl<T> SharedStoreOpener<T> {
    pub fn new(inner: T) -> Self {
        Self { inner, cache: Mutex::new(HashMap::new()) }
    }
}

impl<T: StoreServerOpener> StoreServerOpener for SharedStoreOpener<T> {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let raw = params.target.trim();
        let file_key = if raw.is_empty()
            || raw == "memory"
            || raw == "memory://"
            || (raw.contains("://") && !raw.starts_with("sqlite://"))
        {
            None
        } else {
            let path_str = raw.strip_prefix("sqlite://").unwrap_or(raw);
            Some((path_str.to_string(), normalize_store_cache_key(path_str)))
        };
        if let Some((path_str, ref key)) = file_key {
            let mut guard = self
                .cache
                .lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "store cache poisoned"))?;
            guard.retain(|_, (weak, _, _)| weak.strong_count() > 0);
            if let Some((existing, shared_hooks, backend_name)) =
                guard.get(key).and_then(|(w, hw, name)| {
                    w.upgrade().map(|b| (b, hw.upgrade(), name.clone()))
                })
            {
                return Ok(OpenedStore {
                    backend: existing,
                    backend_name,
                    path: Some(path_str),
                    shared_hooks,
                });
            }
            let mut opened = self.inner.open(params)?;
            let hooks = match opened.shared_hooks.clone() {
                Some(h) => h,
                None => {
                    let h = StoreHooks::with_default_policy(
                        key.to_string_lossy().into_owned(),
                        Arc::clone(&opened.backend),
                        crate::policy::ProtectedWrites::default(),
                    )
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    opened.shared_hooks = Some(Arc::clone(&h));
                    h
                }
            };
            guard.insert(
                key.clone(),
                (
                    Arc::downgrade(&opened.backend),
                    Arc::downgrade(&hooks),
                    opened.backend_name.clone(),
                ),
            );
            return Ok(opened);
        }
        self.inner.open(params)
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let Some((id, mut opened)) = self.inner.default_store()? else {
            return Ok(None);
        };
        if let Some(ref p) = opened.path {
            let key = normalize_store_cache_key(p);
            let hooks = match opened.shared_hooks.clone() {
                Some(h) => h,
                None => {
                    let h = StoreHooks::with_default_policy(
                        key.to_string_lossy().into_owned(),
                        Arc::clone(&opened.backend),
                        crate::policy::ProtectedWrites::default(),
                    )
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    opened.shared_hooks = Some(Arc::clone(&h));
                    h
                }
            };
            if let Ok(mut guard) = self.cache.lock() {
                guard.retain(|_, (weak, _, _)| weak.strong_count() > 0);
                guard.insert(
                    key,
                    (
                        Arc::downgrade(&opened.backend),
                        Arc::downgrade(&hooks),
                        opened.backend_name.clone(),
                    ),
                );
            }
        }
        Ok(Some((id, opened)))
    }
}

struct StoreEntry {
    store: Store,
    read_only: bool,
}

struct StoreTable {
    stores: RwLock<HashMap<String, StoreEntry>>,
    pending_default: Mutex<Option<(String, OpenedStore)>>,
    default_auth: StoreServerAuth,
    next_id: AtomicU64,
    lazy_open_lock: tokio::sync::Mutex<()>,
}

impl StoreTable {
    fn new(pending_default: Option<(String, OpenedStore)>, default_auth: StoreServerAuth) -> Self {
        Self {
            stores: RwLock::new(HashMap::new()),
            pending_default: Mutex::new(pending_default),
            default_auth,
            next_id: AtomicU64::new(0),
            lazy_open_lock: tokio::sync::Mutex::new(()),
        }
    }

    async fn ensure_pending_default(&self) -> Result<(), RpcError> {
        if self.pending_default.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            return Ok(());
        }
        let _guard = self.lazy_open_lock.lock().await;
        let Some((id, opened)) =
            self.pending_default.lock().unwrap_or_else(|e| e.into_inner()).take()
        else {
            return Ok(());
        };
        let store_key = opened.path.clone().unwrap_or_else(|| id.clone());
        let backend = Arc::clone(&opened.backend);
        let shared_hooks = opened.shared_hooks.clone();
        match build_authoritative_store(
            store_key,
            backend,
            shared_hooks,
            &self.default_auth,
            None,
            false,
        )
        .await
        {
            Ok(store) => {
                self.stores
                    .write()
                    .await
                    .entry(id)
                    .or_insert(StoreEntry { store, read_only: false });
                Ok(())
            }
            Err(e) => {
                // Re-stash so subsequent calls also surface the initialization/replay failure
                // rather than silently treating `default` as missing.
                *self.pending_default.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((id, opened));
                Err(RpcError::new(RpcErrorCode::InternalError, e))
            }
        }
    }

    async fn insert(&self, preferred_id: Option<String>, store: Store, read_only: bool) -> String {
        let id = preferred_id.unwrap_or_else(|| {
            format!("s-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1)
        });
        self.stores.write().await.insert(id.clone(), StoreEntry { store, read_only });
        id
    }

    async fn get_store(&self, store_id: &str) -> Result<Store, RpcError> {
        Ok(self.get_store_with_ro(store_id).await?.0)
    }

    async fn get_store_with_ro(&self, store_id: &str) -> Result<(Store, bool), RpcError> {
        self.ensure_pending_default().await?;
        self.stores
            .read()
            .await
            .get(store_id)
            .map(|e| (e.store.clone(), e.read_only))
            .ok_or_else(|| RpcError::new(RpcErrorCode::NotFound, format!("unknown store_id '{store_id}'")))
    }

    async fn get(&self, store_id: &str) -> Result<Arc<dyn StoreBackend>, RpcError> {
        Ok(self.get_store(store_id).await?.backend().clone())
    }

    async fn get_writable_store(&self, store_id: &str) -> Result<Store, RpcError> {
        self.ensure_pending_default().await?;
        let guard = self.stores.read().await;
        let entry = guard.get(store_id).ok_or_else(|| {
            RpcError::new(RpcErrorCode::NotFound, format!("unknown store_id '{store_id}'"))
        })?;
        if entry.read_only {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("store '{store_id}' is read-only"),
            ));
        }
        Ok(entry.store.clone())
    }

    async fn get_writable(&self, store_id: &str) -> Result<Arc<dyn StoreBackend>, RpcError> {
        Ok(self.get_writable_store(store_id).await?.backend().clone())
    }

    async fn remove(&self, store_id: &str) -> Result<bool, RpcError> {
        self.ensure_pending_default().await?;
        Ok(self.stores.write().await.remove(store_id).is_some())
    }

    async fn snapshot(&self) -> Result<Vec<(String, Store, bool)>, RpcError> {
        self.ensure_pending_default().await?;
        let mut out: Vec<(String, Store, bool)> = self
            .stores
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.store.clone(), v.read_only))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    async fn get_or_open_default(
        &self,
        opener: &Arc<dyn StoreServerOpener>,
        auth: &StoreServerAuth,
        target: String,
        read_only: bool,
    ) -> Result<Vec<(String, Store, bool)>, RpcError> {
        self.ensure_pending_default().await?;
        let _guard = self.lazy_open_lock.lock().await;
        let mut current: Vec<(String, Store, bool)> = self
            .stores
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.store.clone(), v.read_only))
            .collect();
        if !current.is_empty() {
            current.sort_by(|a, b| a.0.cmp(&b.0));
            return Ok(current);
        }
        let o = opener.clone();
        let target_key = target.clone();
        let opened = run_blocking(move || {
            o.open(&StoreOpenParams { target, ..Default::default() })
        })
        .await?;
        let store_key = opened.path.clone().unwrap_or(target_key);
        let store = build_authoritative_store(
            store_key,
            opened.backend,
            opened.shared_hooks,
            auth,
            None,
            read_only,
        )
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        let mut stores = self.stores.write().await;
        if stores.is_empty() {
            stores.insert(DEFAULT_STORE_ALIAS.to_string(), StoreEntry { store, read_only });
        }
        let mut out: Vec<(String, Store, bool)> = stores
            .iter()
            .map(|(k, v)| (k.clone(), v.store.clone(), v.read_only))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

async fn run_blocking<T, F>(op: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("blocking task failed: {e}")))?
}

fn head_seq_sync(backend: &dyn StoreBackend) -> Result<u64, RpcError> {
    match backend.read(StoreRead::HeadSeq) {
        Ok(StoreReadResult::HeadSeq(seq)) => Ok(seq),
        Ok(_) => Err(RpcError::new(RpcErrorCode::InternalError, "unexpected HeadSeq variant")),
        Err(e) => Err(RpcError::new(RpcErrorCode::InternalError, e)),
    }
}

async fn drain_watch_events(
    backend: &Arc<dyn StoreBackend>,
    last_seq: &mut u64,
    handles: Option<&[Handle]>,
    sink: &RpcChunkSink<crate::backend::StoreEvent>,
) -> Result<bool, RpcError> {
    loop {
        let since = *last_seq;
        let b = backend.clone();
        let events = run_blocking(move || match b.read(StoreRead::EventsSince { since_seq: since, limit: Some(256) }) {
            Ok(StoreReadResult::Events(evs)) => Ok(evs),
            Ok(_) => Err(RpcError::new(RpcErrorCode::InternalError, "unexpected EventsSince variant")),
            Err(e) => Err(RpcError::new(RpcErrorCode::InternalError, e)),
        })
        .await?;
        let count = events.len();
        let isolated = backend.isolated_edge_kinds();
        for ev in events {
            *last_seq = (*last_seq).max(ev.seq);
            let matched =
                handles.is_none_or(|hs| event_matches_handles_isolated(&ev, hs, &isolated));
            if matched && sink.send(ev).await.is_err() {
                return Ok(false);
            }
        }
        if count < 256 {
            return Ok(true);
        }
    }
}

async fn handle_watch(
    table: Arc<StoreTable>,
    p: StoreWatchParams,
    sink: RpcChunkSink<crate::backend::StoreEvent>,
    cancel: CancellationToken,
    shutdown: CancellationToken,
) -> Result<StoreWatchEnded, RpcError> {
    let backend = table.get(&p.store_id).await?;
    // Subscribe BEFORE replaying since_seq so zero events fall into the gap.
    let mut sub = match &p.handles {
        Some(hs) => backend.subscribe(hs),
        None => backend.subscribe_all(),
    };
    let mut last_seq = p.since_seq.unwrap_or(0);
    if !drain_watch_events(&backend, &mut last_seq, p.handles.as_deref(), &sink).await? {
        return Ok(StoreWatchEnded { stopped: "closed".into(), last_seq });
    }
    let mut poll = p.poll_ms.filter(|&ms| ms > 0).map(|ms| {
        let mut iv = tokio::time::interval(Duration::from_millis(ms));
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        iv
    });
    let stopped = loop {
        tokio::select! {
            _ = cancel.cancelled() => break "cancelled",
            _ = shutdown.cancelled() => break "shutdown",
            maybe = sub.recv() => {
                if maybe.is_none() {
                    break "closed";
                }
                while sub.try_recv().is_some() {}
                if !drain_watch_events(&backend, &mut last_seq, p.handles.as_deref(), &sink).await? {
                    break "closed";
                }
            }
            _ = async {
                match poll.as_mut() {
                    Some(iv) => { iv.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if !drain_watch_events(&backend, &mut last_seq, p.handles.as_deref(), &sink).await? {
                    break "closed";
                }
            }
        }
    };
    Ok(StoreWatchEnded { stopped: stopped.into(), last_seq })
}

#[derive(Default, Clone)]
struct OopToolState {
    store_target: Option<String>,
    caller: Caller,
}

async fn handle_tool_call(
    table: Arc<StoreTable>,
    opener: Arc<dyn StoreServerOpener>,
    session: StoreSessionAuth,
    oop_state: Arc<Mutex<OopToolState>>,
    p: ToolCallParams,
) -> Result<ToolCallResult, RpcError> {
    let tool_door = StoreRouter::tool_door(&p.name).ok_or_else(|| {
        RpcError::new(RpcErrorCode::MethodNotFound, format!("store: unknown tool '{}'", p.name))
    })?;
    let state = oop_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let eff_caller = if tool_door != DoorClass::Read {
        session.authorize_tool_caller(&state.caller)?
    } else {
        state.caller.clone()
    };
    let mut entries = table.snapshot().await?;
    if entries.is_empty() {
        if let Some(target) = state.store_target {
            if session.is_unauthenticated() {
                reject_unauthenticated_file_creation(&target)?;
            }
            entries = table
                .get_or_open_default(&opener, session.server(), target, session.is_unauthenticated())
                .await?;
        }
    }
    if entries.is_empty() {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "no store attached (set host.store_target, IMP_STORE_TARGET, or call store/open)",
        ));
    }
    let primary_alias = entries
        .iter()
        .find(|(id, _, _)| id == DEFAULT_STORE_ALIAS)
        .map(|(id, _, _)| id.clone())
        .unwrap_or_else(|| entries[0].0.clone());
    let req_alias = p
        .args
        .get("store")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("store:").unwrap_or(s));
    let resolved_alias = req_alias.unwrap_or(&primary_alias);
    if tool_door != DoorClass::Read
        && entries.iter().any(|(id, _, ro)| id == resolved_alias && *ro)
    {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("store '{resolved_alias}' is read-only"),
        ));
    }
    let slots = entries
        .into_iter()
        .map(|(alias, store, _)| StoreSlot {
            primary: alias == primary_alias,
            alias,
            store,
            default_caller: eff_caller.clone(),
        })
        .collect();
    let tools =
        StoreRouter::from_stores(slots).map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    match tools.invoke_tool(&p.name, p.args, p.turn).await {
        Some(Ok(out)) => {
            use impromptu_turn::OutputTurnExt;
            Ok(ToolCallResult {
                text: out.as_text().map(str::to_owned),
                parts: out.parts(),
                state_patch: out.state_patch,
            })
        }
        Some(Err(e)) => Err(RpcError::new(RpcErrorCode::InternalError, e)),
        None => Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("store: unknown tool '{}'", p.name),
        )),
    }
}

pub fn build_store_registry(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    shutdown: CancellationToken,
) -> Result<RpcRegistry, String> {
    build_store_registry_with_auth(
        plugin_name,
        plugin_version,
        opener,
        StoreServerAuth::unarmed(),
        shutdown,
    )
}

pub fn build_store_registry_with_auth(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    auth: StoreServerAuth,
    shutdown: CancellationToken,
) -> Result<RpcRegistry, String> {
    let auth = auth.with_default_shutdown(shutdown.clone());
    let mut reg = RpcRegistry::new();
    let reg_shutdown = shutdown.clone();
    let advertised: Arc<OnceLock<Vec<MethodSpec>>> = Arc::new(OnceLock::new());
    let advertised_cb = advertised.clone();
    let oop_state = Arc::new(Mutex::new(OopToolState::default()));
    let oop_state_cb = oop_state.clone();
    let session = StoreSessionAuth::new(auth);
    let session_cb = session.clone();
    register_plugin_lifecycle(&mut reg, plugin_name, plugin_version, shutdown, move |p, reply| {
        session_cb.verify_hello(p.auth_token.as_deref(), None)?;
        if let Some(methods) = advertised_cb.get() {
            reply.methods = methods.clone();
        }
        reply.tools = StoreRouter::tool_decls();
        let store_target = p
            .host
            .store_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                p.config
                    .get("store")
                    .and_then(|s| s.get("target"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let principal = p
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let a = p.agent_id.trim();
                if !a.is_empty() && a != "impromptu-store-client" {
                    Some(a)
                } else {
                    None
                }
            });
        let caller = match principal {
            Some(raw) => Caller::from_external(raw).map_err(|e| {
                let code = if e.starts_with(crate::policy::PERMISSION_DENIED_PREFIX) {
                    RpcErrorCode::Forbidden
                } else {
                    RpcErrorCode::InvalidParams
                };
                RpcError::new(code, e)
            })?,
            None => Caller::default(),
        };
        *oop_state_cb.lock().unwrap_or_else(|e| e.into_inner()) =
            OopToolState { store_target, caller };
        Ok(())
    })?;
    // Route pre-opened `default` store through `build_authoritative_store` on first access inside
    // the server's live async runtime so `load_oop_store_plugins` and paginated `after_cursor`
    // replay run identically to `store/open` and propagate any error instead of being dropped.
    let pending_default = opener.default_store().map_err(|e| e.message)?;
    let table = Arc::new(StoreTable::new(pending_default, session.server().clone()));

    register_open_close(&mut reg, &table, &opener, session.clone())?;
    register_rw_methods(&mut reg, &table, &session)?;
    register_tool_methods(&mut reg, &table, &opener, &session, &oop_state)?;

    let t_watch = table.clone();
    reg.register_stream(METHOD_STORE_WATCH, move |p: StoreWatchParams, sink, cancel| {
        handle_watch(t_watch.clone(), p, sink, cancel, reg_shutdown.clone())
    })?;
    let _ = advertised.set(reg.specs());
    Ok(reg)
}

/// Prevents unauthenticated `store/open` (or lazy tool open) on an armed server from creating new
/// SQLite database files on disk (only pre-existing files may be opened read-only).
fn reject_unauthenticated_file_creation(raw_target: &str) -> Result<(), RpcError> {
    let raw = raw_target.trim();
    if raw.is_empty() {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "store target must be non-empty"));
    }
    let low = raw.to_ascii_lowercase();
    if matches!(low.as_str(), "memory" | "memory://" | ":memory:" | "noop" | "noop://" | ":noop:") {
        return Ok(());
    }
    if raw.contains("://") && !raw.starts_with("sqlite://") {
        // Non-sqlite remote URI schemes (e.g. `postgres://`) do not create local files.
        return Ok(());
    }
    let path_str = raw.strip_prefix("sqlite://").unwrap_or(raw);
    if !Path::new(path_str).is_file() {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: unauthenticated store client cannot create a new store file",
        ));
    }
    Ok(())
}

fn register_open_close(
    reg: &mut RpcRegistry,
    table: &Arc<StoreTable>,
    opener: &Arc<dyn StoreServerOpener>,
    session: StoreSessionAuth,
) -> Result<(), String> {
    let (t_open, o_open, s_open) = (table.clone(), opener.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_OPEN, move |p: StoreOpenParams| {
        let (t, o, session) = (t_open.clone(), o_open.clone(), s_open.clone());
        async move {
            if !session.allows_admin_config() && p.config_path.is_some() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: only admin callers may supply config_path on store/open",
                ));
            }
            let unauth = session.is_unauthenticated();
            if unauth {
                reject_unauthenticated_file_creation(&p.target)?;
            }
            let read_only = p.read_only || unauth;
            let open_cfg = p.config_path.clone();
            let mut open_params = p;
            open_params.read_only = read_only;
            let raw_target = open_params.target.clone();
            let (opened, head_seq) = run_blocking(move || {
                let opened = o.open(&open_params)?;
                let seq = head_seq_sync(opened.backend.as_ref())?;
                Ok((opened, seq))
            })
            .await?;
            let path = opened.path.clone();
            let backend_name = opened.backend_name.clone();
            let store_key = path.clone().unwrap_or(raw_target);
            let store = build_authoritative_store_for_session(
                store_key,
                opened.backend,
                opened.shared_hooks,
                &session,
                open_cfg.as_deref(),
                read_only,
            )
            .await
            .map_err(|e| {
                let code = if e.starts_with("permission denied:") {
                    RpcErrorCode::Forbidden
                } else {
                    RpcErrorCode::InternalError
                };
                RpcError::new(code, e)
            })?;
            let isolated_edge_kinds = store.backend().isolated_edge_kinds();
            let store_id = t.insert(None, store, read_only).await;
            Ok(StoreOpenResult {
                store_id,
                backend: backend_name,
                path,
                head_seq,
                isolated_edge_kinds,
            })
        }
    })?;

    let (t_sib, s_sib) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |p: StoreOpenSiblingParams| {
        let (t, s) = (t_sib.clone(), s_sib.clone());
        async move {
            let (primary_store, primary_ro) = t.get_store_with_ro(&p.store_id).await?;
            let primary_base = primary_store
                .path()
                .and_then(|pp| pp.file_name())
                .and_then(|n| n.to_str());
            let clean = validate_sibling_filename(&p.filename, primary_base)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let unauth = s.is_unauthenticated();
            if unauth || primary_ro {
                if let Some(pp) = primary_store.path() {
                    let parent = pp
                        .parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    let sib_path = parent.join(&clean);
                    let is_regular = std::fs::symlink_metadata(&sib_path)
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file());
                    if !is_regular {
                        if unauth {
                            return Err(RpcError::new(
                                RpcErrorCode::Forbidden,
                                "permission denied: unauthenticated store client cannot create a new sibling store file",
                            ));
                        }
                        return Ok(StoreOpenSiblingResult { opened: None });
                    }
                }
            }
            let primary_backend = primary_store.backend().clone();
            let sib = run_blocking(move || {
                let Some(sib_backend) = primary_backend
                    .open_sibling(&clean)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
                else {
                    return Ok(None);
                };
                let seq = head_seq_sync(sib_backend.as_ref())?;
                let path = sib_backend.path().map(|p| p.display().to_string());
                let backend_name = if path.is_some() { "sqlite".to_string() } else { "memory".to_string() };
                Ok(Some((sib_backend, seq, path, backend_name)))
            })
            .await?;
            let Some((sib_backend, head_seq, path, backend_name)) = sib else {
                return Ok(StoreOpenSiblingResult { opened: None });
            };
            let sib_store = Store::from_backend(sib_backend)
                .with_protected_writes(primary_store.protected_writes().clone());
            let isolated_edge_kinds = sib_store.backend().isolated_edge_kinds();
            let read_only = primary_ro || unauth;
            let store_id = t.insert(None, sib_store, read_only).await;
            Ok(StoreOpenSiblingResult {
                opened: Some(StoreOpenResult {
                    store_id,
                    backend: backend_name,
                    path,
                    head_seq,
                    isolated_edge_kinds,
                }),
            })
        }
    })?;

    let (t_close, s_close) = (table.clone(), session);
    reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
        let (t, s) = (t_close.clone(), s_close.clone());
        async move {
            if p.store_id == DEFAULT_STORE_ALIAS {
                if !s.allows_admin_config() {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "permission denied: only admin callers may close the default store",
                    ));
                }
            } else {
                s.require_write_session()?;
            }
            Ok(StoreCloseResult { closed: t.remove(&p.store_id).await? })
        }
    })?;
    Ok(())
}

fn register_rw_methods(
    reg: &mut RpcRegistry,
    table: &Arc<StoreTable>,
    session: &StoreSessionAuth,
) -> Result<(), String> {
    let (t_ens, s_ens) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_ENSURE_TABLE, move |p: StoreEnsureTableParams| {
        let (t, s) = (t_ens.clone(), s_ens.clone());
        async move {
            s.require_write_session()?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.ensure_table_spec(&p.spec)
                    .map(|()| StoreOkResult { ok: true })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;

    let (t_drop, s_drop) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_DROP_TABLE, move |p: StoreDropTableParams| {
        let (t, s) = (t_drop.clone(), s_drop.clone());
        async move {
            if !s.is_admin_or_unarmed() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: drop_table requires admin or unarmed session",
                ));
            }
            let clean = validate_droppable_table(&p.table)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.drop_table(&clean)
                    .map(|dropped| StoreDropTableResult { dropped })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;

    let t_read = table.clone();
    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
        let t = t_read.clone();
        async move {
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                b.read(p.req).map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;

    let t_try = table.clone();
    reg.register_rpc(METHOD_STORE_TRY_READ_TABLE, move |p: StoreTryReadTableParams| {
        let t = t_try.clone();
        async move {
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                b.try_read_table_spec(&p.spec, p.req)
                    .map(|result| StoreTryReadTableResult { result })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;

    let (t_commit, s_commit) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_COMMIT, move |p: StoreCommitParams| {
        let (t, s) = (t_commit.clone(), s_commit.clone());
        async move {
            let (caller, allowed_roles) = s
                .authorize_commit(p.caller.as_deref(), &p.ops, &p.delegated_tags)
                .map_err(commit_error_to_rpc)?;
            let store = t.get_writable_store(&p.store_id).await?;
            if !p.isolated_edge_kinds.is_empty() && s.is_admin_or_unarmed() {
                for k in p.isolated_edge_kinds.iter().take(32) {
                    if let Ok(valid) = crate::backend::validate_edge_kind(Some(k)) {
                        store.isolate_edge_kind(&valid);
                    }
                }
            }
            store
                .commit_async_with_meta(
                    &caller,
                    &p.preconditions,
                    &p.ops,
                    crate::backend::CommitMeta {
                        client_op_id: p.client_op_id,
                        request_hash: p.request_hash.filter(|_| s.is_admin_or_unarmed()),
                        delegated_tags: allowed_roles,
                    },
                )
                .await
                .map_err(commit_error_to_rpc)
        }
    })?;

    let (t_res_op, s_res_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_RESERVE_OP, move |p: StoreReserveOpParams| {
        let (t, s) = (t_res_op.clone(), s_res_op.clone());
        async move {
            let (caller, _) =
                s.authorize_commit(Some(&p.caller), &[], &[]).map_err(commit_error_to_rpc)?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.reserve_op(&caller.principal, &p.client_op_id, &p.boot_id, &p.request_hash)
                    .map_err(commit_error_to_rpc)
            })
            .await
        }
    })?;

    let (t_cmp_op, s_cmp_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_COMPLETE_OP, move |p: StoreCompleteOpParams| {
        let (t, s) = (t_cmp_op.clone(), s_cmp_op.clone());
        async move {
            let (caller, _) =
                s.authorize_commit(Some(&p.caller), &[], &[]).map_err(commit_error_to_rpc)?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.complete_op(&caller.principal, &p.client_op_id, &p.boot_id, p.completion)
                    .map_err(commit_error_to_rpc)
            })
            .await
        }
    })?;

    let (t_unk_op, s_unk_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_FAIL_OP_UNKNOWN, move |p: StoreFailOpUnknownParams| {
        let (t, s) = (t_unk_op.clone(), s_unk_op.clone());
        async move {
            let (caller, _) =
                s.authorize_commit(Some(&p.caller), &[], &[]).map_err(commit_error_to_rpc)?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.fail_op_unknown(&caller.principal, &p.client_op_id, &p.boot_id)
                    .map(|record| StoreOpStatusResult { record, commit: None })
                    .map_err(commit_error_to_rpc)
            })
            .await
        }
    })?;

    let (t_stat_op, s_stat_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_OP_STATUS, move |p: StoreOpStatusParams| {
        let (t, s) = (t_stat_op.clone(), s_stat_op.clone());
        async move {
            let (caller, _) =
                s.authorize_commit(Some(&p.caller), &[], &[]).map_err(commit_error_to_rpc)?;
            let b = t.get(&p.store_id).await?;
            run_blocking(move || match p.expected_request_hash {
                Some(req_hash) => b
                    .lookup_commit_dedupe(&caller.principal, &p.client_op_id, &req_hash)
                    .map(|commit| StoreOpStatusResult { record: None, commit })
                    .map_err(commit_error_to_rpc),
                None => b
                    .op_status(&caller.principal, &p.client_op_id, &p.current_boot_id)
                    .map(|record| StoreOpStatusResult { record, commit: None })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e)),
            })
            .await
        }
    })?;

    let (t_prune, s_prune) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_PRUNE_EVENTS, move |p: StorePruneEventsParams| {
        let (t, s) = (t_prune.clone(), s_prune.clone());
        async move {
            if !s.is_admin_or_unarmed() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: prune_events requires admin or unarmed session",
                ));
            }
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.prune_events_through(p.through_seq)
                    .map(|deleted| StorePruneEventsResult { deleted })
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            })
            .await
        }
    })?;

    let t_scratch = table.clone();
    reg.register_rpc(METHOD_STORE_SIMULATE_SCRATCH, move |p: StoreSimulateScratchParams| {
        let t = t_scratch.clone();
        async move {
            let store = match p.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => Some(t.get_store(id).await?),
                None => None,
            };
            run_blocking(move || {
                simulate_scratch_commit(store.as_ref(), &p.known_tables, &p.req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;

    let (t_file, s_file) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_FILE_ACTION, move |p: StoreFileActionParams| {
        let (t, s) = (t_file.clone(), s_file.clone());
        async move {
            let rel = validate_store_relative_path(&p.path)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if let StoreFileAction::Write { ref data, .. } = p.action {
                if data.len() > MAX_STORE_FILE_ACTION_BYTES {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!(
                            "store file_action write exceeds {} bytes limit (got {})",
                            MAX_STORE_FILE_ACTION_BYTES,
                            data.len()
                        ),
                    ));
                }
            }
            let b = match p.action {
                StoreFileAction::Write { overwrite: true, .. } | StoreFileAction::Delete => {
                    if !s.is_admin_or_unarmed() {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "permission denied: file overwrite/delete requires admin or unarmed session",
                        ));
                    }
                    t.get_writable(&p.store_id).await?
                }
                StoreFileAction::Write { overwrite: false, .. } => {
                    s.require_write_session()?;
                    t.get_writable(&p.store_id).await?
                }
                StoreFileAction::Read | StoreFileAction::Exists => t.get(&p.store_id).await?,
            };
            run_blocking(move || {
                b.file_action(&rel, p.action)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await
        }
    })?;
    Ok(())
}

fn register_tool_methods(
    reg: &mut RpcRegistry,
    table: &Arc<StoreTable>,
    opener: &Arc<dyn StoreServerOpener>,
    session: &StoreSessionAuth,
    oop_state: &Arc<Mutex<OopToolState>>,
) -> Result<(), String> {
    reg.register_rpc(METHOD_TOOLS_LIST, move |_p: ToolsListParams| async move {
        Ok(ToolsListResult { tools: StoreRouter::tool_decls() })
    })?;

    let (t_call, o_call, s_call, st_call) =
        (table.clone(), opener.clone(), session.clone(), oop_state.clone());
    reg.register_rpc(METHOD_TOOLS_CALL, move |p: ToolCallParams| {
        let (t, o, s, st) = (t_call.clone(), o_call.clone(), s_call.clone(), st_call.clone());
        async move { handle_tool_call(t, o, s, st, p).await }
    })?;
    Ok(())
}

/// Runs an in-process NDJSON `core::rpc` store server over `(reader, writer)` using per-instance
/// `env` without installing process-wide signal handlers or `PR_SET_PDEATHSIG`.
pub async fn run_io_store_server_with_env<R, W>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    env: &std::collections::BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let auth = StoreServerAuth::from_env_map(env);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry_with_auth(
        plugin_name,
        plugin_version,
        opener,
        auth,
        shutdown.clone(),
    )?;
    let _ = RpcPeer::serve(tokio::io::BufReader::new(reader), writer, reg, Some(shutdown.clone()))
        .await;
    shutdown.cancel();
    Ok(())
}

pub async fn run_stdio_store_server(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
) -> Result<(), String> {
    let auth = StoreServerAuth::from_env();
    let shutdown = CancellationToken::new();
    let sig_task = spawn_signal_shutdown(&shutdown);
    arm_parent_death_signal(&shutdown);
    let res = if shutdown.is_cancelled() {
        Ok(())
    } else {
        let reg = build_store_registry_with_auth(
            plugin_name,
            plugin_version,
            opener,
            auth,
            shutdown.clone(),
        )?;
        RpcPeer::serve_stdio(reg, Some(shutdown.clone())).await;
        Ok(())
    };
    shutdown.cancel();
    let _ = sig_task.await;
    res
}

const DEFAULT_UNIX_STORE_WATCH_INTERVAL: Duration = Duration::from_millis(500);
#[cfg(unix)]
const DEFAULT_TEMP_STORE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Liveness-watch and idle-exit options for [`run_unix_store_server_with_opts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnixStoreServerOpts {
    /// How often to check whether the bound socket was unlinked/replaced, whether
    /// the parent process changed (when `IMP_DIE_WITH_PARENT` is enabled), and
    /// whether `idle_timeout` has elapsed.
    pub watch_interval: Duration,
    /// Optional idle TTL: exit cleanly after this duration with zero active
    /// client connections. `None` disables idle exit.
    pub idle_timeout: Option<Duration>,
}

impl Default for UnixStoreServerOpts {
    fn default() -> Self {
        Self {
            watch_interval: DEFAULT_UNIX_STORE_WATCH_INTERVAL,
            idle_timeout: None,
        }
    }
}

#[cfg(unix)]
fn is_temp_socket_path(socket_path: &Path) -> bool {
    let temp_dir = std::env::temp_dir();
    let matches_root = |p: &Path| {
        p.starts_with(&temp_dir) || p.starts_with("/tmp") || p.starts_with("/var/tmp")
    };
    if matches_root(socket_path) {
        return true;
    }
    socket_path
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .is_some_and(|canon| matches_root(&canon))
}

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(unix)]
struct SocketCleanup {
    socket_path: PathBuf,
    socket_id: Option<(u64, u64)>,
    pid_path: PathBuf,
    created_tok: Option<(PathBuf, Option<(u64, u64)>)>,
    own_pid: u32,
}

#[cfg(unix)]
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let cur_sock_id = file_identity(&self.socket_path);
        if self.socket_id.is_some() && cur_sock_id == self.socket_id {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let sock_replaced = cur_sock_id.is_some() && cur_sock_id != self.socket_id;
        let pid_on_disk = std::fs::read_to_string(&self.pid_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let owns_pid = pid_on_disk == Some(self.own_pid);
        if owns_pid && !sock_replaced {
            let _ = std::fs::remove_file(&self.pid_path);
        }
        if let Some((ref tok, tok_id)) = self.created_tok {
            if !sock_replaced
                && (owns_pid || pid_on_disk.is_none())
                && tok_id.is_some()
                && file_identity(tok) == tok_id
            {
                let _ = std::fs::remove_file(tok);
            }
        }
    }
}

/// Runs a multi-client NDJSON `core::rpc` server over a Unix domain socket at `socket_path`,
/// multiplexing concurrent clients onto one shared [`StoreServerOpener`].
#[cfg(unix)]
pub async fn run_unix_store_server(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
) -> Result<(), String> {
    let die_with_parent = is_die_with_parent_enabled();
    let opts = UnixStoreServerOpts {
        watch_interval: DEFAULT_UNIX_STORE_WATCH_INTERVAL,
        idle_timeout: (!die_with_parent && is_temp_socket_path(socket_path))
            .then_some(DEFAULT_TEMP_STORE_IDLE_TIMEOUT),
    };
    run_unix_store_server_with_opts(plugin_name, plugin_version, opener, socket_path, opts).await
}

/// Runs a multi-client NDJSON `core::rpc` server over a Unix domain socket at `socket_path`
/// with explicit liveness-watch and idle-timeout options.
#[cfg(unix)]
pub async fn run_unix_store_server_with_opts(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let initial_ppid = parent_pid();
    let die_with_parent = is_die_with_parent_enabled();
    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create store socket parent {}: {e}", parent.display()))?;
    }
    if socket_path.exists() {
        if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
            return Err(format!("store socket '{}' is already active", socket_path.display()));
        }
        let _ = std::fs::remove_file(socket_path);
    }
    let (server_auth, created_tok_path) = StoreServerAuth::for_unix_socket(socket_path)?;
    let created_tok = created_tok_path.map(|p| {
        let id = file_identity(&p);
        (p, id)
    });
    let listener = match tokio::net::UnixListener::bind(socket_path) {
        Ok(l) => l,
        Err(e) => {
            if let Some((ref tok, tok_id)) = created_tok {
                if tok_id.is_some() && file_identity(tok) == tok_id {
                    let _ = std::fs::remove_file(tok);
                }
            }
            return Err(format!("bind store socket {}: {e}", socket_path.display()));
        }
    };
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    let socket_id = file_identity(socket_path);
    let pid_path = crate::rpc_backend::resolve_shared_store_pid_path(socket_path);
    let own_pid = std::process::id();
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&pid_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{own_pid}\n").as_bytes()));

    let cleanup = SocketCleanup {
        socket_path: socket_path.to_path_buf(),
        socket_id,
        pid_path,
        created_tok,
        own_pid,
    };

    let shutdown = CancellationToken::new();
    let server_auth = server_auth.with_shutdown(shutdown.clone());
    let sig_task = spawn_signal_shutdown(&shutdown);
    arm_parent_death_signal(&shutdown);
    let mut watch = tokio::time::interval(opts.watch_interval.max(Duration::from_millis(10)));
    watch.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    watch.tick().await;
    let mut idle_since = std::time::Instant::now();
    let mut conns: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();
    let mut fatal_err: Option<String> = None;
    while !shutdown.is_cancelled() {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = watch.tick() => {
                if socket_id.is_some() && file_identity(socket_path) != socket_id {
                    break;
                }
                if die_with_parent && initial_ppid > 1 && parent_pid() != initial_ppid {
                    break;
                }
                if let Some(idle_timeout) = opts.idle_timeout {
                    if conns.is_empty() && idle_since.elapsed() >= idle_timeout {
                        break;
                    }
                }
            }
            Some(res) = conns.join_next(), if !conns.is_empty() => {
                if let Ok(Err(e)) = res {
                    fatal_err = Some(e);
                    break;
                }
                if conns.is_empty() {
                    idle_since = std::time::Instant::now();
                }
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, _addr)) => {
                    // Per-connection child token ensures one client's `plugin/shutdown`
                    // closes only its own connection without tearing down the shared server.
                    let conn_shutdown = shutdown.child_token();
                    let conn_opener = opener.clone();
                    let conn_auth = server_auth.clone();
                    conns.spawn(async move {
                        use tokio::io::AsyncBufReadExt;
                        let (r, w) = tokio::io::split(stream);
                        let mut reader = tokio::io::BufReader::new(r);
                        // Defer registry construction (JSON schema generation + `default_store()`)
                        // until the client sends its first byte so connect-and-close liveness
                        // probes do not stall the accept loop or reopen the default store.
                        let has_data = tokio::select! {
                            biased;
                            _ = conn_shutdown.cancelled() => false,
                            res = reader.fill_buf() => matches!(res, Ok(buf) if !buf.is_empty()),
                        };
                        if !has_data {
                            return Ok(());
                        }
                        let reg = build_store_registry_with_auth(
                            plugin_name,
                            plugin_version,
                            conn_opener,
                            conn_auth,
                            conn_shutdown.clone(),
                        )?;
                        RpcPeer::serve(reader, w, reg, Some(conn_shutdown)).await;
                        Ok(())
                    });
                }
                Err(e) => {
                    eprintln!("[store] accept error on {}: {e}", socket_path.display());
                    break;
                }
            }
        }
    }
    shutdown.cancel();
    drop(listener);
    drop(cleanup);
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while conns.join_next().await.is_some() {}
    })
    .await;
    conns.abort_all();
    let _ = sig_task.await;
    match fatal_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
pub async fn run_unix_store_server(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_opts(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _opts: UnixStoreServerOpts,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

/// Connects an [`crate::RpcStoreBackend`] in-process over a `tokio::io::duplex` pair to a
/// [`StoreServerOpener`] for parity tests with zero child process spawn.
pub fn connect_in_process_for_test(
    opener: Arc<dyn StoreServerOpener>,
    open: StoreOpenParams,
) -> Result<crate::RpcStoreBackend, String> {
    crate::RpcStoreBackend::connect_in_process_registry(
        move |shutdown| build_store_registry("store-test", Some("0.1.0"), opener, shutdown),
        open,
    )
}

/// Connects an [`crate::RpcStoreBackend`] in-process over a `tokio::io::duplex` pair to an
/// authenticated [`StoreServerOpener`] using `client_auth_token` (or `None` to test
/// unauthenticated rejection).
pub fn connect_in_process_authenticated_for_test(
    opener: Arc<dyn StoreServerOpener>,
    server_auth: StoreServerAuth,
    client_auth_token: Option<String>,
    open: StoreOpenParams,
) -> Result<crate::RpcStoreBackend, String> {
    crate::RpcStoreBackend::connect_in_process_registry_with_token(
        move |shutdown| {
            build_store_registry_with_auth(
                "store-test",
                Some("0.1.0"),
                opener,
                server_auth,
                shutdown,
            )
        },
        client_auth_token,
        open,
    )
}

#[cfg(all(test, unix))]
mod unix_store_server_tests {
    use super::is_temp_socket_path;
    use std::path::Path;

    #[test]
    fn temp_socket_path_classifies_temp_and_persistent_paths() {
        assert!(is_temp_socket_path(Path::new("/tmp/task_run/store.db.sock")));
        assert!(is_temp_socket_path(Path::new("/var/tmp/store.db.sock")));
        assert!(is_temp_socket_path(&std::env::temp_dir().join("sub/store.db.sock")));
        assert!(!is_temp_socket_path(Path::new(
            "/var/lib/impromptu/store.db.sock"
        )));
        assert!(!is_temp_socket_path(Path::new("/tmpdata/store.db.sock")));
    }
}
