//! Backend-agnostic `core::rpc` server for `store/*` shared by `impromptu-store` and external
//! [`StoreBackend`] plugins.

mod auth;
mod read_policy;
mod runners;

#[cfg(feature = "sqlite")]
use auth::read_store_path_from_config;
pub(crate) use auth::ensure_store_multi_user_sync;
use auth::SessionScopedBackend;
pub use auth::{
    propagate_sibling_multi_user, store_method_auth_tier, SessionReadPolicy, StoreInitFn,
    StoreMethodAuthTier, StoreServerAuth, StoreSessionAuth, DEFAULT_ALLOWED_SIBLING_DB,
    DEFAULT_STORE_CRON_TICK_INTERVAL, MAX_EVENT_PAGE_SCAN_EVENTS, STORE_ALLOWED_SIBLINGS_ENV,
    STORE_AUTH_SCOPE_ENV, STORE_METHOD_AUTH_TIERS, STORE_RESTRICTED_TABLES_ENV,
};
pub use runners::{
    connect_in_process_authenticated_for_test, connect_in_process_for_test,
    run_io_store_server_with_auth, run_io_store_server_with_env,
    run_io_store_server_with_env_and_init, run_stdio_store_server,
    run_stdio_store_server_with_auth, run_stdio_store_server_with_init, run_unix_store_server,
    run_unix_store_server_with_auth, run_unix_store_server_with_init,
    run_unix_store_server_with_opts, run_unix_store_server_with_opts_and_auth,
    run_unix_store_server_with_opts_and_init, UnixStoreServerOpts,
};

use crate::adapter::{redact_store_uri, DEFAULT_STORE_ALIAS};
use crate::backend::{
    validate_droppable_table, validate_sibling_filename, validate_store_relative_path, Caller,
    Handle, StoreBackend, StoreFileAction, StoreRead, StoreReadResult,
    MAX_STORE_FILE_ACTION_BYTES, STORE_PRINCIPAL,
};
use crate::hooks::StoreHooks;
use crate::pubsub::event_matches_handles_isolated;
use crate::rpc::{
    commit_error_to_rpc, StoreCloseParams, StoreCloseResult, StoreCommitParams,
    StoreCompleteOpParams, StoreDropTableParams, StoreDropTableResult, StoreEnsureTableParams,
    StoreEventsPageParams, StoreExportParams, StoreFailOpUnknownParams, StoreFileActionParams,
    StoreIncomingTreeParams,
    StoreOkResult,
    StoreOpStatusParams, StoreOpStatusResult, StoreOpenParams, StoreOpenResult,
    StoreOpenSiblingParams, StoreOpenSiblingResult, StorePruneEventsParams,
    StorePruneEventsResult, StoreReadParams, StoreRenewOpParams, StoreReserveOpParams,
    StoreSimulateScratchParams,
    StoreActiveNodesPageParams, StoreTableRevsParams, StoreTableRevsResult, StoreTaggedPageParams,
    StoreTryReadTableParams,
    StoreTryReadTableResult, StoreWatchEnded,
    StoreWatchParams, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT, METHOD_STORE_COMPLETE_OP,
    METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE, METHOD_STORE_EVENTS_PAGE,
    METHOD_STORE_EXPORT,
    METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN,
    METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS,
    METHOD_STORE_READ, METHOD_STORE_RENEW_OP, METHOD_STORE_RESERVE_OP, METHOD_STORE_SIMULATE_SCRATCH,
    METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_TABLE_REVS, METHOD_STORE_TAGGED_PAGE,
    METHOD_STORE_TRY_READ_TABLE,
    METHOD_STORE_WATCH,
};
use crate::scratch::simulate_scratch_commit;
#[cfg(feature = "sqlite")]
use crate::sqlite::SqliteBackend;
use crate::sqlite_util::{classify_sqlite_path, SqlitePathKind};
use crate::tools::{
    check_turn_store_access, normalize_store_arg, turn_store_scope_from_trusted,
    validate_trusted_caller_fields, StoreAccessKind, StoreRouter, StoreSlot,
};
use crate::{MemoryBackend, NoopBackend, Store};
use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
use impromptu_core::plugin::{
    validate_rpc_version, HelloParams, HelloReply, HostContext, ShutdownParams, ToolCallParams,
    ToolCallResult, ToolsListParams, ToolsListResult, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcRegistry};
use impromptu_core::tool::DoorClass;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

fn register_plugin_lifecycle<F>(
    registry: &mut RpcRegistry,
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    shutdown: CancellationToken,
    on_hello: F,
) -> Result<(), String>
where
    F: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
{
    let on_hello = Arc::new(on_hello);
    registry.register_rpc(METHOD_PLUGIN_HELLO, move |params: HelloParams| {
        let on_hello = on_hello.clone();
        async move {
            validate_rpc_version(plugin_name, params.rpc_version)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let mut reply = HelloReply {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                name: Some(plugin_name.to_string()),
                version: plugin_version.map(str::to_string),
                ..Default::default()
            };
            on_hello(params, &mut reply)?;
            Ok(reply)
        }
    })?;
    registry.register_notify(METHOD_PLUGIN_SHUTDOWN, move |_params: ShutdownParams| {
        let shutdown = shutdown.clone();
        async move {
            shutdown.cancel();
            Ok(())
        }
    })?;
    Ok(())
}

/// Builds an authoritative hooked [`Store`] over `backend`, loads any configured `scope = "store"`
/// OOP plugins via [`crate::hooks::StoreHooks::load_oop_store_plugins`], and replays unapplied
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
    Box::pin(build_authoritative_store_inner(
        store_key,
        backend,
        shared_hooks,
        auth,
        open_config_path,
        !auth.is_armed(),
        read_only,
    ))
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
    Box::pin(build_authoritative_store_inner(
        store_key,
        backend,
        shared_hooks,
        session.server(),
        open_config_path,
        session.allows_admin_config(),
        read_only,
    ))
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
    // Single-hook rule: an authoritative remote RPC backend already runs StoreHooks,
    // replay, and cron, and rejects external `Caller::store()` commits.
    if backend.is_remote_rpc() {
        let store = Store::from_backend_unhooked(backend);
        if auth.is_multi_user() {
            auth::verify_remote_store_multi_user(&store).await.map_err(|e| e.message)?;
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
    if let Some(hooks) = auth.preinstalled_hooks().cloned() {
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        if !read_only && auth.is_multi_user() {
            auth::ensure_store_multi_user(&store).await.map_err(|e| e.message)?;
        }
        if let (Some(init), Some(hooks)) = (auth.store_initializer(), store.hooks()) {
            hooks.run_initializer_once(|| init(&store, pw_cfg_path))?;
        }
        auth.attach_auth_resolver(&store)?;
        if !read_only {
            if let Some(hooks) = store.hooks() {
                hooks.start_or_replay_after_cursor(store.backend()).await?;
            }
            store.start_periodic_cron_tick(auth.cron_tick_interval(), auth.shutdown().cloned());
        }
        return Ok(store);
    }
    let disable_protected_writes = match pw_cfg_path {
        Some(p) if p.is_file() => {
            let root_val = crate::daemon::local_io::load_config_json(p)?;
            let root_obj = root_val.as_object();
            if let Some(obj) = root_obj {
                impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(obj, Some(p))?;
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
    if !read_only && auth.is_multi_user() {
        auth::ensure_store_multi_user(&store).await.map_err(|e| e.message)?;
    }
    if !disable_protected_writes {
        if let (Some(init), Some(hooks)) = (auth.store_initializer(), store.hooks()) {
            hooks.run_initializer_once(|| init(&store, pw_cfg_path))?;
        }
    }
    auth.attach_auth_resolver(&store)?;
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
        if let Some(hooks) = store.hooks() {
            hooks.start_or_replay_after_cursor(store.backend()).await?;
        }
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

    /// Returns a shared [`StoreHooks`] instance for a cached sibling backend so concurrent
    /// `store/open_sibling` clients reuse one hook engine instead of spawning one per connection.
    fn sibling_hooks(
        &self,
        _backend: &Arc<dyn StoreBackend>,
        _policy: &crate::policy::ProtectedWrites,
    ) -> Result<Option<Arc<StoreHooks>>, RpcError> {
        Ok(None)
    }

    /// Optional operator fallback `config.toml` path passed into [`StoreInitFn`] when configured
    /// directly on the backend opener.
    fn operator_config_path(&self) -> Option<&Path> {
        None
    }
}

struct CachedBackendHooks {
    backend: Weak<dyn StoreBackend>,
    hooks: Weak<StoreHooks>,
}

/// Bridges a pure [`impromptu_core::state::StoreServerBackendOpener`] into a full
/// [`StoreServerOpener`], attaching one shared [`StoreHooks`] + default [`ProtectedWrites`] hub
/// per live backend allocation (preserving hook identity across cache hits and in-place
/// `read_only = true -> false` promotions without coupling the backend crate to `impromptu_store`).
pub struct BackendStoreServerOpener<T: impromptu_core::state::StoreServerBackendOpener> {
    inner: T,
    hooks_cache: Mutex<HashMap<(usize, String), CachedBackendHooks>>,
}

impl<T: impromptu_core::state::StoreServerBackendOpener> BackendStoreServerOpener<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            hooks_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn inner(&self) -> &T {
        &self.inner
    }

    fn wrap_opened(
        &self,
        opened: impromptu_core::state::OpenedStoreBackend,
    ) -> Result<OpenedStore, RpcError> {
        let shared_hooks = if !opened.protected_writes {
            None
        } else {
            let raw_ptr = Arc::as_ptr(&opened.backend) as *const ();
            let key = (raw_ptr as usize, opened.store_key.clone());
            let mut guard = self.hooks_cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, entry| entry.backend.strong_count() > 0);
            if let Some(existing) = guard
                .get(&key)
                .filter(|entry| std::ptr::eq(entry.backend.as_ptr() as *const (), raw_ptr))
                .and_then(|entry| entry.hooks.upgrade())
            {
                Some(existing)
            } else {
                let hooks = StoreHooks::with_default_policy(
                    opened.store_key,
                    Arc::clone(&opened.backend),
                    crate::policy::ProtectedWrites::default(),
                )
                .map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        crate::adapter::redact_uri_passwords_in_text(&e),
                    )
                })?;
                guard.insert(
                    key,
                    CachedBackendHooks {
                        backend: Arc::downgrade(&opened.backend),
                        hooks: Arc::downgrade(&hooks),
                    },
                );
                Some(hooks)
            }
        };
        Ok(OpenedStore {
            backend: opened.backend,
            backend_name: opened.backend_name,
            path: opened.path,
            shared_hooks,
        })
    }
}

impl<T: impromptu_core::state::StoreServerBackendOpener> StoreServerOpener
    for BackendStoreServerOpener<T>
{
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        self.wrap_opened(self.inner.open_backend(params)?)
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        match self.inner.default_backend()? {
            Some((id, opened)) => Ok(Some((id, self.wrap_opened(opened)?))),
            None => Ok(None),
        }
    }

    fn operator_config_path(&self) -> Option<&Path> {
        self.inner.operator_config_path()
    }
}

fn is_read_only_sqlite_target(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || (t.contains("://") && !t.starts_with("sqlite://")) {
        return false;
    }
    let path_str = t.strip_prefix("sqlite://").unwrap_or(t);
    matches!(classify_sqlite_path(Some(Path::new(path_str))), SqlitePathKind::ReadOnlyUri { .. })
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
                format!("unsupported sqlite store target '{}'", redact_store_uri(raw)),
            ));
        }
        let path_str = raw.strip_prefix("sqlite://").unwrap_or(raw);
        let classified = classify_sqlite_path(Some(Path::new(path_str)));
        let (backend, reported_path) = match classified {
            SqlitePathKind::Memory => {
                let b = SqliteBackend::open_in_memory()
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                (b, None)
            }
            SqlitePathKind::MemoryUri(_) => {
                let b = SqliteBackend::open(Path::new(path_str))
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                (b, None)
            }
            SqlitePathKind::ReadOnlyUri { .. } => {
                let b = SqliteBackend::open_read_only(Path::new(path_str))
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                (b, Some(path_str.to_string()))
            }
            SqlitePathKind::File(_) | SqlitePathKind::ReadWriteUri { .. } => {
                let b = if params.read_only {
                    SqliteBackend::open_read_only(Path::new(path_str))
                } else {
                    SqliteBackend::open(Path::new(path_str))
                }
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                (b, Some(path_str.to_string()))
            }
        };
        Ok(OpenedStore {
            backend: Arc::new(backend),
            backend_name: "sqlite".into(),
            path: reported_path,
            shared_hooks: None,
        })
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let is_sqlite_candidate = |s: &String| {
            let t = s.trim();
            !t.is_empty()
                && (!crate::adapter::is_remote_store_target(t) || t.starts_with("sqlite://"))
        };
        let target = std::env::var("IMP_STORE_TARGET")
            .ok()
            .filter(is_sqlite_candidate)
            .or_else(|| std::env::var("IMP_STORE_PATH").ok().filter(is_sqlite_candidate))
            .or_else(|| {
                std::env::var("IMP_CONFIG_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|p| read_store_path_from_config(Path::new(&p)))
                    .filter(is_sqlite_candidate)
            });
        let Some(target) = target else { return Ok(None) };
        let read_only = is_read_only_sqlite_target(&target);
        let is_colon_memory = {
            let t = target.trim();
            t.strip_prefix("sqlite://").unwrap_or(t) == ":memory:"
        };
        let mut opened = self.open(&StoreOpenParams { target, read_only, ..Default::default() })?;
        if is_colon_memory && opened.path.is_none() {
            opened.path = Some(":memory:".into());
        }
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
            format!("memory store opener cannot open '{}'", redact_store_uri(raw)),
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

struct CachedSharedStore {
    backend: Weak<dyn StoreBackend>,
    hooks: Weak<StoreHooks>,
    backend_name: String,
    read_only: bool,
}

type SharedStoreCache = Mutex<HashMap<PathBuf, CachedSharedStore>>;
type SharedSiblingHooksCache =
    Mutex<HashMap<usize, (std::sync::Weak<dyn StoreBackend>, std::sync::Weak<StoreHooks>)>>;

/// Wraps a [`StoreServerOpener`] to share one [`StoreBackend`] + one [`StoreHooks`] (commit gate,
/// single-flight `.after` queue, WAL reader pool, and [`PublishHub`]) per canonical file path
/// (or shared `":memory:"` target) across concurrent `store/open` and `default_store` RPC clients.
/// Ephemeral `"memory"`, `"memory://"`, in-memory `file:` URIs, and `immutable=1` URIs stay
/// isolated per open.
pub struct SharedStoreOpener<T> {
    inner: T,
    cache: SharedStoreCache,
    sibling_hooks: SharedSiblingHooksCache,
    default_file: Mutex<Option<(String, PathBuf, String)>>,
}

impl<T> SharedStoreOpener<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            cache: Mutex::new(HashMap::new()),
            sibling_hooks: Mutex::new(HashMap::new()),
            default_file: Mutex::new(None),
        }
    }
}

fn resolve_shared_cache_key(
    raw: &str,
    req_read_only: bool,
) -> Option<(Option<String>, PathBuf, bool)> {
    if raw.is_empty()
        || raw == "memory"
        || raw == "memory://"
        || (raw.contains("://") && !raw.starts_with("sqlite://"))
    {
        return None;
    }
    let path_str = raw.strip_prefix("sqlite://").unwrap_or(raw);
    match classify_sqlite_path(Some(Path::new(path_str))) {
        SqlitePathKind::Memory => {
            if path_str.is_empty() {
                return None;
            }
            // Preserve the shared `":memory:"` contract (e.g. armed servers anchored via
            // `with_primary_target(":memory:")`) while keeping `"memory"` / `"memory://"` isolated
            // per open. In-memory backends stay writable internally (read-only is enforced per RPC
            // session entry), so a read-only open followed by a writable open shares one instance.
            Some((None, PathBuf::from(":memory:"), false))
        }
        SqlitePathKind::MemoryUri(_) => None,
        SqlitePathKind::File(_) => Some((
            Some(path_str.to_string()),
            normalize_store_cache_key(path_str),
            req_read_only,
        )),
        SqlitePathKind::ReadOnlyUri { db_path, immutable, .. } => {
            if immutable {
                return None;
            }
            let p = db_path?;
            let key = normalize_store_cache_key(&p.to_string_lossy());
            Some((Some(path_str.to_string()), key, true))
        }
        SqlitePathKind::ReadWriteUri { db_path, .. } => {
            let p = db_path?;
            let key = normalize_store_cache_key(&p.to_string_lossy());
            Some((Some(path_str.to_string()), key, req_read_only))
        }
    }
}

impl<T: StoreServerOpener> StoreServerOpener for SharedStoreOpener<T> {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let raw = params.target.trim();
        if let Some((reported_path, key, eff_read_only)) =
            resolve_shared_cache_key(raw, params.read_only)
        {
            let mut guard = self
                .cache
                .lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "store cache poisoned"))?;
            guard.retain(|_, e| e.backend.strong_count() > 0);
            // Read-only clients can share either a writable or read-only cached backend; writable
            // clients require a writable backend and promote a read-only cache entry if needed.
            if let Some((existing, shared_hooks, backend_name)) = guard
                .get(&key)
                .filter(|e| eff_read_only || !e.read_only)
                .and_then(|e| {
                    e.backend.upgrade().map(|b| (b, e.hooks.upgrade(), e.backend_name.clone()))
                })
            {
                return Ok(OpenedStore {
                    backend: existing,
                    backend_name,
                    path: reported_path,
                    shared_hooks,
                });
            }
            let mut opened = self.inner.open(params)?;
            let hooks_weak = if opened.backend.is_remote_rpc() {
                opened.shared_hooks = None;
                Weak::new()
            } else {
                let h = match opened.shared_hooks.clone() {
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
                Arc::downgrade(&h)
            };
            guard.insert(
                key,
                CachedSharedStore {
                    backend: Arc::downgrade(&opened.backend),
                    hooks: hooks_weak,
                    backend_name: opened.backend_name.clone(),
                    read_only: eff_read_only,
                },
            );
            return Ok(opened);
        }
        self.inner.open(params)
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let mut def_guard = self
            .default_file
            .lock()
            .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "default store lock poisoned"))?;
        if let Some((ref id, ref key, ref raw_path)) = *def_guard {
            let default_ro = is_read_only_sqlite_target(raw_path);
            let mut guard = self
                .cache
                .lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "store cache poisoned"))?;
            guard.retain(|_, e| e.backend.strong_count() > 0);
            if let Some((existing, shared_hooks, backend_name)) = guard
                .get(key)
                .filter(|e| default_ro || !e.read_only)
                .and_then(|e| {
                    e.backend.upgrade().map(|b| (b, e.hooks.upgrade(), e.backend_name.clone()))
                })
                .filter(|(b, h, _)| h.is_some() || b.is_remote_rpc())
            {
                return Ok(Some((
                    id.clone(),
                    OpenedStore {
                        backend: existing,
                        backend_name,
                        path: Some(raw_path.clone()),
                        shared_hooks,
                    },
                )));
            }
        }
        let Some((id, mut opened)) = self.inner.default_store()? else {
            return Ok(None);
        };
        if let Some(ref p) = opened.path {
            let default_ro = is_read_only_sqlite_target(p);
            let key = match classify_sqlite_path(Some(Path::new(p))) {
                SqlitePathKind::Memory if !p.is_empty() => PathBuf::from(":memory:"),
                SqlitePathKind::ReadOnlyUri { immutable: true, .. }
                | SqlitePathKind::ReadOnlyUri { db_path: None, .. }
                | SqlitePathKind::ReadWriteUri { db_path: None, .. }
                | SqlitePathKind::Memory
                | SqlitePathKind::MemoryUri(_) => return Ok(Some((id, opened))),
                SqlitePathKind::ReadOnlyUri { db_path: Some(dp), .. }
                | SqlitePathKind::ReadWriteUri { db_path: Some(dp), .. } => {
                    normalize_store_cache_key(&dp.to_string_lossy())
                }
                SqlitePathKind::File(_) => normalize_store_cache_key(p),
            };
            let mut guard = self
                .cache
                .lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "store cache poisoned"))?;
            guard.retain(|_, e| e.backend.strong_count() > 0);
            if let Some((existing, shared_hooks, backend_name)) = guard
                .get(&key)
                .filter(|e| default_ro || !e.read_only)
                .and_then(|e| {
                    e.backend.upgrade().map(|b| (b, e.hooks.upgrade(), e.backend_name.clone()))
                })
                .filter(|(b, h, _)| h.is_some() || b.is_remote_rpc())
            {
                *def_guard = Some((id.clone(), key, p.clone()));
                return Ok(Some((
                    id,
                    OpenedStore {
                        backend: existing,
                        backend_name,
                        path: Some(p.clone()),
                        shared_hooks,
                    },
                )));
            }
            let hooks_weak = if opened.backend.is_remote_rpc() {
                opened.shared_hooks = None;
                Weak::new()
            } else {
                let h = match opened.shared_hooks.clone() {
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
                Arc::downgrade(&h)
            };
            guard.insert(
                key.clone(),
                CachedSharedStore {
                    backend: Arc::downgrade(&opened.backend),
                    hooks: hooks_weak,
                    backend_name: opened.backend_name.clone(),
                    read_only: default_ro,
                },
            );
            *def_guard = Some((id.clone(), key, p.clone()));
        }
        Ok(Some((id, opened)))
    }

    fn sibling_hooks(
        &self,
        backend: &Arc<dyn StoreBackend>,
        policy: &crate::policy::ProtectedWrites,
    ) -> Result<Option<Arc<StoreHooks>>, RpcError> {
        if backend.is_remote_rpc() {
            return Ok(None);
        }
        let key = Arc::as_ptr(backend) as *const () as usize;
        let mut guard = self
            .sibling_hooks
            .lock()
            .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "sibling hook cache poisoned"))?;
        guard.retain(|_, (be, hk)| be.strong_count() > 0 && hk.strong_count() > 0);
        if let Some((be, hk)) = guard.get(&key) {
            if be.upgrade().is_some_and(|live| Arc::ptr_eq(&live, backend)) {
                if let Some(shared) = hk.upgrade() {
                    return Ok(Some(shared));
                }
            }
        }
        let store_id = backend
            .path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sibling".to_string());
        let shared =
            StoreHooks::with_default_policy(store_id, Arc::clone(backend), policy.shared_clone())
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        guard.insert(key, (Arc::downgrade(backend), Arc::downgrade(&shared)));
        Ok(Some(shared))
    }
}

#[derive(Clone)]
struct StoreEntry {
    store: Store,
    read_only: bool,
    is_sibling: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AnchoredTarget {
    Virtual(String),
    Uri(String),
    File(PathBuf),
}

fn canonicalize_non_existent_or_existing(p: &Path) -> Result<PathBuf, RpcError> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("cwd unavailable: {e}")))?
            .join(p)
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return Ok(canon);
    }
    if std::fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: symlink store targets are not permitted",
        ));
    }
    let mut cur = abs.as_path();
    let mut tail = Vec::new();
    while std::fs::symlink_metadata(cur).is_err() {
        let Some(name) = cur.file_name() else { break };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else { break };
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

fn parse_target_kind(raw: &str) -> Result<AnchoredTarget, RpcError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "store target must be non-empty"));
    }
    let low = t.to_ascii_lowercase();
    if matches!(low.as_str(), "memory" | "memory://" | ":memory:") {
        return Ok(AnchoredTarget::Virtual("memory".into()));
    }
    if matches!(low.as_str(), "noop" | "noop://" | ":noop:") {
        return Ok(AnchoredTarget::Virtual("noop".into()));
    }
    if matches!(low.as_str(), "inproc" | "inproc://" | ":inproc:") {
        return Ok(AnchoredTarget::Virtual("inproc".into()));
    }
    if low.starts_with("file:") {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: file: URIs are not supported for store targets",
        ));
    }
    if t.contains("://") && !t.starts_with("sqlite://") {
        return Ok(AnchoredTarget::Uri(redact_store_uri(t)));
    }
    let path_str = t.strip_prefix("sqlite://").unwrap_or(t);
    if path_str.trim().is_empty() {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "store target must be non-empty"));
    }
    let p = Path::new(path_str);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: store target path must not contain '..'",
        ));
    }
    Ok(AnchoredTarget::File(canonicalize_non_existent_or_existing(p)?))
}

struct StoreTable {
    stores: RwLock<HashMap<String, StoreEntry>>,
    pending_default: Mutex<Option<(String, OpenedStore)>>,
    deferred_opener: Mutex<Option<Arc<dyn StoreServerOpener>>>,
    anchored_primary: Option<AnchoredTarget>,
    default_auth: StoreServerAuth,
    next_id: AtomicU64,
    lazy_open_lock: tokio::sync::Mutex<()>,
}

impl StoreTable {
    fn new(
        pending_default: Option<(String, OpenedStore)>,
        deferred_opener: Option<Arc<dyn StoreServerOpener>>,
        default_auth: StoreServerAuth,
    ) -> Self {
        let anchored_primary = if let Some((_, ref opened)) = pending_default {
            match opened.path.as_deref() {
                Some(p) => parse_target_kind(p).ok(),
                None => Some(AnchoredTarget::Virtual(match opened.backend_name.as_str() {
                    "noop" => "noop".into(),
                    "inproc" => "inproc".into(),
                    _ => "memory".into(),
                })),
            }
        } else if let Some(prim) = default_auth.primary_target() {
            parse_target_kind(prim).ok()
        } else {
            None
        };
        Self {
            stores: RwLock::new(HashMap::new()),
            pending_default: Mutex::new(pending_default),
            deferred_opener: Mutex::new(deferred_opener),
            anchored_primary,
            default_auth,
            next_id: AtomicU64::new(0),
            lazy_open_lock: tokio::sync::Mutex::new(()),
        }
    }

    async fn ensure_pending_default(&self) -> Result<(), RpcError> {
        let has_pending = self.pending_default.lock().unwrap_or_else(|e| e.into_inner()).is_some()
            || self.deferred_opener.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if !has_pending {
            return Ok(());
        }
        let _guard = self.lazy_open_lock.lock().await;
        let maybe_opened = self.pending_default.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (id, opened) = match maybe_opened {
            Some(pair) => pair,
            None => {
                let Some(opener) =
                    self.deferred_opener.lock().unwrap_or_else(|e| e.into_inner()).take()
                else {
                    return Ok(());
                };
                match run_blocking(move || opener.default_store()).await {
                    Ok(Some(pair)) => pair,
                    Ok(None) => return Ok(()),
                    Err(e) => {
                        return Err(e);
                    }
                }
            }
        };
        let store_key = opened.path.clone().unwrap_or_else(|| id.clone());
        let backend = Arc::clone(&opened.backend);
        let shared_hooks = opened.shared_hooks.clone();
        let default_ro = opened.path.as_deref().is_some_and(is_read_only_sqlite_target)
            || self.default_auth.primary_target().is_some_and(is_read_only_sqlite_target);
        match build_authoritative_store(
            store_key,
            backend,
            shared_hooks,
            &self.default_auth,
            None,
            default_ro,
        )
        .await
        {
            Ok(store) => {
                self.stores
                    .write()
                    .await
                    .entry(id)
                    .or_insert(StoreEntry { store, read_only: default_ro, is_sibling: false });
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

    async fn insert(
        &self,
        preferred_id: Option<String>,
        store: Store,
        read_only: bool,
        is_sibling: bool,
    ) -> String {
        let id = preferred_id.unwrap_or_else(|| {
            format!("s-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1)
        });
        self.stores.write().await.insert(id.clone(), StoreEntry { store, read_only, is_sibling });
        id
    }

    async fn get_entry(&self, store_id: &str) -> Result<StoreEntry, RpcError> {
        self.ensure_pending_default().await?;
        self.stores
            .read()
            .await
            .get(store_id)
            .cloned()
            .ok_or_else(|| RpcError::new(RpcErrorCode::NotFound, format!("unknown store_id '{store_id}'")))
    }

    async fn get_store(&self, store_id: &str) -> Result<Store, RpcError> {
        Ok(self.get_entry(store_id).await?.store)
    }

    async fn get_store_with_ro(&self, store_id: &str) -> Result<(Store, bool), RpcError> {
        let e = self.get_entry(store_id).await?;
        Ok((e.store, e.read_only))
    }

    async fn get(&self, store_id: &str) -> Result<Arc<dyn StoreBackend>, RpcError> {
        Ok(self.get_store(store_id).await?.backend().clone())
    }

    async fn get_writable_store(&self, store_id: &str) -> Result<Store, RpcError> {
        let entry = self.get_entry(store_id).await?;
        if entry.read_only {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("store '{store_id}' is read-only"),
            ));
        }
        Ok(entry.store)
    }

    async fn get_writable(&self, store_id: &str) -> Result<Arc<dyn StoreBackend>, RpcError> {
        Ok(self.get_writable_store(store_id).await?.backend().clone())
    }

    async fn remove(&self, store_id: &str) -> Result<bool, RpcError> {
        self.ensure_pending_default().await?;
        Ok(self.stores.write().await.remove(store_id).is_some())
    }

    async fn snapshot(&self) -> Result<Vec<(String, StoreEntry)>, RpcError> {
        self.ensure_pending_default().await?;
        let mut out: Vec<_> =
            self.stores.read().await.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    async fn get_or_open_default(
        &self,
        opener: &Arc<dyn StoreServerOpener>,
        auth: &StoreServerAuth,
        target: String,
        read_only: bool,
        sibling_primary: Option<&Store>,
    ) -> Result<Vec<(String, StoreEntry)>, RpcError> {
        self.ensure_pending_default().await?;
        let _guard = self.lazy_open_lock.lock().await;
        let mut current: Vec<_> =
            self.stores.read().await.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if !current.is_empty() {
            current.sort_by(|a, b| a.0.cmp(&b.0));
            return Ok(current);
        }
        let read_only = read_only || is_read_only_sqlite_target(&target);
        let o = opener.clone();
        let target_key = target.clone();
        let opened = run_blocking(move || {
            o.open(&StoreOpenParams { target, read_only, ..Default::default() })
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
        if let Some(prim) = sibling_primary.filter(|_| !read_only || store.backend().is_remote_rpc())
        {
            auth::propagate_sibling_multi_user(prim, &store, auth.is_multi_user(), 0).await?;
        }
        let is_sibling = sibling_primary.is_some();
        let mut stores = self.stores.write().await;
        if stores.is_empty() {
            stores.insert(
                DEFAULT_STORE_ALIAS.to_string(),
                StoreEntry { store, read_only, is_sibling },
            );
        }
        let mut out: Vec<_> = stores.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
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

fn event_matches_watch_filter(
    backend: &dyn StoreBackend,
    ev: &crate::backend::StoreEvent,
    filter: &crate::pubsub::WatchFilter,
    isolated: &[String],
) -> bool {
    filter.matches_event_with_backend(backend, ev, isolated)
}

async fn drain_watch_events(
    backend: &Arc<dyn StoreBackend>,
    policy: &SessionReadPolicy,
    last_seq: &mut u64,
    handles: Option<&[Handle]>,
    filter: Option<&crate::pubsub::WatchFilter>,
    sink: &RpcChunkSink<crate::backend::StoreEvent>,
) -> Result<bool, RpcError> {
    let mut vis_cache = HashMap::new();
    let handles_owned: Option<Vec<Handle>> = handles.map(<[Handle]>::to_vec);
    let filter_owned: Option<crate::pubsub::WatchFilter> = filter.cloned();
    loop {
        let since = *last_seq;
        let b = backend.clone();
        let pol = policy.clone();
        let hs = handles_owned.clone();
        let wf = filter_owned.clone();
        let cache_in = std::mem::take(&mut vis_cache);
        let (visible, new_last, count, cache_out) = run_blocking(move || {
            let events = match b.read(StoreRead::EventsSince { since_seq: since, limit: Some(256) })
            {
                Ok(StoreReadResult::Events(evs)) => evs,
                Ok(_) => {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "unexpected EventsSince variant",
                    ));
                }
                Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
            };
            let count = events.len();
            let mut max_seq = since;
            let mut cache = cache_in;
            let isolated = b.isolated_edge_kinds();
            let mut matched = Vec::with_capacity(count);
            for ev in &events {
                max_seq = max_seq.max(ev.seq);
                let is_match = wf
                    .as_ref()
                    .is_none_or(|f| event_matches_watch_filter(b.as_ref(), ev, f, &isolated))
                    && hs
                        .as_deref()
                        .is_none_or(|h| event_matches_handles_isolated(ev, h, &isolated));
                matched.push(is_match);
            }
            let out = pol.filter_watch_events(b.as_ref(), events, &matched, &mut cache)?;
            Ok((out, max_seq, count, cache))
        })
        .await?;
        vis_cache = cache_out;
        *last_seq = (*last_seq).max(new_last);
        for ev in visible {
            if sink.send(ev).await.is_err() {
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
    session: StoreSessionAuth,
    p: StoreWatchParams,
    sink: RpcChunkSink<crate::backend::StoreEvent>,
    cancel: CancellationToken,
    shutdown: CancellationToken,
) -> Result<StoreWatchEnded, RpcError> {
    session.require_method_auth(METHOD_STORE_WATCH)?;
    let policy = session.read_policy();
    let filter = match p.filter.as_ref() {
        Some(raw) => {
            let norm = raw
                .normalized()
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            (!norm.is_empty()).then_some(norm)
        }
        None => None,
    };
    let backend = table.get(&p.store_id).await?;
    // Subscribe BEFORE replaying since_seq so zero events fall into the gap.
    let mut sub = match (&p.handles, filter.as_ref()) {
        (hs, Some(wf)) => backend.subscribe_filtered(hs.as_deref(), wf),
        (Some(hs), None) => backend.subscribe(hs),
        (None, None) => backend.subscribe_all(),
    };
    let mut last_seq = p.since_seq.unwrap_or(0);
    if !drain_watch_events(
        &backend,
        &policy,
        &mut last_seq,
        p.handles.as_deref(),
        filter.as_ref(),
        &sink,
    )
    .await?
    {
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
                if !drain_watch_events(&backend, &policy, &mut last_seq, p.handles.as_deref(), filter.as_ref(), &sink).await? {
                    break "closed";
                }
            }
            _ = async {
                match poll.as_mut() {
                    Some(iv) => { iv.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if !drain_watch_events(&backend, &policy, &mut last_seq, p.handles.as_deref(), filter.as_ref(), &sink).await? {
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

fn strip_trusted_caller_fields(
    trusted: &std::collections::BTreeMap<String, serde_json::Value>,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let mut out = trusted.clone();
    out.remove("principal");
    out.remove("spawn_id");
    if let Some(stores) = out
        .get_mut(crate::adapter::TRUSTED_STORES)
        .and_then(serde_json::Value::as_object_mut)
    {
        for entry in stores.values_mut() {
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("principal");
            }
        }
    }
    out
}

async fn handle_tool_call(
    table: Arc<StoreTable>,
    opener: Arc<dyn StoreServerOpener>,
    session: StoreSessionAuth,
    oop_state: Arc<Mutex<OopToolState>>,
    p: ToolCallEnvelope,
) -> Result<ToolCallResult, RpcError> {
    let tool_door = StoreRouter::tool_door(&p.name).ok_or_else(|| {
        RpcError::new(RpcErrorCode::MethodNotFound, format!("store: unknown tool '{}'", p.name))
    })?;
    let policy = session.read_policy();
    if matches!(policy, SessionReadPolicy::DenyAll) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: unauthenticated store client cannot invoke store tools",
        ));
    }
    let state = oop_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut entries = table.snapshot().await?;
    if entries.is_empty() {
        if let Some(target) = state.store_target {
            if session.is_unauthenticated() {
                reject_unauthenticated_file_creation(&target)?;
            }
            let sib_prim =
                authorize_open_target_for_session(&table, &opener, &session, &target).await?;
            entries = table
                .get_or_open_default(
                    &opener,
                    session.server(),
                    target,
                    session.is_unauthenticated(),
                    sib_prim.as_ref(),
                )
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
        .find(|(id, _)| id == DEFAULT_STORE_ALIAS)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| entries[0].0.clone());
    let trusted_opt = (!p.trusted.is_empty()).then_some(&p.trusted);
    let scope = match trusted_opt {
        Some(t) => turn_store_scope_from_trusted(t)
            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?,
        None => None,
    };
    if let Some(ref sc) = scope {
        if !entries.iter().any(|(id, _)| id == &sc.origin_alias) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: unknown store '{}'", sc.origin_alias),
            ));
        }
    }
    let req_alias = match p.args.get("store") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) => {
            Some(normalize_store_arg(raw).map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?)
        }
        Some(_) => {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "invalid arguments: 'store' must be a string",
            ));
        }
    };
    let resolved_alias = req_alias
        .or_else(|| scope.as_ref().map(|sc| sc.origin_alias.as_str()))
        .unwrap_or(&primary_alias)
        .to_string();
    let target_entry = entries.iter().find(|(id, _)| id == &resolved_alias);
    let local_ro = target_entry.is_some_and(|(_, e)| e.read_only);
    let access = StoreAccessKind::from_door(tool_door);
    check_turn_store_access(&resolved_alias, scope.as_ref(), trusted_opt, local_ro, access)
        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
    if let Some(t) = trusted_opt {
        validate_trusted_caller_fields(t, Some(&resolved_alias))
            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
    }
    let target_store = target_entry.map(|(_, e)| &e.store);
    let (eff_caller, stamped_meta) = if tool_door != DoorClass::Read {
        let req_caller = match trusted_opt {
            Some(t) => crate::adapter::caller_for_store_ctx(
                t,
                Some(&resolved_alias),
                t.get("spawn_id").and_then(serde_json::Value::as_str),
                &state.caller,
            ),
            None => state.caller.clone(),
        };
        let caller = session
            .authorize_commit_for_store(target_store, Some(&req_caller.principal), &[], &[])
            .await?
            .0;
        let meta = match target_store {
            Some(st) if !session.is_admin_or_unarmed() => Some(
                session
                    .stamp_commit_meta_for_store(&caller, st, crate::backend::CommitMeta::default())
                    .await?,
            ),
            _ => None,
        };
        (caller, meta)
    } else if let SessionReadPolicy::Principal { ref bound, .. } = policy {
        let bound_caller = Caller::raw(bound.clone());
        if let Some(t) = trusted_opt {
            let req_caller = crate::adapter::caller_for_store_ctx(
                t,
                Some(&resolved_alias),
                t.get("spawn_id").and_then(serde_json::Value::as_str),
                &bound_caller,
            );
            session
                .authorize_commit_with_mode(Some(&req_caller.principal), &[], &[], false)
                .map_err(commit_error_to_rpc)?;
        }
        (bound_caller, None)
    } else {
        let caller = match trusted_opt {
            Some(t) => crate::adapter::caller_for_store_ctx(
                t,
                Some(&resolved_alias),
                t.get("spawn_id").and_then(serde_json::Value::as_str),
                &state.caller,
            ),
            None => state.caller.clone(),
        };
        (caller, None)
    };
    let sanitized_trusted = trusted_opt.map(strip_trusted_caller_fields);
    let authz_watch = if tool_door != DoorClass::Read
        && matches!(policy, SessionReadPolicy::AllowAll)
    {
        match (
            session.server().read_authorizer().cloned(),
            target_store.map(|st| st.backend().clone()),
        ) {
            (Some(authz), Some(b)) => {
                let b_pre = Arc::clone(&b);
                let pre_seq = run_blocking(move || match b_pre.read(StoreRead::HeadSeq) {
                    Ok(StoreReadResult::HeadSeq(seq)) => Ok(Some(seq)),
                    _ => Ok(None),
                })
                .await
                .ok()
                .flatten();
                Some((authz, b, pre_seq))
            }
            _ => None,
        }
    } else {
        None
    };
    let allowed_siblings = session.server().allowed_siblings();
    let mut modes = std::collections::BTreeMap::new();
    let slots = entries
        .into_iter()
        .map(|(alias, entry)| {
            if entry.read_only {
                modes.insert(alias.clone(), crate::adapter::StoreAccessMode::Ro);
            }
            let auth_resolver = store_auth_resolver(&session, &entry.store);
            let mut wrapped = SessionScopedBackend::wrap_store(
                entry.store,
                policy.clone(),
                allowed_siblings.clone(),
                auth_resolver,
                entry.is_sibling,
            );
            if alias == resolved_alias {
                if let Some(ref m) = stamped_meta {
                    wrapped = wrapped.with_commit_meta(m.clone());
                }
            }
            StoreSlot {
                primary: alias == primary_alias,
                alias,
                store: wrapped,
                default_caller: eff_caller.clone(),
            }
        })
        .collect();
    let tools = StoreRouter::from_stores(slots)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
        .with_modes(modes);
    let tool_res = tools
        .invoke_tool_with_trusted(&p.name, p.args, p.turn, sanitized_trusted.as_ref())
        .await;
    if let Some((authz, b, pre_seq)) = authz_watch {
        let authz_err = Arc::clone(&authz);
        if run_blocking(move || {
            notify_read_authorizer_since(authz.as_ref(), b.as_ref(), pre_seq);
            Ok(())
        })
        .await
        .is_err()
        {
            authz_err.invalidate_all();
        }
    }
    match tool_res {
        Some(Ok(out)) => {
            use impromptu_core::tool::OutputTurnExt;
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

/// Forwards committed events since `pre_seq` (bounded) to `authz`, falling back to
/// [`crate::pipeline::ReadAuthorizer::invalidate_all`] on large gaps or read errors.
pub fn notify_read_authorizer_since(
    authz: &dyn crate::pipeline::ReadAuthorizer,
    backend: &dyn StoreBackend,
    pre_seq: Option<u64>,
) {
    const MAX_NOTIFY_EVENTS: usize = 256;
    let Some(since_seq) = pre_seq else {
        authz.invalidate_all();
        return;
    };
    let head_seq = match backend.read(StoreRead::HeadSeq) {
        Ok(StoreReadResult::HeadSeq(seq)) => seq,
        _ => {
            authz.invalidate_all();
            return;
        }
    };
    if head_seq <= since_seq {
        return;
    }
    if head_seq.saturating_sub(since_seq) > MAX_NOTIFY_EVENTS as u64 {
        authz.invalidate_all();
        return;
    }
    match backend.read(StoreRead::EventsSince {
        since_seq,
        limit: Some(MAX_NOTIFY_EVENTS),
    }) {
        Ok(StoreReadResult::Events(events))
            if events.last().is_some_and(|e| e.seq >= head_seq)
                && events
                    .iter()
                    .enumerate()
                    .all(|(i, e)| since_seq.checked_add(1 + i as u64) == Some(e.seq)) =>
        {
            for ev in &events {
                authz.on_event(ev);
            }
        }
        _ => authz.invalidate_all(),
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
    crate::scratch::ensure_scratch_simulator_registered();
    // Do not bind a per-connection shutdown token to caller-owned `preinstalled_hooks`;
    // only an explicit `auth.with_shutdown(...)` (or parent drop/shutdown) stops them.
    let mut auth = if auth.preinstalled_hooks().is_some() {
        auth
    } else {
        auth.with_default_shutdown(shutdown.clone())
    };
    if let (Some(op_cfg), Some(init)) = (
        opener.operator_config_path().map(Path::to_path_buf),
        auth.store_initializer().cloned(),
    ) {
        auth = auth.with_store_initializer(Arc::new(move |store, _cfg_path| {
            init(store, Some(op_cfg.as_path()))
        }));
    }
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
    let (pending_default, deferred_opener) = if session.server().primary_target().is_some() {
        (None, Some(opener.clone()))
    } else {
        (opener.default_store().map_err(|e| e.message)?, None)
    };
    let table = Arc::new(StoreTable::new(pending_default, deferred_opener, session.server().clone()));

    register_open_close(&mut reg, &table, &opener, session.clone())?;
    register_rw_methods(&mut reg, &table, &session)?;
    register_tool_methods(&mut reg, &table, &opener, &session, &oop_state)?;

    let (t_watch, s_watch) = (table.clone(), session);
    reg.register_stream(METHOD_STORE_WATCH, move |p: StoreWatchParams, sink, cancel| {
        handle_watch(t_watch.clone(), s_watch.clone(), p, sink, cancel, reg_shutdown.clone())
    })?;
    let _ = advertised.set(reg.specs());
    Ok(reg)
}

fn store_auth_resolver(
    session: &StoreSessionAuth,
    store: &Store,
) -> Option<crate::backend::CommitAuthResolver> {
    session.server().auth_resolver().cloned().or_else(|| {
        store
            .hooks_context_snapshot()
            .and_then(|c| c.extensions.get::<crate::backend::CommitAuthResolver>().map(|r| (*r).clone()))
    })
}

async fn authorize_open_target_for_session(
    table: &StoreTable,
    opener: &Arc<dyn StoreServerOpener>,
    session: &StoreSessionAuth,
    raw_target: &str,
) -> Result<Option<Store>, RpcError> {
    let is_admin = session.is_admin_or_unarmed();
    let Some(ref anchored) = table.anchored_primary else {
        return if is_admin {
            Ok(None)
        } else {
            Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: armed store server has no anchored primary target",
            ))
        };
    };
    let req_kind = match parse_target_kind(raw_target) {
        Ok(k) => k,
        Err(_) if is_admin => return Ok(None),
        Err(e) => return Err(e),
    };
    let policy = session.read_policy();
    match (anchored, req_kind) {
        (AnchoredTarget::Virtual(a), AnchoredTarget::Virtual(b)) if a == &b => Ok(None),
        (AnchoredTarget::Uri(a), AnchoredTarget::Uri(b)) if a == &b => Ok(None),
        (AnchoredTarget::File(prim), AnchoredTarget::File(req)) => {
            if &req == prim {
                return Ok(None);
            }
            if !matches!(policy, SessionReadPolicy::DenyAll) {
                if let (Some(prim_dir), Some(req_dir), Some(req_name)) = (
                    prim.parent(),
                    req.parent(),
                    req.file_name().and_then(|n| n.to_str()),
                ) {
                    let allowed = session.server().allowed_siblings();
                    if prim_dir == req_dir && allowed.contains(req_name) {
                        let existing = table.snapshot().await?.into_iter().find_map(|(_, e)| {
                            let p = e.store.path()?.to_str()?;
                            matches!(parse_target_kind(p), Ok(AnchoredTarget::File(ref f)) if f == prim)
                                .then_some(e.store)
                        });
                        let resolver = match existing.as_ref() {
                            Some(st) => store_auth_resolver(session, st),
                            None => session.server().auth_resolver().cloned(),
                        };
                        let existing_b = existing.map(|st| st.backend().clone());
                        let (o, prim_path, name) = (opener.clone(), prim.clone(), req_name.to_string());
                        let prim_b = run_blocking(move || {
                            let backend: Arc<dyn StoreBackend> = match existing_b {
                                Some(b) => b,
                                None => match std::fs::metadata(&prim_path) {
                                    Ok(m) if m.is_file() => o
                                        .open(&StoreOpenParams {
                                            target: prim_path.to_string_lossy().into_owned(),
                                            read_only: true,
                                            ..Default::default()
                                        })?
                                        .backend,
                                    Ok(_) => {
                                        return Err(RpcError::new(
                                            RpcErrorCode::InternalError,
                                            "anchored primary store path is not a regular file",
                                        ));
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                        Arc::new(MemoryBackend::new())
                                    }
                                    Err(e) => {
                                        return Err(RpcError::new(
                                            RpcErrorCode::InternalError,
                                            format!("failed to stat anchored primary store: {e}"),
                                        ));
                                    }
                                },
                            };
                            policy.authorize_open_sibling_for_backend(
                                backend.as_ref(),
                                &allowed,
                                &name,
                                resolver.as_ref(),
                            )?;
                            Ok(backend)
                        })
                        .await?;
                        return Ok(Some(Store::from_backend_unhooked(prim_b)));
                    }
                }
            }
            if is_admin {
                return Ok(None);
            }
            Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: store session cannot open a different store target",
            ))
        }
        _ if is_admin => Ok(None),
        _ => Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: store session cannot pivot store targets",
        )),
    }
}

/// Prevents unauthenticated `store/open` (or lazy tool open) on an armed server from creating new
/// SQLite database files on disk (only pre-existing files may be opened read-only).
fn reject_unauthenticated_file_creation(raw_target: &str) -> Result<(), RpcError> {
    match parse_target_kind(raw_target)? {
        AnchoredTarget::Virtual(_) | AnchoredTarget::Uri(_) => Ok(()),
        AnchoredTarget::File(canon) => {
            if !canon.is_file() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: unauthenticated store client cannot create a new store file",
                ));
            }
            Ok(())
        }
    }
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
            session.require_method_auth(METHOD_STORE_OPEN)?;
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
            let sibling_primary =
                authorize_open_target_for_session(&t, &o, &session, &p.target).await?;
            let read_only = p.read_only || unauth || is_read_only_sqlite_target(&p.target);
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
            let path = opened.path.as_deref().map(redact_store_uri);
            let backend_name = opened.backend_name.clone();
            let store_key = path.clone().unwrap_or_else(|| redact_store_uri(&raw_target));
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
            let is_remote = store.backend().is_remote_rpc();
            let mut head_seq = if !read_only && session.server().is_multi_user() && !is_remote {
                let b = store.backend().clone();
                run_blocking(move || head_seq_sync(b.as_ref())).await?
            } else {
                head_seq
            };
            let is_sibling = sibling_primary.is_some();
            if let Some(prim_store) = sibling_primary.filter(|_| !read_only || is_remote) {
                head_seq = auth::propagate_sibling_multi_user(
                    &prim_store,
                    &store,
                    session.server().is_multi_user(),
                    head_seq,
                )
                .await?;
            }
            let isolated_edge_kinds = store.backend().isolated_edge_kinds();
            let mutable_tag_prefixes = store.mutable_tag_prefixes();
            let store_id = t.insert(None, store, read_only, is_sibling).await;
            Ok(StoreOpenResult {
                store_id,
                backend: backend_name,
                path,
                head_seq,
                isolated_edge_kinds,
                mutable_tag_prefixes,
            })
        }
    })?;

    let (t_sib, o_sib, s_sib) = (table.clone(), opener.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |p: StoreOpenSiblingParams| {
        let (t, o, s) = (t_sib.clone(), o_sib.clone(), s_sib.clone());
        async move {
            s.require_method_auth(METHOD_STORE_OPEN_SIBLING)?;
            let entry = t.get_entry(&p.store_id).await?;
            if entry.is_sibling && !s.is_admin_or_unarmed() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: cannot open sibling store from a sibling handle",
                ));
            }
            let (primary_store, primary_ro) = (entry.store, entry.read_only);
            let primary_base = primary_store
                .path()
                .and_then(|pp| pp.file_name())
                .and_then(|n| n.to_str());
            let clean = validate_sibling_filename(&p.filename, primary_base)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let allowed = s.server().allowed_siblings();
            let policy = s.read_policy();
            policy.authorize_open_sibling(&allowed, &clean)?;
            if !matches!(policy, SessionReadPolicy::AllowAll) {
                let pb = primary_store.backend().clone();
                let resolver = store_auth_resolver(&s, &primary_store);
                let clean_chk = clean.clone();
                run_blocking(move || {
                    policy.authorize_open_sibling_for_backend(
                        pb.as_ref(),
                        &allowed,
                        &clean_chk,
                        resolver.as_ref(),
                    )
                })
                .await?;
            }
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
            let live_pw = primary_store.clone_live_protected_writes();
            let is_remote = sib_backend.is_remote_rpc();
            let sib_store = if is_remote {
                Store::from_backend_unhooked(sib_backend).with_protected_writes(live_pw)
            } else {
                match o.sibling_hooks(&sib_backend, &live_pw)? {
                    Some(shared) => Store::from_backend_unhooked(sib_backend)
                        .with_protected_writes(live_pw)
                        .with_hooks(shared),
                    None => Store::from_backend(sib_backend).with_protected_writes(live_pw),
                }
            };
            if !is_remote {
                s.server()
                    .attach_auth_resolver(&sib_store)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            }
            let read_only = primary_ro || unauth;
            let head_seq = if !read_only || is_remote {
                auth::propagate_sibling_multi_user(
                    &primary_store,
                    &sib_store,
                    s.server().is_multi_user(),
                    head_seq,
                )
                .await?
            } else {
                head_seq
            };
            let isolated_edge_kinds = sib_store.backend().isolated_edge_kinds();
            let mutable_tag_prefixes = sib_store.mutable_tag_prefixes();
            let store_id = t.insert(None, sib_store, read_only, true).await;
            Ok(StoreOpenSiblingResult {
                opened: Some(StoreOpenResult {
                    store_id,
                    backend: backend_name,
                    path,
                    head_seq,
                    isolated_edge_kinds,
                    mutable_tag_prefixes,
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
                s.require_method_auth(METHOD_STORE_CLOSE)?;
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
            s.require_method_auth(METHOD_STORE_ENSURE_TABLE)?;
            let policy = s.read_policy();
            policy.authorize_ensure_table_static(&p.spec.name)?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                policy.authorize_ensure_table_for_backend(b.as_ref(), &p.spec.name)?;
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
            s.require_method_auth(METHOD_STORE_DROP_TABLE)?;
            let clean = validate_droppable_table(&p.table)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let b = t.get_writable(&p.store_id).await?;
            let res = run_blocking(move || {
                b.drop_table(&clean)
                    .map(|dropped| StoreDropTableResult { dropped })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            })
            .await?;
            if res.dropped {
                if let Some(authz) = s.server().read_authorizer() {
                    authz.invalidate_all();
                }
            }
            Ok(res)
        }
    })?;

    let (t_read, s_read) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
        let (t, s) = (t_read.clone(), s_read.clone());
        async move {
            s.require_method_auth(METHOD_STORE_READ)?;
            let policy = s.read_policy();
            policy.authorize_read_req_static(&p.req)?;
            if matches!(policy, SessionReadPolicy::DenyAll) {
                if let Some(prim) = s.server().primary_target() {
                    reject_unauthenticated_file_creation(prim)?;
                }
            }
            let b = t.get(&p.store_id).await?;
            run_blocking(move || policy.execute_read(b.as_ref(), p.req)).await
        }
    })?;

    let (t_apage, s_apage) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_ACTIVE_NODES_PAGE, move |p: StoreActiveNodesPageParams| {
        let (t, s) = (t_apage.clone(), s_apage.clone());
        async move {
            s.require_method_auth(METHOD_STORE_ACTIVE_NODES_PAGE)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                policy.execute_active_nodes_page(b.as_ref(), p.after_id.as_deref(), p.limit)
            })
            .await
        }
    })?;

    let (t_tpage, s_tpage) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_TAGGED_PAGE, move |p: StoreTaggedPageParams| {
        let (t, s) = (t_tpage.clone(), s_tpage.clone());
        async move {
            s.require_method_auth(METHOD_STORE_TAGGED_PAGE)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || policy.execute_tagged_page(b.as_ref(), &p.req)).await
        }
    })?;

    let (t_itree, s_itree) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_INCOMING_TREE, move |p: StoreIncomingTreeParams| {
        let (t, s) = (t_itree.clone(), s_itree.clone());
        async move {
            s.require_method_auth(METHOD_STORE_INCOMING_TREE)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || policy.execute_incoming_tree(b.as_ref(), &p.req)).await
        }
    })?;

    let (t_epage, s_epage) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_EVENTS_PAGE, move |p: StoreEventsPageParams| {
        let (t, s) = (t_epage.clone(), s_epage.clone());
        async move {
            s.require_method_auth(METHOD_STORE_EVENTS_PAGE)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || policy.execute_events_page(b.as_ref(), &p.req)).await
        }
    })?;

    let (t_try, s_try) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_TRY_READ_TABLE, move |p: StoreTryReadTableParams| {
        let (t, s) = (t_try.clone(), s_try.clone());
        async move {
            s.require_method_auth(METHOD_STORE_TRY_READ_TABLE)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                policy
                    .execute_try_read_table(b.as_ref(), &p.spec, p.req)
                    .map(|result| StoreTryReadTableResult { result })
            })
            .await
        }
    })?;

    let (t_revs, s_revs) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_TABLE_REVS, move |p: StoreTableRevsParams| {
        let (t, s) = (t_revs.clone(), s_revs.clone());
        async move {
            s.require_method_auth(METHOD_STORE_TABLE_REVS)?;
            let policy = s.read_policy();
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                policy
                    .execute_table_revs(b.as_ref(), &p.tables)
                    .map(|revs| StoreTableRevsResult { revs })
            })
            .await
        }
    })?;

    let (t_commit, s_commit) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_COMMIT, move |p: StoreCommitParams| {
        let (t, s) = (t_commit.clone(), s_commit.clone());
        async move {
            s.require_method_auth(METHOD_STORE_COMMIT)?;
            let (store, read_only) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, allowed_roles) = s
                .authorize_commit_for_store(
                    Some(&store),
                    p.caller.as_deref(),
                    &p.ops,
                    &p.delegated_tags,
                )
                .await?;
            if read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let policy = s.read_policy();
            policy
                .authorize_commit_tables_static(&p.preconditions, &p.ops)
                .map_err(commit_error_to_rpc)?;
            if !matches!(policy, SessionReadPolicy::AllowAll) {
                let b = store.backend().clone();
                let pre = p.preconditions.clone();
                let ops = p.ops.clone();
                run_blocking(move || {
                    policy
                        .authorize_commit_tables_for_backend(b.as_ref(), &pre, &ops)
                        .map_err(commit_error_to_rpc)?;
                    policy.authorize_commit_nodes(b.as_ref(), &pre, &ops).map_err(commit_error_to_rpc)
                })
                .await?;
            }
            if !p.isolated_edge_kinds.is_empty() && s.is_admin_or_unarmed() {
                for k in p.isolated_edge_kinds.iter().take(32) {
                    if let Ok(valid) = crate::backend::validate_edge_kind(Some(k)) {
                        store.isolate_edge_kind(&valid);
                    }
                }
            }
            let meta = s
                .stamp_commit_meta_for_store(
                    &caller,
                    &store,
                    crate::backend::CommitMeta {
                        client_op_id: p.client_op_id,
                        request_hash: p.request_hash.filter(|_| s.is_admin_or_unarmed()),
                        delegated_tags: allowed_roles,
                        initiating_principal: p.initiating_principal,
                        provenance: p.provenance,
                        wake_token: p.wake_token,
                        caller_privilege: p.caller_privilege,
                        wake_verified: false,
                    },
                )
                .await?;
            let res = store
                .commit_async_with_meta(&caller, &p.preconditions, &p.ops, meta)
                .await
                .map_err(commit_error_to_rpc)?;
            if let Some(authz) = s.server().read_authorizer() {
                for ev in &res.events {
                    authz.on_event(ev);
                }
            }
            Ok(res)
        }
    })?;

    let (t_res_op, s_res_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_RESERVE_OP, move |p: StoreReserveOpParams| {
        let (t, s) = (t_res_op.clone(), s_res_op.clone());
        async move {
            s.require_method_auth(METHOD_STORE_RESERVE_OP)?;
            let (store, read_only) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, _) = s
                .authorize_commit_for_store(Some(&store), Some(&p.caller), &[], &[])
                .await?;
            if read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let b = store.backend().clone();
            run_blocking(move || {
                b.reserve_op(&caller.principal, &p.client_op_id, &p.boot_id, &p.request_hash)
                    .map_err(commit_error_to_rpc)
            })
            .await
        }
    })?;

    let (t_ren_op, s_ren_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_RENEW_OP, move |p: StoreRenewOpParams| {
        let (t, s) = (t_ren_op.clone(), s_ren_op.clone());
        async move {
            s.require_method_auth(METHOD_STORE_RENEW_OP)?;
            let (store, read_only) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, _) = s
                .authorize_commit_for_store(Some(&store), Some(&p.caller), &[], &[])
                .await?;
            if read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let b = store.backend().clone();
            run_blocking(move || {
                b.renew_op(&caller.principal, &p.client_op_id, &p.boot_id)
                    .map_err(commit_error_to_rpc)
            })
            .await
        }
    })?;

    let (t_cmp_op, s_cmp_op) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_COMPLETE_OP, move |p: StoreCompleteOpParams| {
        let (t, s) = (t_cmp_op.clone(), s_cmp_op.clone());
        async move {
            s.require_method_auth(METHOD_STORE_COMPLETE_OP)?;
            let (store, read_only) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, _) = s
                .authorize_commit_for_store(Some(&store), Some(&p.caller), &[], &[])
                .await?;
            if read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let b = store.backend().clone();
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
            s.require_method_auth(METHOD_STORE_FAIL_OP_UNKNOWN)?;
            let (store, read_only) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, _) = s
                .authorize_commit_for_store(Some(&store), Some(&p.caller), &[], &[])
                .await?;
            if read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let b = store.backend().clone();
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
            s.require_method_auth(METHOD_STORE_OP_STATUS)?;
            let (store, _) = t.get_store_with_ro(&p.store_id).await?;
            let (caller, _) = s
                .authorize_commit_for_store(Some(&store), Some(&p.caller), &[], &[])
                .await?;
            let b = store.backend().clone();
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
            s.require_method_auth(METHOD_STORE_PRUNE_EVENTS)?;
            let b = t.get_writable(&p.store_id).await?;
            run_blocking(move || {
                b.prune_events_through(p.through_seq)
                    .map(|deleted| StorePruneEventsResult { deleted })
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            })
            .await
        }
    })?;

    let (t_export, s_export) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_EXPORT, move |p: StoreExportParams| {
        let (t, s) = (t_export.clone(), s_export.clone());
        async move {
            s.require_method_auth(METHOD_STORE_EXPORT)?;
            let b = t.get(&p.store_id).await?;
            run_blocking(move || {
                b.export(p.req).map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            })
            .await
        }
    })?;

    let (t_scratch, s_scratch) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_SIMULATE_SCRATCH, move |p: StoreSimulateScratchParams| {
        let (t, s) = (t_scratch.clone(), s_scratch.clone());
        async move {
            s.require_method_auth(METHOD_STORE_SIMULATE_SCRATCH)?;
            let policy = s.read_policy();
            policy.authorize_scratch_request_static(&p.req)?;
            let allowed_siblings = s.server().allowed_siblings();
            let (raw_backend, store) =
                match p.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(id) => {
                        let entry = t.get_entry(id).await?;
                        let b = entry.store.backend().clone();
                        let raw = Arc::clone(&b);
                        let scoped: Arc<dyn StoreBackend> =
                            if matches!(policy, SessionReadPolicy::AllowAll) {
                                b
                            } else {
                                Arc::new(SessionScopedBackend {
                                    inner: b,
                                    policy: policy.clone(),
                                    allowed_siblings,
                                    auth_resolver: store_auth_resolver(&s, &entry.store),
                                    is_sibling: entry.is_sibling,
                                })
                            };
                        (Some(raw), Some(Store::from_backend_unhooked(scoped)))
                    }
                    None => (None, None),
                };
            run_blocking(move || {
                match raw_backend.as_deref() {
                    Some(raw) => policy.authorize_scratch_request_for_backend(raw, &p.req)?,
                    None => policy.authorize_scratch_request(&p.req)?,
                }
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
            s.require_method_auth(METHOD_STORE_FILE_ACTION)?;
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
            let policy = s.read_policy();
            let check_write = match p.action {
                StoreFileAction::Write { overwrite: true, .. } | StoreFileAction::Delete => {
                    if !s.is_admin_or_unarmed() {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "permission denied: file overwrite/delete requires admin or unarmed session",
                        ));
                    }
                    None
                }
                StoreFileAction::Write { overwrite: false, .. } => {
                    s.require_write_session()?;
                    policy.authorize_file_write_noclobber(&rel)?;
                    Some(true)
                }
                StoreFileAction::Read | StoreFileAction::Exists => {
                    policy.authorize_file_read(&rel)?;
                    Some(false)
                }
            };
            let entry = t.get_entry(&p.store_id).await?;
            if entry.is_sibling && !s.is_admin_or_unarmed() {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: file_action on sibling store requires admin or unarmed session",
                ));
            }
            if check_write != Some(false) && entry.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("store '{}' is read-only", p.store_id),
                ));
            }
            let st = entry.store;
            let resolver = store_auth_resolver(&s, &st);
            let b = st.backend().clone();
            run_blocking(move || {
                match check_write {
                    Some(true) => policy.authorize_file_write_noclobber_for_backend(
                        b.as_ref(),
                        &rel,
                        resolver.as_ref(),
                    )?,
                    Some(false) => {
                        policy.authorize_file_read_for_backend(b.as_ref(), &rel, resolver.as_ref())?
                    }
                    None => {}
                }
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
    reg.register_raw(
        MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
        Arc::new(move |raw, _sink, _cancel| {
            let (t, o, s, st) = (t_call.clone(), o_call.clone(), s_call.clone(), st_call.clone());
            Box::pin(async move {
                let p: ToolCallEnvelope = serde_json::from_value(raw).map_err(|e| {
                    RpcError::new(RpcErrorCode::InvalidParams, format!("decode params: {e}"))
                })?;
                let res = Box::pin(handle_tool_call(t, o, s, st, p)).await?;
                serde_json::to_value(res).map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("encode result: {e}"))
                })
            })
        }),
    )?;
    Ok(())
}
