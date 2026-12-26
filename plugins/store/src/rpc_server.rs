//! Backend-agnostic `core::rpc` server for `store/*` shared by `impromptu-store` and external
//! [`StoreBackend`] plugins.

mod auth;

#[cfg(feature = "sqlite")]
use auth::read_store_path_from_config;
use auth::SessionScopedBackend;
pub use auth::{
    store_method_auth_tier, SessionReadPolicy, StoreInitFn, StoreMethodAuthTier, StoreServerAuth,
    StoreSessionAuth, DEFAULT_ALLOWED_SIBLING_DB, DEFAULT_STORE_CRON_TICK_INTERVAL,
    STORE_ALLOWED_SIBLINGS_ENV, STORE_AUTH_SCOPE_ENV, STORE_METHOD_AUTH_TIERS,
    STORE_RESTRICTED_TABLES_ENV,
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
    StoreExportParams, StoreFailOpUnknownParams, StoreFileActionParams, StoreIncomingTreeParams,
    StoreOkResult,
    StoreOpStatusParams, StoreOpStatusResult, StoreOpenParams, StoreOpenResult,
    StoreOpenSiblingParams, StoreOpenSiblingResult, StorePruneEventsParams,
    StorePruneEventsResult, StoreReadParams, StoreReserveOpParams, StoreSimulateScratchParams,
    StoreActiveNodesPageParams, StoreTaggedPageParams, StoreTryReadTableParams,
    StoreTryReadTableResult, StoreWatchEnded,
    StoreWatchParams, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT, METHOD_STORE_COMPLETE_OP,
    METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE, METHOD_STORE_EXPORT,
    METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN,
    METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS,
    METHOD_STORE_READ, METHOD_STORE_RESERVE_OP, METHOD_STORE_SIMULATE_SCRATCH,
    METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_TAGGED_PAGE, METHOD_STORE_TRY_READ_TABLE,
    METHOD_STORE_WATCH,
};
use crate::scratch::simulate_scratch_commit;
#[cfg(feature = "sqlite")]
use crate::sqlite::SqliteBackend;
use crate::sqlite_util::{classify_sqlite_path, SqlitePathKind};
use crate::tools::{StoreRouter, StoreSlot};
use crate::{MemoryBackend, NoopBackend, Store};
use impromptu_core::child::{arm_parent_death_signal, spawn_signal_shutdown};
#[cfg(unix)]
use impromptu_core::child::{is_die_with_parent_enabled, parent_pid};
use impromptu_core::plugin::{
    register_plugin_lifecycle, HostContext, ToolCallParams, ToolsListParams, ToolsListResult,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_turn::plugin::ToolCallResult;
use impromptu_turn::DoorClass;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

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
            if auth.is_multi_user() {
                auth::ensure_store_multi_user(&store).await.map_err(|e| e.message)?;
            }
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
    if !read_only && auth.is_multi_user() {
        auth::ensure_store_multi_user(&store).await.map_err(|e| e.message)?;
    }
    if !disable_protected_writes {
        if let (Some(init), Some(hooks)) = (auth.store_initializer(), store.hooks()) {
            hooks.run_initializer_once(|| init(&store, pw_cfg_path))?;
        }
    }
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

    /// Returns a shared [`StoreHooks`] instance for a cached sibling backend so concurrent
    /// `store/open_sibling` clients reuse one hook engine instead of spawning one per connection.
    fn sibling_hooks(
        &self,
        _backend: &Arc<dyn StoreBackend>,
        _policy: &crate::policy::ProtectedWrites,
    ) -> Result<Option<Arc<StoreHooks>>, RpcError> {
        Ok(None)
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
                key,
                CachedSharedStore {
                    backend: Arc::downgrade(&opened.backend),
                    hooks: Arc::downgrade(&hooks),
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
            if let Some((existing, Some(shared_hooks), backend_name)) = guard
                .get(key)
                .filter(|e| default_ro || !e.read_only)
                .and_then(|e| {
                    e.backend.upgrade().map(|b| (b, e.hooks.upgrade(), e.backend_name.clone()))
                })
            {
                return Ok(Some((
                    id.clone(),
                    OpenedStore {
                        backend: existing,
                        backend_name,
                        path: Some(raw_path.clone()),
                        shared_hooks: Some(shared_hooks),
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
            if let Some((existing, Some(shared_hooks), backend_name)) = guard
                .get(&key)
                .filter(|e| default_ro || !e.read_only)
                .and_then(|e| {
                    e.backend.upgrade().map(|b| (b, e.hooks.upgrade(), e.backend_name.clone()))
                })
            {
                *def_guard = Some((id.clone(), key, p.clone()));
                return Ok(Some((
                    id,
                    OpenedStore {
                        backend: existing,
                        backend_name,
                        path: Some(p.clone()),
                        shared_hooks: Some(shared_hooks),
                    },
                )));
            }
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
                CachedSharedStore {
                    backend: Arc::downgrade(&opened.backend),
                    hooks: Arc::downgrade(&hooks),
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

struct StoreEntry {
    store: Store,
    read_only: bool,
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
                    .or_insert(StoreEntry { store, read_only: default_ro });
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
            let mut out = Vec::with_capacity(count);
            for ev in events {
                max_seq = max_seq.max(ev.seq);
                if wf
                    .as_ref()
                    .is_some_and(|f| !event_matches_watch_filter(b.as_ref(), &ev, f, &isolated))
                {
                    continue;
                }
                let matched = hs
                    .as_deref()
                    .is_none_or(|h| event_matches_handles_isolated(&ev, h, &isolated));
                if !matched {
                    continue;
                }
                if !pol.is_event_visible(b.as_ref(), &ev, &mut cache)? {
                    continue;
                }
                out.push(ev);
            }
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
            authorize_open_target_for_session(&table, &session, &target).await?;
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
    let eff_caller = if tool_door != DoorClass::Read {
        let target_store = entries
            .iter()
            .find(|(id, _, _)| id == resolved_alias)
            .map(|(_, st, _)| st);
        session
            .authorize_commit_for_store(target_store, Some(&state.caller.principal), &[], &[])
            .await?
            .0
    } else {
        state.caller.clone()
    };
    let allowed_siblings = session.server().allowed_siblings();
    let slots = entries
        .into_iter()
        .map(|(alias, store, _)| StoreSlot {
            primary: alias == primary_alias,
            alias,
            store: SessionScopedBackend::wrap_store(
                store,
                policy.clone(),
                allowed_siblings.clone(),
            ),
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

async fn authorize_open_target_for_session(
    table: &StoreTable,
    session: &StoreSessionAuth,
    raw_target: &str,
) -> Result<(), RpcError> {
    if session.is_admin_or_unarmed() {
        return Ok(());
    }
    let Some(ref anchored) = table.anchored_primary else {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: armed store server has no anchored primary target",
        ));
    };
    let req_kind = parse_target_kind(raw_target)?;
    let policy = session.read_policy();
    match (anchored, req_kind) {
        (AnchoredTarget::Virtual(a), AnchoredTarget::Virtual(b)) if a == &b => Ok(()),
        (AnchoredTarget::Uri(a), AnchoredTarget::Uri(b)) if a == &b => Ok(()),
        (AnchoredTarget::File(prim), AnchoredTarget::File(req)) => {
            if &req == prim {
                return Ok(());
            }
            if !matches!(policy, SessionReadPolicy::DenyAll) {
                if let (Some(prim_dir), Some(req_dir), Some(req_name)) = (
                    prim.parent(),
                    req.parent(),
                    req.file_name().and_then(|n| n.to_str()),
                ) {
                    if prim_dir == req_dir
                        && session.server().allowed_siblings().contains(req_name)
                    {
                        return Ok(());
                    }
                }
            }
            Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: store session cannot open a different store target",
            ))
        }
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
            authorize_open_target_for_session(&t, &session, &p.target).await?;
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
            let head_seq = if !read_only && session.server().is_multi_user() {
                let b = store.backend().clone();
                run_blocking(move || head_seq_sync(b.as_ref())).await?
            } else {
                head_seq
            };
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

    let (t_sib, o_sib, s_sib) = (table.clone(), opener.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |p: StoreOpenSiblingParams| {
        let (t, o, s) = (t_sib.clone(), o_sib.clone(), s_sib.clone());
        async move {
            s.require_method_auth(METHOD_STORE_OPEN_SIBLING)?;
            let (primary_store, primary_ro) = t.get_store_with_ro(&p.store_id).await?;
            let primary_base = primary_store
                .path()
                .and_then(|pp| pp.file_name())
                .and_then(|n| n.to_str());
            let clean = validate_sibling_filename(&p.filename, primary_base)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let allowed = s.server().allowed_siblings();
            s.read_policy().authorize_open_sibling(&allowed, &clean)?;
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
            let sib_store = match o.sibling_hooks(&sib_backend, &live_pw)? {
                Some(shared) => Store::from_backend_unhooked(sib_backend)
                    .with_protected_writes(live_pw)
                    .with_hooks(shared),
                None => Store::from_backend(sib_backend).with_protected_writes(live_pw),
            };
            let read_only = primary_ro || unauth;
            let head_seq = if !read_only {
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
            s.read_policy().authorize_ensure_table(&p.spec.name)?;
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
            s.require_method_auth(METHOD_STORE_DROP_TABLE)?;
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

    let (t_read, s_read) = (table.clone(), session.clone());
    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
        let (t, s) = (t_read.clone(), s_read.clone());
        async move {
            s.require_method_auth(METHOD_STORE_READ)?;
            let policy = s.read_policy();
            policy.authorize_read_req(&p.req)?;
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
                .authorize_commit_tables(&p.preconditions, &p.ops)
                .map_err(commit_error_to_rpc)?;
            if !matches!(policy, SessionReadPolicy::AllowAll) {
                let b = store.backend().clone();
                let pre = p.preconditions.clone();
                let ops = p.ops.clone();
                run_blocking(move || {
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
            policy.authorize_scratch_request(&p.req)?;
            let allowed_siblings = s.server().allowed_siblings();
            let store = match p.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => {
                    let b = t.get(id).await?;
                    let scoped: Arc<dyn StoreBackend> = if matches!(policy, SessionReadPolicy::AllowAll)
                    {
                        b
                    } else {
                        Arc::new(SessionScopedBackend {
                            inner: b,
                            policy,
                            allowed_siblings,
                        })
                    };
                    Some(Store::from_backend_unhooked(scoped))
                }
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
                    s.read_policy().authorize_file_write_noclobber(&rel)?;
                    t.get_writable(&p.store_id).await?
                }
                StoreFileAction::Read | StoreFileAction::Exists => {
                    s.read_policy().authorize_file_read(&rel)?;
                    t.get(&p.store_id).await?
                }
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
    run_io_store_server_with_env_and_init(
        plugin_name,
        plugin_version,
        opener,
        env,
        None,
        reader,
        writer,
    )
    .await
}

/// Variant of [`run_io_store_server_with_env`] attaching an authoritative [`StoreInitFn`] (e.g.
/// registering first-party graph schemas and strict `GraphSchemaRegistry` enforcement on opened
/// stores).
pub async fn run_io_store_server_with_env_and_init<R, W>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    env: &std::collections::BTreeMap<String, String>,
    store_initializer: Option<StoreInitFn>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut auth = StoreServerAuth::from_env_map(env);
    if let Some(init) = store_initializer {
        auth = auth.with_store_initializer(init);
    }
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
    run_stdio_store_server_with_init(plugin_name, plugin_version, opener, None).await
}

pub async fn run_stdio_store_server_with_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    let mut auth = StoreServerAuth::from_env();
    if let Some(init) = store_initializer {
        auth = auth.with_store_initializer(init);
    }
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
    run_unix_store_server_with_init(plugin_name, plugin_version, opener, socket_path, None).await
}

/// Runs a multi-client NDJSON `core::rpc` server over `socket_path` with an optional host-supplied
/// [`StoreInitFn`] applied to every opened authoritative hooked [`Store`].
#[cfg(unix)]
pub async fn run_unix_store_server_with_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    let die_with_parent = is_die_with_parent_enabled();
    let opts = UnixStoreServerOpts {
        watch_interval: DEFAULT_UNIX_STORE_WATCH_INTERVAL,
        idle_timeout: (!die_with_parent && is_temp_socket_path(socket_path))
            .then_some(DEFAULT_TEMP_STORE_IDLE_TIMEOUT),
    };
    run_unix_store_server_inner(
        plugin_name,
        plugin_version,
        opener,
        socket_path,
        opts,
        store_initializer,
    )
    .await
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
    run_unix_store_server_inner(plugin_name, plugin_version, opener, socket_path, opts, None).await
}

/// Variant of [`run_unix_store_server_with_opts`] attaching an authoritative [`StoreInitFn`].
#[cfg(unix)]
pub async fn run_unix_store_server_with_opts_and_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    run_unix_store_server_inner(
        plugin_name,
        plugin_version,
        opener,
        socket_path,
        opts,
        store_initializer,
    )
    .await
}

#[cfg(unix)]
async fn run_unix_store_server_inner(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
    store_initializer: Option<StoreInitFn>,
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
    let (mut server_auth, created_tok_path) = StoreServerAuth::for_unix_socket(socket_path)?;
    if let Some(init) = store_initializer {
        server_auth = server_auth.with_store_initializer(init);
    }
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
pub async fn run_unix_store_server_with_init(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _store_initializer: Option<StoreInitFn>,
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

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_opts_and_init(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _opts: UnixStoreServerOpts,
    _store_initializer: Option<StoreInitFn>,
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
