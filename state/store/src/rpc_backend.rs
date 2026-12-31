//! Out-of-process `core::rpc` client implementing [`StoreBackend`] over [`RpcPeer`].
//!
//! All [`RpcPeer`] I/O and `store/watch` streaming run on a dedicated `store-rpc-driver` thread
//! so synchronous [`StoreBackend`] calls never panic or deadlock on `current_thread` Tokio
//! runtimes.

use crate::backend::{
    advance_events_page_cursor, default_active_nodes_page, default_query_incoming_tree,
    default_query_tagged_page, events_page_result_from_raw, validate_sibling_filename,
    validate_table_revs_request, CommitError,
    CommitMeta, CommitOp, CommitResult, EventsPageQuery, EventsPageResult, Handle,
    IncomingTreeQuery, IncomingTreeResult, Node,
    OpCompletion, OpReserveResult, OpStatusRecord, Precondition, StoreBackend, StoreEvent,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadResult, TaggedPageQuery,
    TaggedPageResult,
};
use crate::daemon::active_shared_socket_for_db;
pub use crate::daemon::{
    canonical_store_path_str, ensure_store_daemon, is_noop_target, open_store_path,
    open_store_target, resolve_shared_store_lock_path, resolve_shared_store_pid_path,
    resolve_shared_store_socket_path, resolve_ui_discovery_path, SharedStoreServer,
    StorePeerEndpoint,
};
use crate::export::{StoreExportRequest, StoreExportResult};
use crate::orm::{TableSchema, TableSpec};
use crate::policy::{
    generate_store_secret, mint_store_auth_token, read_admin_token_env,
    read_admin_token_file, socket_admin_token_path, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
};
use crate::pubsub::{PublishHub, StoreSubscription, WatchFilter};
use crate::rpc::{
    rpc_error_to_commit, StoreCloseParams, StoreCloseResult, StoreCommitParams,
    StoreCompleteOpParams, StoreDropTableParams, StoreDropTableResult, StoreEnsureTableParams,
    StoreEventsPageParams, StoreExportParams, StoreFailOpUnknownParams, StoreFileActionParams,
    StoreIncomingTreeParams,
    StoreOpStatusParams,
    StoreOpStatusResult, StoreOpenParams, StoreOpenResult, StoreOpenSiblingParams,
    StoreOpenSiblingResult, StorePruneEventsParams, StorePruneEventsResult, StoreReadParams,
    StoreActiveNodesPageParams, StoreRenewOpParams, StoreReserveOpParams,
    StoreSimulateScratchParams,
    StoreTableRevsParams, StoreTableRevsResult, StoreTaggedPageParams,
    StoreTryReadTableParams, StoreTryReadTableResult, StoreWatchEnded, StoreWatchParams,
    METHOD_STORE_CLOSE, METHOD_STORE_COMMIT, METHOD_STORE_COMPLETE_OP, METHOD_STORE_DROP_TABLE,
    METHOD_STORE_ENSURE_TABLE, METHOD_STORE_EVENTS_PAGE, METHOD_STORE_EXPORT,
    METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION,
    METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN, METHOD_STORE_OPEN_SIBLING,
    METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS, METHOD_STORE_READ, METHOD_STORE_RENEW_OP,
    METHOD_STORE_RESERVE_OP,
    METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_SIMULATE_SCRATCH, METHOD_STORE_TABLE_REVS,
    METHOD_STORE_TAGGED_PAGE,
    METHOD_STORE_TRY_READ_TABLE,
    METHOD_STORE_WATCH, RPC_VERSION,
};
use crate::scratch::{ScratchCommitRequest, ScratchCommitResponse};
use crate::sqlite_util::{classify_sqlite_path, SqlitePathKind};
use crate::store::{Store, StoreOpener, StoreTarget};
use crate::adapter::{
    is_remote_store_target, parse_store_uri_scheme, redact_store_uri,
    redact_uri_passwords_in_text, uri_has_query_key, CoreStoreSection, StoreBackendKind,
    DRIVERLESS_BACKEND_ERR_MARKER, STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET,
};
use crate::daemon::local_io::{resolve_path, ChildProcessGroup};
use crate::plugin_bridge::{load_plugins_from_config, policy_for_plugin, resolve_bare_plugin_exe};
use crate::rpc::StoreOkResult;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::plugin::{
    lookup_builtin_for_spec,
    lookup_builtin_plugin,
    BuiltinEntry,
    HelloParams,
    HelloReply,
    InprocLaunch,
    PluginSpec,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::runtime::RuntimeFlavor;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

pub use impromptu_core::state::{STORE_BIN_ENV, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV};
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Alias for [`RpcStoreBackend`] emphasizing its role as the zero-backend wire client.
pub type RpcStoreClient = RpcStoreBackend;

/// Error from connecting, handshaking, or opening a store on an [`RpcPeer`], tagged with whether
/// the failure was a transport disconnect (eligible for retry/local fallback on auto-discovered
/// shared sockets) rather than an auth, permission, protocol, or server-side rejection.
#[derive(Debug)]
struct ConnectError {
    message: String,
    disconnected: bool,
}

impl ConnectError {
    fn disconnected(message: impl Into<String>) -> Self {
        Self { message: redact_uri_passwords_in_text(&message.into()), disconnected: true }
    }

    fn other(message: impl Into<String>) -> Self {
        Self { message: redact_uri_passwords_in_text(&message.into()), disconnected: false }
    }

    fn from_rpc(err: &RpcError, message: impl Into<String>) -> Self {
        // `core::rpc` emits `Upstream` exclusively for closed writer/reader transports (and
        // `reader_loop` can drop pending calls before `writer_loop` flips `peer.is_closed()`).
        // Auth/protocol/server rejections carry distinct codes (`Forbidden`, `Invalid*`, etc.)
        // and must stay fail-closed even if the peer closes right after replying.
        Self {
            message: redact_uri_passwords_in_text(&message.into()),
            disconnected: err.code == RpcErrorCode::Upstream.code(),
        }
    }
}

impl From<ConnectError> for String {
    fn from(err: ConnectError) -> Self {
        err.message
    }
}

#[cfg(unix)]
fn is_transient_socket_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        err.kind(),
        ErrorKind::NotFound
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
    )
}

fn short_backend_name(kind: &StoreBackendKind) -> String {
    match kind {
        StoreBackendKind::Sqlite => "sqlite".to_string(),
        StoreBackendKind::Memory => "memory".to_string(),
        StoreBackendKind::Plugin(name) => {
            let low = name.trim().to_ascii_lowercase();
            let short = low
                .strip_suffix("_store")
                .or_else(|| low.strip_suffix("-store"))
                .unwrap_or(&low);
            if short == "postgresql" {
                "postgres".to_string()
            } else {
                short.to_string()
            }
        }
    }
}

fn socket_backend_matches(kind: &StoreBackendKind, raw_backend: Option<&str>) -> bool {
    let Some(raw) = raw_backend.and_then(|s| opt_trimmed(Some(s))) else {
        return matches!(kind, StoreBackendKind::Sqlite);
    };
    let Ok(parsed) = StoreBackendKind::parse(&raw) else {
        return false;
    };
    short_backend_name(kind) == short_backend_name(&parsed)
}

fn is_socket_connectable(sock: &Path) -> bool {
    #[cfg(unix)]
    {
        sock.exists() && std::os::unix::net::UnixStream::connect(sock).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = sock;
        false
    }
}

struct OpenedSibling {
    opened: StoreOpenResult,
    hub: Arc<PublishHub>,
    watch_cancel: CancellationToken,
}

enum DriverCmd {
    Open {
        params: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
        hub: Arc<PublishHub>,
        reply: std_mpsc::SyncSender<Result<(StoreOpenResult, CancellationToken), ConnectError>>,
    },
    OpenSibling {
        store_id: String,
        filename: String,
        reply: std_mpsc::SyncSender<Result<Option<OpenedSibling>, String>>,
    },
    Close {
        store_id: String,
        reply: std_mpsc::SyncSender<Result<(), String>>,
    },
    EnsureTable {
        params: StoreEnsureTableParams,
        reply: std_mpsc::SyncSender<Result<(), String>>,
    },
    Read {
        store_id: String,
        params: Value,
        reply: std_mpsc::SyncSender<Result<Value, String>>,
    },
    TryReadTable {
        store_id: String,
        params: Value,
        reply: std_mpsc::SyncSender<Result<Value, String>>,
    },
    TableRevs {
        params: StoreTableRevsParams,
        reply: std_mpsc::SyncSender<Result<Option<BTreeMap<String, u64>>, String>>,
    },
    Commit {
        params: StoreCommitParams,
        reply: std_mpsc::SyncSender<Result<CommitResult, CommitError>>,
    },
    SimulateScratch {
        store_id: Option<String>,
        known_tables: Vec<TableSpec>,
        req: ScratchCommitRequest,
        reply: std_mpsc::SyncSender<Result<ScratchCommitResponse, RpcError>>,
    },
    FileAction {
        params: StoreFileActionParams,
        reply: std_mpsc::SyncSender<Result<StoreFileResult, String>>,
    },
    DropTable {
        params: StoreDropTableParams,
        reply: std_mpsc::SyncSender<Result<bool, String>>,
    },
    ReserveOp {
        params: StoreReserveOpParams,
        reply: std_mpsc::SyncSender<Result<OpReserveResult, CommitError>>,
    },
    RenewOp {
        params: StoreRenewOpParams,
        reply: std_mpsc::SyncSender<Result<OpStatusRecord, CommitError>>,
    },
    CompleteOp {
        params: StoreCompleteOpParams,
        reply: std_mpsc::SyncSender<Result<OpStatusRecord, CommitError>>,
    },
    FailOpUnknown {
        params: StoreFailOpUnknownParams,
        reply: std_mpsc::SyncSender<Result<Option<OpStatusRecord>, CommitError>>,
    },
    OpStatus {
        params: StoreOpStatusParams,
        reply: std_mpsc::SyncSender<Result<StoreOpStatusResult, CommitError>>,
    },
    PruneEvents {
        params: StorePruneEventsParams,
        reply: std_mpsc::SyncSender<Result<u64, String>>,
    },
    ActiveNodesPage {
        params: StoreActiveNodesPageParams,
        reply: std_mpsc::SyncSender<Result<Option<Vec<Node>>, String>>,
    },
    TaggedPage {
        params: StoreTaggedPageParams,
        reply: std_mpsc::SyncSender<Result<Option<TaggedPageResult>, String>>,
    },
    IncomingTree {
        params: StoreIncomingTreeParams,
        reply: std_mpsc::SyncSender<Result<Option<IncomingTreeResult>, String>>,
    },
    EventsPage {
        params: StoreEventsPageParams,
        reply: std_mpsc::SyncSender<Result<Option<EventsPageResult>, String>>,
    },
    Export {
        params: StoreExportParams,
        reply: std_mpsc::SyncSender<Result<StoreExportResult, String>>,
    },
    Shutdown,
}

struct DriverHandle {
    tx: mpsc::UnboundedSender<DriverCmd>,
    stop: CancellationToken,
    reconnect_stop: CancellationToken,
    reconnecting: Arc<AtomicUsize>,
    shutting_down: AtomicBool,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Runs a synchronous driver wait inside [`tokio::task::block_in_place`] when invoked on a
/// multi-thread Tokio runtime so saturated synchronous [`StoreBackend`] callers cannot starve
/// unrelated `tokio::spawn` tasks. On `current_thread` runtimes, `spawn_blocking` threads, and
/// plain OS threads, runs `f` directly without panicking.
pub(crate) fn block_in_place_if_multi_thread<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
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

fn recv_timeout_blocking<T>(
    rx: &std_mpsc::Receiver<T>,
    timeout: Duration,
) -> Result<T, std_mpsc::RecvTimeoutError> {
    match rx.try_recv() {
        Ok(v) => Ok(v),
        Err(std_mpsc::TryRecvError::Disconnected) => Err(std_mpsc::RecvTimeoutError::Disconnected),
        Err(std_mpsc::TryRecvError::Empty) => {
            block_in_place_if_multi_thread(|| rx.recv_timeout(timeout))
        }
    }
}

fn join_driver_thread(handle: std::thread::JoinHandle<()>) {
    if handle.thread().id() == std::thread::current().id() {
        return;
    }
    block_in_place_if_multi_thread(|| {
        let _ = handle.join();
    });
}

impl DriverHandle {
    fn cancel_reconnect(&self) {
        self.reconnect_stop.cancel();
    }

    fn is_reconnecting(&self) -> bool {
        self.reconnecting.load(Ordering::Acquire) > 0
            || self.reconnect_stop.is_cancelled()
            || self.stop.is_cancelled()
            || self.shutting_down.load(Ordering::Acquire)
    }

    fn is_reusable(&self) -> bool {
        !self.shutting_down.load(Ordering::Acquire)
            && !self.stop.is_cancelled()
            && !self.reconnect_stop.is_cancelled()
    }

    fn close_store_best_effort(&self, store_id: String) {
        if !self.shutting_down.load(Ordering::Acquire) {
            let (reply, rx) = std_mpsc::sync_channel(1);
            if self.tx.send(DriverCmd::Close { store_id, reply }).is_ok() {
                let _ = recv_timeout_blocking(&rx, Duration::from_secs(2));
            }
        }
    }

    fn shutdown(&self) {
        self.reconnect_stop.cancel();
        self.stop.cancel();
        if !self.shutting_down.swap(true, Ordering::AcqRel) {
            let _ = self.tx.send(DriverCmd::Shutdown);
        }
        let handle = self
            .join
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle {
            join_driver_thread(handle);
        }
    }
}

impl Drop for DriverHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ReconnectActiveGuard(Arc<AtomicUsize>);

impl ReconnectActiveGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for ReconnectActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Counts live un-cancelled [`UnixDriverLease`] handles sharing one pooled Unix [`DriverHandle`].
/// Cancelling a single lease stops reconnect waits for that lease (and any child leases forked via
/// `open_sibling`) immediately while keeping the underlying driver reconnectable for unrelated
/// peer leases until the last active lease cancels or drops.
struct SharedDriverLeases {
    driver: Weak<DriverHandle>,
    active: AtomicUsize,
}

impl SharedDriverLeases {
    fn new_with_lease(driver: &Arc<DriverHandle>) -> (Arc<Self>, UnixDriverLease) {
        let shared = Arc::new(Self {
            driver: Arc::downgrade(driver),
            active: AtomicUsize::new(1),
        });
        let lease = UnixDriverLease::new_root(Arc::clone(&shared));
        (shared, lease)
    }

    fn release_one(&self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Some(driver) = self.driver.upgrade() {
                driver.cancel_reconnect();
            }
        }
    }
}

/// Shared per-lease cancellation & refcount-release node. Kept behind `Arc` so parent leases can
/// hold `Weak<LeaseCancelNode>` pointers to child `open_sibling` leases and recursively release
/// idle descendants on explicit `cancel_reconnect()` without cancelling children on parent `Drop`.
struct LeaseCancelNode {
    shared: Arc<SharedDriverLeases>,
    released: AtomicBool,
    children: Mutex<Vec<Weak<LeaseCancelNode>>>,
}

impl LeaseCancelNode {
    fn new(shared: Arc<SharedDriverLeases>) -> Arc<Self> {
        Arc::new(Self {
            shared,
            released: AtomicBool::new(false),
            children: Mutex::new(Vec::new()),
        })
    }

    fn release_self_once(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            self.shared.release_one();
        }
    }

    /// Recursively releases `self` and all registered descendant `open_sibling` leases from
    /// `SharedDriverLeases::active` (each guarded by its own `released` `AtomicBool`).
    fn release_subtree(&self) {
        let mut stack: Vec<Weak<LeaseCancelNode>> = Vec::new();
        self.release_self_once();
        {
            let mut guard = self.children.lock().unwrap_or_else(|e| e.into_inner());
            stack.extend(std::mem::take(&mut *guard));
        }
        while let Some(weak) = stack.pop() {
            if let Some(child) = weak.upgrade() {
                child.release_self_once();
                let mut guard = child.children.lock().unwrap_or_else(|e| e.into_inner());
                stack.extend(std::mem::take(&mut *guard));
            }
        }
    }
}

struct UnixDriverLease {
    shared: Arc<SharedDriverLeases>,
    node: Arc<LeaseCancelNode>,
    /// Explicit cancellation token propagated unidirectionally to `open_sibling` children via
    /// [`CancellationToken::child_token`]. Intentionally NOT cancelled on [`Drop`] so dropping a
    /// parent without `cancel_reconnect()` leaves surviving sibling handles reconnectable.
    cancel: CancellationToken,
}

impl UnixDriverLease {
    fn new_root(shared: Arc<SharedDriverLeases>) -> Self {
        let node = LeaseCancelNode::new(Arc::clone(&shared));
        Self {
            shared,
            node,
            cancel: CancellationToken::new(),
        }
    }

    /// Atomically increments `active` only while at least one live lease remains, preventing a
    /// concurrent last-lease `Drop` (`1 -> 0` -> `driver.cancel_reconnect()`) from handing out a
    /// `reconnect_stop`-cancelled driver.
    fn try_increment_active(shared: &Arc<SharedDriverLeases>) -> bool {
        // Explicit CAS loop: `fetch_update` is deprecated in Rust 1.101 while
        // `try_update` is not yet stabilized in Rust 1.93.
        let mut cur = shared.active.load(Ordering::Acquire);
        loop {
            if cur == 0 {
                return false;
            }
            match shared.active.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(next) => cur = next,
            }
        }
    }

    fn try_acquire(shared: &Arc<SharedDriverLeases>) -> Option<Self> {
        Self::try_increment_active(shared).then(|| Self::new_root(Arc::clone(shared)))
    }

    /// Forks an independent peer lease sharing the same pooled driver (used by `open_another`).
    fn try_fork(&self) -> Option<Self> {
        if self.is_stopped() {
            return None;
        }
        Self::try_acquire(&self.shared)
    }

    /// Forks a child lease whose explicit cancellation follows `self.cancel_reconnect()`
    /// unidirectionally (used by `open_sibling`). Dropping `self` without `cancel_reconnect()`
    /// leaves the child active and reconnectable; cancelling the child never cancels `self`.
    fn try_fork_child(&self) -> Option<Self> {
        if self.is_stopped() {
            return None;
        }
        if !Self::try_increment_active(&self.shared) {
            return None;
        }
        let child = Self {
            shared: Arc::clone(&self.shared),
            node: LeaseCancelNode::new(Arc::clone(&self.shared)),
            cancel: self.cancel.child_token(),
        };
        {
            let mut guard = self.node.children.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|w| w.strong_count() > 0);
            guard.push(Arc::downgrade(&child.node));
        }
        // Re-check after registering in `self.node.children` so a concurrent
        // `self.cancel_reconnect()` that drained `children` before we pushed never leaves an
        // uncancelled/unreleased child lease.
        if self.cancel.is_cancelled() || self.node.released.load(Ordering::Acquire) {
            drop(child);
            return None;
        }
        Some(child)
    }

    fn is_stopped(&self) -> bool {
        if self.cancel.is_cancelled() {
            self.node.release_self_once();
            return true;
        }
        self.node.released.load(Ordering::Acquire)
    }

    fn cancel_reconnect(&self) {
        self.cancel.cancel();
        self.node.release_subtree();
    }
}

impl Drop for UnixDriverLease {
    fn drop(&mut self) {
        self.node.release_self_once();
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SharedUnixDriverKey {
    socket: PathBuf,
    auth_token: Option<String>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SharedUnixSessionKey {
    driver: SharedUnixDriverKey,
    target: String,
    scope: Option<String>,
    read_only: bool,
    poll_ms: Option<u64>,
    config_path: Option<String>,
    watch_filter: Option<WatchFilter>,
}

#[derive(Default)]
struct SharedUnixPool {
    drivers: BTreeMap<SharedUnixDriverKey, (Weak<DriverHandle>, Weak<SharedDriverLeases>)>,
    sessions: BTreeMap<SharedUnixSessionKey, (Weak<RpcStoreSession>, Weak<SharedDriverLeases>)>,
}

impl SharedUnixPool {
    fn gc(&mut self) {
        self.sessions.retain(|_, (sess, leases)| {
            sess.upgrade().is_some_and(|s| s.is_reusable()) && leases.strong_count() > 0
        });
        self.drivers.retain(|_, (drv, leases)| {
            drv.upgrade().is_some_and(|d| d.is_reusable()) && leases.strong_count() > 0
        });
    }
}

fn shared_unix_pool() -> &'static Mutex<SharedUnixPool> {
    static POOL: std::sync::OnceLock<Mutex<SharedUnixPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Mutex::new(SharedUnixPool::default()))
}

#[cfg(unix)]
fn normalize_unix_pool_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(unix)]
fn normalize_unix_target_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || (trimmed.contains("://") && !trimmed.starts_with("sqlite://")) {
        return trimmed.to_string();
    }
    let path_str = trimmed.strip_prefix("sqlite://").unwrap_or(trimmed);
    let p = Path::new(path_str);
    if let Ok(canon) = std::fs::canonicalize(p) {
        return canon.to_string_lossy().into_owned();
    }
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            return canon_parent.join(name).to_string_lossy().into_owned();
        }
    }
    path_str.to_string()
}

fn normalize_opt_watch_filter(
    watch_filter: Option<WatchFilter>,
) -> Result<Option<WatchFilter>, String> {
    match watch_filter {
        Some(raw) => {
            let norm = raw.normalized()?;
            Ok((!norm.is_empty()).then_some(norm))
        }
        None => Ok(None),
    }
}

#[cfg(unix)]
fn open_pooled_unix_checked(
    socket_path: &Path,
    open: StoreOpenParams,
    watch_filter: Option<WatchFilter>,
) -> Result<RpcStoreBackend, ConnectError> {
    let driver_key = SharedUnixDriverKey {
        socket: normalize_unix_pool_path(socket_path),
        auth_token: resolve_unix_client_auth_token(socket_path),
    };
    let watch_filter = normalize_opt_watch_filter(watch_filter).map_err(ConnectError::other)?;
    let session_key = SharedUnixSessionKey {
        driver: driver_key.clone(),
        target: normalize_unix_target_key(&open.target),
        scope: open.scope.clone(),
        read_only: open.read_only,
        poll_ms: open.poll_ms,
        config_path: open.config_path.as_deref().map(normalize_unix_target_key),
        watch_filter: watch_filter.clone(),
    };
    let existing_driver = {
        let mut pool = shared_unix_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.gc();
        if let Some((sess_w, leases_w)) = pool.sessions.get(&session_key) {
            if let (Some(session), Some(leases)) = (sess_w.upgrade(), leases_w.upgrade()) {
                if let Some(out) = RpcStoreBackend::try_from_pooled(session, &leases) {
                    return Ok(out);
                }
            }
        }
        pool.drivers.get(&driver_key).and_then(|(drv_w, leases_w)| {
            let drv = drv_w.upgrade()?;
            let leases = leases_w.upgrade()?;
            let lease = UnixDriverLease::try_acquire(&leases)?;
            drv.is_reusable().then_some((drv, leases, lease))
        })
    };

    if let Some((driver, leases, lease)) = existing_driver {
        let session = RpcStoreBackend::open_session_on_driver(driver, open, watch_filter)?;
        let mut pool = shared_unix_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.gc();
        if let Some((sess_w, leases_w)) = pool.sessions.get(&session_key) {
            if let (Some(winner), Some(winner_leases)) = (sess_w.upgrade(), leases_w.upgrade()) {
                if let Some(out) = RpcStoreBackend::try_from_pooled(winner, &winner_leases) {
                    drop(pool);
                    drop(session);
                    drop(lease);
                    return Ok(out);
                }
            }
        }
        pool.sessions.insert(
            session_key,
            (Arc::downgrade(&session), Arc::downgrade(&leases)),
        );
        return Ok(RpcStoreBackend {
            session,
            lease: Some(lease),
        });
    }

    let fresh = RpcStoreBackend::connect_unix_checked_filtered(socket_path, open, watch_filter)?;
    let session = fresh.session;
    let (leases, lease) = SharedDriverLeases::new_with_lease(&session.driver);
    let mut pool = shared_unix_pool().lock().unwrap_or_else(|e| e.into_inner());
    pool.gc();
    if let Some((sess_w, leases_w)) = pool.sessions.get(&session_key) {
        if let (Some(winner), Some(winner_leases)) = (sess_w.upgrade(), leases_w.upgrade()) {
            if let Some(out) = RpcStoreBackend::try_from_pooled(winner, &winner_leases) {
                drop(pool);
                drop(session);
                drop(lease);
                return Ok(out);
            }
        }
    }
    pool.drivers.insert(
        driver_key,
        (Arc::downgrade(&session.driver), Arc::downgrade(&leases)),
    );
    pool.sessions.insert(
        session_key,
        (Arc::downgrade(&session), Arc::downgrade(&leases)),
    );
    Ok(RpcStoreBackend {
        session,
        lease: Some(lease),
    })
}

fn is_read_only_sqlite_target(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return false;
    }
    let path_str = match parse_store_uri_scheme(t) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sqlite") => rest,
        Some(_) => return false,
        None => t,
    };
    matches!(
        classify_sqlite_path(Some(Path::new(path_str))),
        SqlitePathKind::ReadOnlyUri { .. }
    )
}

#[derive(Default)]
struct SiblingCache {
    live: HashMap<String, Arc<RpcStoreSession>>,
    absent: VecDeque<String>,
}

impl SiblingCache {
    fn is_absent(&self, name: &str) -> bool {
        self.absent.iter().any(|s| s == name)
    }

    fn mark_absent(&mut self, name: String) {
        if self.live.contains_key(&name) || self.is_absent(&name) {
            return;
        }
        while self.absent.len() >= crate::backend::MAX_SIBLING_STORES {
            self.absent.pop_front();
        }
        self.absent.push_back(name);
    }

    fn remove_absent(&mut self, name: &str) {
        if let Some(pos) = self.absent.iter().position(|s| s == name) {
            self.absent.remove(pos);
        }
    }
}

/// Read buffer size for RPC transport streams (reduces `read` syscalls on multi-MiB frames).
const RPC_READ_BUF_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct EnsuredTableCache {
    generation: u64,
    specs: HashMap<String, TableSpec>,
}

pub(crate) fn is_missing_table_err(err: &str) -> bool {
    let lc = err.to_ascii_lowercase();
    !lc.contains(crate::policy::PERMISSION_DENIED_PREFIX)
        && (lc.contains("no such table")
            || lc.contains("is not registered")
            || lc.contains("table not found")
            || (lc.contains("table") && lc.contains("does not exist") && !lc.contains("row '")))
}

struct RpcStoreSession {
    driver: Arc<DriverHandle>,
    store_id: String,
    backend_name: String,
    path: Option<PathBuf>,
    read_only: bool,
    mutable_tag_prefixes: Vec<String>,
    hub: Arc<PublishHub>,
    watch_cancel: CancellationToken,
    siblings: Mutex<SiblingCache>,
    ensured_tables: Mutex<EnsuredTableCache>,
}

impl RpcStoreSession {
    fn invalidate_ensured_table(&self, table: &str) {
        let mut cache = self.ensured_tables.lock().unwrap_or_else(|e| e.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.specs.remove(table);
    }

    fn invalidate_all_ensured_tables(&self) {
        let mut cache = self.ensured_tables.lock().unwrap_or_else(|e| e.into_inner());
        cache.generation = cache.generation.wrapping_add(1);
        cache.specs.clear();
    }

    fn is_reusable(&self) -> bool {
        self.driver.is_reusable() && !self.watch_cancel.is_cancelled()
    }

    fn should_cache_absent_sibling(&self) -> bool {
        if !self.read_only {
            return true;
        }
        match self.path.as_deref() {
            None => true,
            Some(p) => {
                let raw = p.to_string_lossy();
                parse_store_uri_scheme(&raw)
                    .is_some_and(|(scheme, _)| !scheme.eq_ignore_ascii_case("sqlite"))
            }
        }
    }
}

impl Drop for RpcStoreSession {
    fn drop(&mut self) {
        self.watch_cancel.cancel();
        if Arc::strong_count(&self.driver) > 1 {
            self.driver.close_store_best_effort(self.store_id.clone());
        }
    }
}

/// [`StoreBackend`] client talking to an out-of-process `store` `plugin.toml` server over
/// `core::rpc`.
pub struct RpcStoreBackend {
    session: Arc<RpcStoreSession>,
    lease: Option<UnixDriverLease>,
}

type PeerAuthEnv = (Vec<(String, String)>, Option<String>);

impl RpcStoreBackend {
    fn resolve_peer_auth_env(env: &[(&str, &str)]) -> Result<PeerAuthEnv, String> {
        // Resolve authentication without ever placing secrets on argv:
        // 1. Scoped `IMP_STORE_AUTH_TOKEN` from env (worker capability token).
        // 2. Explicit `IMP_STORE_ADMIN_TOKEN` from `env` slice or process env.
        // 3. Freshly generated per-peer 32-byte admin secret passed via `IMP_STORE_ADMIN_TOKEN`.
        let scoped_tok = env
            .iter()
            .find(|(k, _)| *k == STORE_AUTH_TOKEN_ENV)
            .map(|(_, v)| v.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var(STORE_AUTH_TOKEN_ENV)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let explicit_admin = env
            .iter()
            .find(|(k, _)| *k == STORE_ADMIN_TOKEN_ENV)
            .map(|(_, v)| v.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| read_admin_token_env().map(hex::encode));
        let (hello_token, injected_admin) = match (scoped_tok, explicit_admin) {
            (Some(tok), admin) => (Some(tok), admin),
            (None, Some(admin)) => (Some(admin.clone()), Some(admin)),
            (None, None) => {
                let fresh = hex::encode(generate_store_secret()?);
                (Some(fresh.clone()), Some(fresh))
            }
        };
        let mut owned_env: Vec<(String, String)> = env
            .iter()
            .filter(|(k, _)| *k != STORE_AUTH_TOKEN_ENV)
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        if let Some(admin) = injected_admin {
            if !owned_env.iter().any(|(k, _)| k == STORE_ADMIN_TOKEN_ENV) {
                owned_env.push((STORE_ADMIN_TOKEN_ENV.to_string(), admin));
            }
        }
        Ok((owned_env, hello_token))
    }

    /// Spawns an out-of-process `store` plugin binary over stdio NDJSON (`ChildProcessGroup` via
    /// `process_wrap`), performs `rpc/methods` + `plugin/hello` + `store/open`, and starts
    /// `store/watch` streaming into [`PublishHub`].
    pub fn connect_stdio(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        open: StoreOpenParams,
    ) -> Result<Self, String> {
        let (owned_env, hello_token) = Self::resolve_peer_auth_env(env)?;
        Self::connect_stdio_inner(program, args, owned_env, hello_token, open, None)
    }

    /// Spawns an out-of-process `store` plugin binary with an explicit `HelloParams.auth_token`
    /// (or `None` to connect without presenting a token).
    pub fn connect_stdio_with_token(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        auth_token: Option<String>,
        open: StoreOpenParams,
    ) -> Result<Self, String> {
        let owned_env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Self::connect_stdio_inner(program, args, owned_env, auth_token, open, None)
    }

    fn connect_stdio_filtered(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, String> {
        let (owned_env, hello_token) = Self::resolve_peer_auth_env(env)?;
        Self::connect_stdio_inner(program, args, owned_env, hello_token, open, watch_filter)
    }

    fn connect_stdio_inner(
        program: &Path,
        args: &[&str],
        env: Vec<(String, String)>,
        auth_token: Option<String>,
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, String> {
        let program = program.to_path_buf();
        let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let auth_fn: AuthTokenFn = Arc::new(move || auth_token.clone());
        let driver = spawn_driver(
            move |rt| {
                let _guard = rt.enter();
                let mut cmd = Command::new(&program);
                cmd.args(&args)
                    .env("IMP_DIE_WITH_PARENT", "1")
                    .env_remove(STORE_AUTH_TOKEN_ENV)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit());
                for (k, v) in &env {
                    cmd.env(k, v);
                }
                let mut group = ChildProcessGroup::spawn(cmd, true)
                    .map_err(|e| format!("spawn store plugin '{}': {e}", program.display()))?;
                let (stdin, stdout, _stderr) = group
                    .take_tokio_pipes()
                    .map_err(|e| format!("take store plugin pipes: {e}"))?;
                let stdin = stdin.ok_or_else(|| "missing store plugin stdin".to_string())?;
                let stdout = stdout.ok_or_else(|| "missing store plugin stdout".to_string())?;
                let peer = RpcPeer::spawn(
                    BufReader::with_capacity(RPC_READ_BUF_BYTES, stdout),
                    stdin,
                    RpcRegistry::new(),
                );
                Ok((peer, Some(group)))
            },
            auth_fn,
        )?;
        Self::open_on_driver(driver, open, watch_filter).map_err(String::from)
    }

    /// Connects to a running `impromptu-store --listen <socket_path>` server over a Unix domain
    /// socket with zero child process spawn, presenting `IMP_STORE_AUTH_TOKEN`,
    /// `IMP_STORE_ADMIN_TOKEN`, or the `0600 <socket_path>.token` sidecar in `plugin/hello`, and
    /// auto-reconnects if the peer daemon restarts.
    #[cfg(unix)]
    pub fn connect_unix(socket_path: &Path, open: StoreOpenParams) -> Result<Self, String> {
        Self::connect_unix_checked_filtered(socket_path, open, None).map_err(String::from)
    }

    #[cfg(unix)]
    fn connect_unix_checked_filtered(
        socket_path: &Path,
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, ConnectError> {
        let tok_sock = socket_path.to_path_buf();
        let auth_fn: AuthTokenFn = Arc::new(move || resolve_unix_client_auth_token(&tok_sock));
        Self::connect_unix_with_resolver(socket_path, auth_fn, open, watch_filter)
    }

    /// Connects to a running Unix-socket store server with an explicit `HelloParams.auth_token`
    /// (`None` connects unauthenticated without consulting env or `<socket_path>.token`).
    #[cfg(unix)]
    pub fn connect_unix_with_token(
        socket_path: &Path,
        auth_token: Option<String>,
        open: StoreOpenParams,
    ) -> Result<Self, String> {
        let auth_fn: AuthTokenFn = Arc::new(move || auth_token.clone());
        Self::connect_unix_with_resolver(socket_path, auth_fn, open, None).map_err(String::from)
    }

    #[cfg(unix)]
    fn connect_unix_with_resolver(
        socket_path: &Path,
        auth_fn: AuthTokenFn,
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, ConnectError> {
        let sock = socket_path.to_path_buf();
        let make_peer: ReconnectFn = Arc::new(move || {
            let s = sock.clone();
            Box::pin(async move {
                let stream = tokio::net::UnixStream::connect(&s).await.map_err(|e| {
                    let msg = format!("connect store socket '{}': {e}", s.display());
                    if is_transient_socket_error(&e) {
                        ConnectError::disconnected(msg)
                    } else {
                        ConnectError::other(msg)
                    }
                })?;
                let (r, w) = tokio::io::split(stream);
                Ok((
                    RpcPeer::spawn(
                        BufReader::with_capacity(RPC_READ_BUF_BYTES, r),
                        w,
                        RpcRegistry::new(),
                    ),
                    None,
                ))
            })
        });
        let init_fn = Arc::clone(&make_peer);
        let driver = spawn_driver_async(move || init_fn(), Some(make_peer), auth_fn)?;
        Self::open_on_driver(driver, open, watch_filter)
    }

    #[cfg(not(unix))]
    pub fn connect_unix(_socket_path: &Path, _open: StoreOpenParams) -> Result<Self, String> {
        Err("unix socket store client is only supported on unix platforms".into())
    }

    #[cfg(not(unix))]
    fn connect_unix_checked_filtered(
        _socket_path: &Path,
        _open: StoreOpenParams,
        _watch_filter: Option<WatchFilter>,
    ) -> Result<Self, ConnectError> {
        Err(ConnectError::other("unix socket store client is only supported on unix platforms"))
    }

    #[cfg(not(unix))]
    pub fn connect_unix_with_token(
        _socket_path: &Path,
        _auth_token: Option<String>,
        _open: StoreOpenParams,
    ) -> Result<Self, String> {
        Err("unix socket store client is only supported on unix platforms".into())
    }

    /// Connects in-process over a `tokio::io::duplex` pair to a caller-built [`RpcRegistry`].
    pub fn connect_in_process_registry<F>(
        build_registry: F,
        open: StoreOpenParams,
    ) -> Result<Self, String>
    where
        F: FnOnce(CancellationToken) -> Result<RpcRegistry, String> + Send + 'static,
    {
        Self::connect_in_process_registry_with_token(build_registry, None, open)
    }

    /// Connects in-process over a `tokio::io::duplex` pair presenting `auth_token` in
    /// `HelloParams.auth_token`.
    pub fn connect_in_process_registry_with_token<F>(
        build_registry: F,
        auth_token: Option<String>,
        open: StoreOpenParams,
    ) -> Result<Self, String>
    where
        F: FnOnce(CancellationToken) -> Result<RpcRegistry, String> + Send + 'static,
    {
        let auth_fn: AuthTokenFn = Arc::new(move || auth_token.clone());
        let driver = spawn_driver(
            move |_rt| {
                let (client_io, server_io) = tokio::io::duplex(256 * 1024);
                let (client_r, client_w) = tokio::io::split(client_io);
                let (server_r, server_w) = tokio::io::split(server_io);
                let shutdown = CancellationToken::new();
                let reg = build_registry(shutdown.clone())?;
                tokio::spawn(async move {
                    let _ = RpcPeer::serve(
                        BufReader::with_capacity(RPC_READ_BUF_BYTES, server_r),
                        server_w,
                        reg,
                        Some(shutdown),
                    )
                    .await;
                });
                Ok((
                    RpcPeer::spawn(
                        BufReader::with_capacity(RPC_READ_BUF_BYTES, client_r),
                        client_w,
                        RpcRegistry::new(),
                    ),
                    None,
                ))
            },
            auth_fn,
        )?;
        Self::open_on_driver(driver, open, None).map_err(String::from)
    }

    /// Connects in-process over a `tokio::io::duplex` pair to a registered [`BuiltinEntry`]
    /// store-backend factory, forwarding `env` (including a per-peer `IMP_STORE_ADMIN_TOKEN`
    /// when none is configured) via `InprocLaunch.spec.env` without mutating process `std::env`.
    pub fn connect_in_process_factory(
        entry: BuiltinEntry,
        spec: PluginSpec,
        env: &[(&str, &str)],
        open: StoreOpenParams,
    ) -> Result<Self, String> {
        Self::connect_in_process_factory_filtered(entry, spec, env, open, None)
    }

    fn connect_in_process_factory_filtered(
        entry: BuiltinEntry,
        spec: PluginSpec,
        env: &[(&str, &str)],
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, String> {
        let (owned_env, hello_token) = Self::resolve_peer_auth_env(env)?;
        Self::connect_in_process_factory_inner(
            entry,
            spec,
            owned_env,
            hello_token,
            open,
            watch_filter,
        )
    }

    fn connect_in_process_factory_inner(
        entry: BuiltinEntry,
        mut spec: PluginSpec,
        owned_env: Vec<(String, String)>,
        hello_token: Option<String>,
        open: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, String> {
        for (k, v) in owned_env {
            spec.env.insert(k, v);
        }
        if spec.host.config_path.is_none() {
            if let Some(cp) = spec
                .env
                .get("IMP_CONFIG_PATH")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                spec.host.config_path = Some(PathBuf::from(cp));
            }
        }
        let auth_fn: AuthTokenFn = Arc::new(move || hello_token.clone());
        let pname = entry.name.clone();
        let factory = entry.factory;
        let factory_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let factory_err_slot = Arc::clone(&factory_err);
        let take_factory_err = || factory_err.lock().ok().and_then(|mut g| g.take());
        let driver = spawn_driver(
            move |_rt| {
                const INPROC_DUPLEX_BUFFER_BYTES: usize = 256 * 1024;
                let (client_io, server_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
                let (client_r, client_w) = tokio::io::split(client_io);
                let (server_r, server_w) = tokio::io::split(server_io);
                let launch = InprocLaunch {
                    spec,
                    agent_id: "store-client".to_string(),
                };
                tokio::spawn(async move {
                    if let Err(e) = factory(launch, server_r, server_w).await {
                        let scrubbed = redact_uri_passwords_in_text(&e);
                        if !scrubbed.contains(DRIVERLESS_BACKEND_ERR_MARKER) {
                            eprintln!("[plugin:{pname}] {scrubbed}");
                        }
                        if let Ok(mut slot) = factory_err_slot.lock() {
                            *slot = Some(scrubbed);
                        }
                    }
                });
                Ok((
                    RpcPeer::spawn(
                        BufReader::with_capacity(RPC_READ_BUF_BYTES, client_r),
                        client_w,
                        RpcRegistry::new(),
                    ),
                    None,
                ))
            },
            auth_fn,
        )
        .map_err(|e| {
            let scrubbed = redact_uri_passwords_in_text(&e);
            match take_factory_err() {
                Some(fe) => format!("{fe} ({scrubbed})"),
                None => scrubbed,
            }
        })?;
        Self::open_on_driver(driver, open, watch_filter).map_err(|e| {
            let scrubbed = redact_uri_passwords_in_text(&String::from(e));
            match take_factory_err() {
                Some(fe) if !scrubbed.contains(&fe) => format!("{fe} ({scrubbed})"),
                _ => scrubbed,
            }
        })
    }

    /// Opens an additional `store_id` on the same underlying store plugin process (e.g. for
    /// multi-store UI mounts).
    pub fn open_another(&self, open: StoreOpenParams) -> Result<Self, String> {
        let lease = self.fork_lease()?;
        let session = Self::open_session_on_driver(self.session.driver.clone(), open, None)
            .map_err(String::from)?;
        Ok(Self { session, lease })
    }

    fn fork_lease(&self) -> Result<Option<UnixDriverLease>, String> {
        match &self.lease {
            None => Ok(None),
            Some(l) => l
                .try_fork()
                .map(Some)
                .ok_or_else(|| "store rpc driver closed".to_string()),
        }
    }

    fn fork_sibling_lease(&self) -> Result<Option<UnixDriverLease>, String> {
        match &self.lease {
            None => Ok(None),
            Some(l) => l
                .try_fork_child()
                .map(Some)
                .ok_or_else(|| "store rpc driver closed".to_string()),
        }
    }

    pub fn store_id(&self) -> &str {
        &self.session.store_id
    }

    pub fn backend_name(&self) -> &str {
        &self.session.backend_name
    }

    fn try_from_pooled(
        session: Arc<RpcStoreSession>,
        leases: &Arc<SharedDriverLeases>,
    ) -> Option<Self> {
        let lease = UnixDriverLease::try_acquire(leases)?;
        session.is_reusable().then_some(Self {
            session,
            lease: Some(lease),
        })
    }

    fn open_session_on_driver(
        driver: Arc<DriverHandle>,
        params: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Arc<RpcStoreSession>, ConnectError> {
        let watch_filter =
            normalize_opt_watch_filter(watch_filter).map_err(ConnectError::other)?;
        let requested_ro = params.read_only || is_read_only_sqlite_target(&params.target);
        let hub = Arc::new(PublishHub::default());
        let (reply, rx) = std_mpsc::sync_channel(1);
        driver
            .tx
            .send(DriverCmd::Open {
                params,
                watch_filter,
                hub: hub.clone(),
                reply,
            })
            .map_err(|_| ConnectError::disconnected("store rpc driver closed"))?;
        let (opened, watch_cancel) = recv_blocking(&rx)
            .map_err(|_| ConnectError::disconnected("store rpc driver dropped open reply"))??;
        let read_only =
            requested_ro || opened.path.as_deref().is_some_and(is_read_only_sqlite_target);
        Ok(Arc::new(RpcStoreSession {
            driver,
            store_id: opened.store_id,
            backend_name: opened.backend,
            path: opened.path.map(PathBuf::from),
            read_only,
            mutable_tag_prefixes: opened.mutable_tag_prefixes,
            hub,
            watch_cancel,
            siblings: Mutex::new(SiblingCache::default()),
            ensured_tables: Mutex::new(EnsuredTableCache::default()),
        }))
    }

    fn open_on_driver(
        driver: Arc<DriverHandle>,
        params: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<Self, ConnectError> {
        Ok(Self {
            session: Self::open_session_on_driver(driver, params, watch_filter)?,
            lease: None,
        })
    }

    fn recv_reply<T>(&self, rx: std_mpsc::Receiver<T>) -> Result<T, String> {
        let Some(ref lease) = self.lease else {
            return recv_blocking(&rx)
                .map_err(|_| "store rpc driver dropped reply".to_string());
        };
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(std_mpsc::TryRecvError::Disconnected) => {
                return Err("store rpc driver dropped reply".into());
            }
            Err(std_mpsc::TryRecvError::Empty) => {}
        }
        block_in_place_if_multi_thread(|| loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(v) => return Ok(v),
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    if lease.is_stopped() && self.session.driver.is_reconnecting() {
                        return Err("store driver shutting down".into());
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("store rpc driver dropped reply".into());
                }
            }
        })
    }

    fn simulate_scratch_rpc(
        &self,
        store_id: Option<String>,
        known_tables: Vec<TableSpec>,
        req: ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, RpcError> {
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session
            .driver
            .tx
            .send(DriverCmd::SimulateScratch {
                store_id,
                known_tables,
                req,
                reply: tx,
            })
            .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "store rpc driver closed"))?;
        self.recv_reply(rx)
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
    }

    fn roundtrip<T>(
        &self,
        build: impl FnOnce(std_mpsc::SyncSender<Result<T, String>>) -> DriverCmd,
    ) -> Result<T, String> {
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(build(tx))
            .map_err(|_| "store rpc driver closed".to_string())?;
        self.recv_reply(rx)?
    }

    fn raw_read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let store_id = self.session.store_id.clone();
        let params = serde_json::to_value(StoreReadParams {
            store_id: store_id.clone(),
            req,
        })
        .map_err(|e| format!("encode {METHOD_STORE_READ} params: {e}"))?;
        let raw = match self.roundtrip(|reply| DriverCmd::Read { store_id, params, reply }) {
            Ok(v) => v,
            Err(err) => {
                if is_missing_table_err(&err) {
                    self.session.invalidate_all_ensured_tables();
                }
                return Err(err);
            }
        };
        serde_json::from_value(raw)
            .map_err(|e| format!("decode {METHOD_STORE_READ} result: {e}"))
    }

    fn try_events_page_rpc(&self, req: &EventsPageQuery) -> Result<Option<EventsPageResult>, String> {
        let params = StoreEventsPageParams {
            store_id: self.session.store_id.clone(),
            req: req.clone(),
        };
        self.roundtrip(|reply| DriverCmd::EventsPage { params, reply })
    }

    fn is_chunk_cancelled(&self) -> bool {
        self.lease.as_ref().is_some_and(UnixDriverLease::is_stopped)
            || self.session.driver.stop.is_cancelled()
    }

    fn raw_events_page_fallback(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        req.validate()?;
        if req.is_empty_range() {
            return Ok(EventsPageResult::default());
        }
        let cap = req.clamped_limit();
        let read_req = if req.is_plain_events_since() {
            StoreRead::EventsSince { since_seq: req.since_seq, limit: Some(cap) }
        } else {
            StoreRead::EventsQuery { query: req.to_event_query_with_limit(cap) }
        };
        match self.raw_read(read_req)? {
            StoreReadResult::Events(evs) => events_page_result_from_raw(req, evs, cap),
            other => Err(format!("unexpected Events result: {other:?}")),
        }
    }

    fn read_events_via_pages(
        &self,
        mut cur: EventsPageQuery,
        fallback: StoreRead,
    ) -> Result<StoreReadResult, String> {
        let cap = cur.clamped_limit();
        let mut out = Vec::new();
        let mut first_chunk = true;
        loop {
            match self.try_events_page_rpc(&cur)? {
                None => {
                    let legacy_req = if first_chunk {
                        fallback
                    } else if cur.is_plain_events_since() {
                        StoreRead::EventsSince { since_seq: cur.since_seq, limit: cur.limit }
                    } else {
                        StoreRead::EventsQuery {
                            query: cur.to_event_query_with_limit(cur.clamped_limit()),
                        }
                    };
                    let StoreReadResult::Events(evs) = self.raw_read(legacy_req)? else {
                        return Err("unexpected Events result from store/read fallback".into());
                    };
                    out.extend(evs);
                    if out.len() > cap {
                        out.truncate(cap);
                    }
                    return Ok(StoreReadResult::Events(out));
                }
                Some(page) => {
                    first_chunk = false;
                    out.extend(page.events);
                    if !page.has_more || out.len() >= cap {
                        if out.len() > cap {
                            out.truncate(cap);
                        }
                        return Ok(StoreReadResult::Events(out));
                    }
                    advance_events_page_cursor(&mut cur, page.next_seq, cap - out.len())?;
                    if self.is_chunk_cancelled() {
                        return Err("store driver shutting down".into());
                    }
                }
            }
        }
    }
}

pub(crate) fn wrap_rpc_store(be: RpcStoreBackend) -> Store {
    let prefixes: Vec<String> = be
        .session
        .mutable_tag_prefixes
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let store = Store::from_backend(Arc::new(be));
    if prefixes.is_empty() {
        return store;
    }
    let mut pw = store.protected_writes().clone();
    pw.mutable_tag_prefixes = prefixes;
    store.with_protected_writes(pw)
}

/// [`StoreOpener`] that spawns and multiplexes out-of-process `store` (`impromptu-store`) and
/// external store plugins (`[store].backend`) via `core::rpc` (`open_another`).
///
/// By default, default-auth Unix-socket opens in the same process also share one underlying
/// UDS connection and watch stream per `(socket_path, auth_token, open_params)` so multi-plugin
/// hosts don't open `N` redundant sockets to `impromptu-store --listen`. Callers that need a
/// dedicated socket to avoid head-of-line blocking (e.g. heavy background telemetry scans) opt
/// out via [`Self::with_isolated_driver`].
#[derive(Debug, Default)]
pub struct RpcStoreOpener {
    cfg: CoreStoreSection,
    cfg_path: Option<PathBuf>,
    store_bin: Option<PathBuf>,
    store_socket: Option<PathBuf>,
    store_plugin_roots: Vec<PathBuf>,
    plugin_bins: BTreeMap<String, PathBuf>,
    drivers: Mutex<BTreeMap<String, Weak<DriverHandle>>>,
    isolated_driver: bool,
    watch_filter: Option<WatchFilter>,
}

impl RpcStoreOpener {
    pub fn from_core_config(cfg: CoreStoreSection) -> Self {
        Self {
            cfg,
            ..Default::default()
        }
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let cfg = CoreStoreSection::load_from_path(cfg_path)?;
        Ok(Self {
            cfg,
            cfg_path: cfg_path.map(Path::to_path_buf),
            ..Default::default()
        })
    }

    pub fn with_config_path(mut self, cfg_path: Option<&Path>) -> Self {
        self.cfg_path = cfg_path.map(Path::to_path_buf);
        self
    }

    pub fn with_store_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.store_bin = Some(bin.into());
        self
    }

    pub fn with_store_socket(mut self, socket_path: impl Into<PathBuf>) -> Self {
        self.store_socket = Some(socket_path.into());
        self
    }

    pub fn with_store_plugin_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.store_plugin_roots = roots;
        self
    }

    pub fn with_optional_store_socket(mut self, socket_path: Option<&Path>) -> Self {
        self.store_socket = socket_path.map(Path::to_path_buf);
        self
    }

    /// Forces this opener to establish a dedicated UDS driver connection instead of joining the
    /// process-wide shared Unix-socket pool (e.g. to isolate heavy background reads).
    pub fn with_isolated_driver(mut self) -> Self {
        self.isolated_driver = true;
        self
    }

    /// Applies a server-side [`WatchFilter`] to `store/watch` streams opened by this opener so
    /// excluded commits (e.g. `agent:*` heartbeats) never serialize across UDS. Pooled Unix
    /// sessions key by canonicalized filter so unfiltered peers on the same socket stay unaffected.
    pub fn with_watch_filter(mut self, filter: WatchFilter) -> Self {
        self.watch_filter = Some(filter);
        self
    }

    fn effective_store_socket(&self) -> Option<PathBuf> {
        self.store_socket.clone().or_else(|| {
            std::env::var(STORE_SOCKET_ENV)
                .ok()
                .and_then(|v| opt_trimmed(Some(&v)))
                .map(PathBuf::from)
        })
    }

    pub fn with_plugin_bin(mut self, plugin: impl Into<String>, bin: impl Into<PathBuf>) -> Self {
        let key = plugin.into().trim().to_ascii_lowercase();
        let short = key
            .strip_suffix("_store")
            .or_else(|| key.strip_suffix("-store"))
            .unwrap_or(&key)
            .to_string();
        let path = bin.into();
        self.plugin_bins.insert(short.clone(), path.clone());
        self.plugin_bins.insert(key, path);
        self
    }

    fn explicit_or_env_bin(&self, kind: &StoreBackendKind) -> Option<PathBuf> {
        let pname = kind.plugin_name()?;
        let short = pname
            .strip_suffix("_store")
            .or_else(|| pname.strip_suffix("-store"))
            .unwrap_or(pname);
        let explicit = match kind {
            StoreBackendKind::Sqlite => self.store_bin.as_deref(),
            StoreBackendKind::Plugin(_) => self
                .plugin_bins
                .get(pname)
                .or_else(|| self.plugin_bins.get(short))
                .map(PathBuf::as_path),
            StoreBackendKind::Memory => None,
        };
        if let Some(p) = explicit {
            return Some(p.to_path_buf());
        }
        let mut env_keys = Vec::new();
        match kind {
            StoreBackendKind::Sqlite => env_keys.push(STORE_BIN_ENV.to_string()),
            StoreBackendKind::Plugin(_) => {
                let up = short.to_ascii_uppercase().replace('-', "_");
                env_keys.push(format!("IMP_{up}_STORE_BIN"));
                env_keys.push(format!("IMP_{up}_BIN"));
            }
            StoreBackendKind::Memory => {}
        }
        for key in &env_keys {
            if let Some(p) = std::env::var(key)
                .ok()
                .and_then(|v| opt_trimmed(Some(&v)))
                .and_then(|v| resolve_path(&v))
            {
                return Some(p);
            }
        }
        None
    }

    fn config_policy_cmd_override(&self, kind: &StoreBackendKind) -> Option<Vec<String>> {
        let cp = self.cfg_path.as_deref().filter(|p| p.exists())?;
        let pname = kind.plugin_name()?;
        let short = pname
            .strip_suffix("_store")
            .or_else(|| pname.strip_suffix("-store"))
            .unwrap_or(pname);
        let full = format!("{short}_store");
        for cand in [pname, short, full.as_str()] {
            if let Ok(pol) = policy_for_plugin(Some(cp), cand) {
                if let Some(cmd) = pol.cmd {
                    let v = cmd.into_vec();
                    if !v.is_empty() {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    fn config_plugin_spec(&self, kind: &StoreBackendKind) -> Option<PluginSpec> {
        let cp = self.cfg_path.as_deref().filter(|p| p.exists())?;
        let pname = kind.plugin_name()?;
        let short = pname
            .strip_suffix("_store")
            .or_else(|| pname.strip_suffix("-store"))
            .unwrap_or(pname);
        let specs = load_plugins_from_config(Some(cp)).ok()?;
        let is_sqlite = matches!(kind, StoreBackendKind::Sqlite);
        specs
            .iter()
            .find(|s| {
                !s.cmd.is_empty()
                    && (s.name == pname || s.name == short || s.name == format!("{short}_store"))
            })
            .or_else(|| {
                is_sqlite.then(|| {
                    specs
                        .iter()
                        .find(|s| !s.cmd.is_empty() && s.contracts.contains_key("store"))
                })?
            })
            .cloned()
    }

    /// Returns `true` when the caller, environment, or config explicitly overrides `kind` to a
    /// non-default external command.
    pub(crate) fn has_explicit_plugin_cmd(&self, kind: &StoreBackendKind) -> bool {
        if self.explicit_or_env_bin(kind).is_some()
            || self.config_policy_cmd_override(kind).is_some()
        {
            return true;
        }
        if let Some(spec) = self.config_plugin_spec(kind) {
            if spec.cmd_overridden {
                return true;
            }
            if let Some(bin_name) = kind.binary_name() {
                let prog = spec.cmd.first().map(String::as_str).unwrap_or("");
                if prog != bin_name || spec.cmd.len() > 1 {
                    return true;
                }
            }
        }
        false
    }

    /// Resolves a registered in-process [`BuiltinEntry`] for `kind` unless overridden to an
    /// external binary via builder, env, or config.
    pub(crate) fn resolve_inproc_builtin(
        &self,
        kind: &StoreBackendKind,
    ) -> Option<(BuiltinEntry, PluginSpec)> {
        let pname = kind.plugin_name()?;
        let bin_name = kind.binary_name()?;
        if self.explicit_or_env_bin(kind).is_some()
            || self.config_policy_cmd_override(kind).is_some()
        {
            return None;
        }
        if let Some(spec) = self.config_plugin_spec(kind) {
            let entry = lookup_builtin_for_spec(&spec)?;
            return Some((entry, spec));
        }
        let short = pname
            .strip_suffix("_store")
            .or_else(|| pname.strip_suffix("-store"))
            .unwrap_or(pname);
        let entry = lookup_builtin_plugin(pname)
            .or_else(|| lookup_builtin_plugin(short))
            .or_else(|| lookup_builtin_plugin(&format!("{short}_store")))?;
        let spec = PluginSpec {
            name: entry.name.clone(),
            cmd: vec![bin_name],
            ..Default::default()
        };
        Some((entry, spec))
    }

    pub fn resolve_plugin_cmd(&self, kind: &StoreBackendKind) -> Option<(PathBuf, Vec<String>)> {
        let bin_name = kind.binary_name()?;
        if let Some(p) = self.explicit_or_env_bin(kind) {
            return Some((p, Vec::new()));
        }
        if let Some(override_cmd) = self.config_policy_cmd_override(kind) {
            let prog = &override_cmd[0];
            let args = override_cmd[1..].to_vec();
            let resolved = if Path::new(prog).is_absolute()
                || prog.contains('/')
                || prog.contains('\\')
            {
                resolve_path(prog).unwrap_or_else(|| PathBuf::from(prog))
            } else {
                resolve_bare_plugin_exe(prog).unwrap_or_else(|| PathBuf::from(prog))
            };
            return Some((resolved, args));
        }
        if let Some(spec) = self.config_plugin_spec(kind) {
            let prog = &spec.cmd[0];
            let args = spec.cmd[1..].to_vec();
            let resolved = if Path::new(prog).is_absolute() {
                PathBuf::from(prog)
            } else if prog.contains('/') || prog.contains('\\') {
                spec.root_dir.join(prog)
            } else {
                resolve_bare_store_exe(prog, matches!(kind, StoreBackendKind::Plugin(_)))
            };
            return Some((resolved, args));
        }
        if matches!(kind, StoreBackendKind::Sqlite) {
            if let Some(cmd) = crate::daemon::registered_store_daemon_command() {
                return Some(cmd);
            }
        }
        let cargo_key = format!("CARGO_BIN_EXE_{bin_name}");
        if let Some(p) = std::env::var_os(&cargo_key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            return Some((p, Vec::new()));
        }
        Some((
            resolve_bare_store_exe(&bin_name, matches!(kind, StoreBackendKind::Plugin(_))),
            Vec::new(),
        ))
    }

    pub fn open_with_params(
        &self,
        target: &StoreTarget,
        scope: Option<&str>,
        poll_ms: Option<u64>,
    ) -> Result<Store, String> {
        let (kind, open_params) = match target {
            StoreTarget::Memory => (
                StoreBackendKind::Sqlite,
                StoreOpenParams {
                    target: "memory".into(),
                    ..Default::default()
                },
            ),
            StoreTarget::Sqlite(p) if is_noop_target(&p.to_string_lossy()) => {
                return Ok(Store::noop());
            }
            StoreTarget::Sqlite(p) => (
                StoreBackendKind::Sqlite,
                StoreOpenParams {
                    target: p.to_string_lossy().into_owned(),
                    ..Default::default()
                },
            ),
            StoreTarget::Uri(u) => {
                let (scheme, _) = parse_store_uri_scheme(u).ok_or_else(|| {
                    format!("unsupported store URI target '{}'", redact_store_uri(u))
                })?;
                let scheme_low = scheme.to_ascii_lowercase();
                if scheme_low == "memory" {
                    (
                        StoreBackendKind::Sqlite,
                        StoreOpenParams {
                            target: "memory".into(),
                            ..Default::default()
                        },
                    )
                } else if scheme_low == "noop" {
                    return Ok(Store::noop());
                } else {
                    let canonical_scheme = match StoreBackendKind::parse(&scheme_low) {
                        Ok(StoreBackendKind::Plugin(s)) => s,
                        _ => scheme_low.clone(),
                    };
                    let kind = match self.cfg.resolve_backend() {
                        Ok(StoreBackendKind::Plugin(pname)) => {
                            let p_scheme = pname
                                .strip_suffix("_store")
                                .or_else(|| pname.strip_suffix("-store"))
                                .unwrap_or(&pname)
                                .to_ascii_lowercase();
                            if p_scheme == canonical_scheme {
                                StoreBackendKind::Plugin(pname)
                            } else {
                                StoreBackendKind::Plugin(canonical_scheme.clone())
                            }
                        }
                        _ => StoreBackendKind::Plugin(canonical_scheme.clone()),
                    };
                    let sec = self.cfg.plugin_section(&canonical_scheme);
                    let eff_scope = scope.and_then(|s| opt_trimmed(Some(s))).or_else(|| {
                        if uri_has_query_key(u, "scope") {
                            return None;
                        }
                        let up = canonical_scheme.to_ascii_uppercase().replace('-', "_");
                        std::env::var(format!("IMP_{up}_SCOPE"))
                            .ok()
                            .and_then(|v| opt_trimmed(Some(&v)))
                            .or_else(|| {
                                std::env::var(STORE_BACKEND_ENV_SCOPE)
                                    .ok()
                                    .and_then(|v| opt_trimmed(Some(&v)))
                            })
                            .or_else(|| sec.as_ref().and_then(|s| opt_trimmed(s.scope.as_deref())))
                    });
                    let eff_poll = poll_ms.or_else(|| {
                        (!uri_has_query_key(u, "poll_ms"))
                            .then(|| sec.as_ref().and_then(|s| s.poll_ms))
                            .flatten()
                    });
                    (
                        kind,
                        StoreOpenParams {
                            target: u.clone(),
                            scope: eff_scope,
                            poll_ms: eff_poll,
                            ..Default::default()
                        },
                    )
                }
            }
        };
        let watch_filter = normalize_opt_watch_filter(self.watch_filter.clone())?;
        let is_sqlite = matches!(kind, StoreBackendKind::Sqlite);
        let env_sock = std::env::var(STORE_SOCKET_ENV)
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from);
        let env_sock_backend = std::env::var(STORE_SOCKET_BACKEND_ENV)
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)));
        let explicit_sock = match self.store_socket.clone() {
            Some(sock) => {
                let is_env_sock = env_sock.as_deref() == Some(sock.as_path());
                let matches = if is_env_sock {
                    socket_backend_matches(&kind, env_sock_backend.as_deref())
                } else {
                    is_sqlite || socket_backend_matches(&kind, env_sock_backend.as_deref())
                };
                matches.then_some(sock)
            }
            None => self
                .effective_store_socket()
                .filter(|_| socket_backend_matches(&kind, env_sock_backend.as_deref())),
        };
        let discovered_sock = if is_sqlite && explicit_sock.is_none() {
            match target {
                StoreTarget::Sqlite(p) => active_shared_socket_for_db(p),
                _ => None,
            }
        } else {
            None
        };
        #[cfg(unix)]
        if !self.isolated_driver {
            if let Some(sock) = explicit_sock {
                // Explicitly configured `IMP_STORE_SOCKET` / `with_store_socket` is always strict.
                let be = open_pooled_unix_checked(&sock, open_params, watch_filter)
                    .map_err(String::from)?;
                return Ok(wrap_rpc_store(be));
            }
            if let Some(sock) = discovered_sock {
                // Retry once if a replacement listener is accepting; fall back to local only on
                // transport disconnect so auth/protocol errors remain fail-closed.
                match open_pooled_unix_checked(&sock, open_params.clone(), watch_filter.clone()) {
                    Ok(be) => return Ok(wrap_rpc_store(be)),
                    Err(e) if !e.disconnected => return Err(e.message),
                    Err(_) if is_socket_connectable(&sock) => {
                        match open_pooled_unix_checked(
                            &sock,
                            open_params.clone(),
                            watch_filter.clone(),
                        ) {
                            Ok(be) => return Ok(wrap_rpc_store(be)),
                            Err(e2) if !e2.disconnected => return Err(e2.message),
                            Err(_) => {}
                        }
                    }
                    Err(_) => {}
                }
                let mut guard = self
                    .drivers
                    .lock()
                    .map_err(|_| "store opener mutex poisoned".to_string())?;
                let local_key = kind.plugin_name().unwrap_or("store").to_string();
                if let Some(driver) = guard.get(&local_key).and_then(Weak::upgrade) {
                    let be = RpcStoreBackend::open_on_driver(driver, open_params, watch_filter)?;
                    return Ok(wrap_rpc_store(be));
                }
                let be = self.open_local_backend(&kind, open_params, watch_filter)?;
                guard.insert(local_key, Arc::downgrade(&be.session.driver));
                return Ok(wrap_rpc_store(be));
            }
        }
        let mut guard = self
            .drivers
            .lock()
            .map_err(|_| "store opener mutex poisoned".to_string())?;
        if let Some(sock) = explicit_sock {
            // Explicitly configured `IMP_STORE_SOCKET` / `with_store_socket` is always strict.
            let unix_key = format!("unix:{}", sock.display());
            if let Some(driver) = guard.get(&unix_key).and_then(Weak::upgrade) {
                let be = RpcStoreBackend::open_on_driver(driver, open_params, watch_filter)?;
                return Ok(wrap_rpc_store(be));
            }
            let be = RpcStoreBackend::connect_unix_checked_filtered(
                &sock,
                open_params,
                watch_filter,
            )
            .map_err(String::from)?;
            guard.insert(unix_key, Arc::downgrade(&be.session.driver));
            return Ok(wrap_rpc_store(be));
        }
        if let Some(sock) = discovered_sock {
            // Auto-discovered shared sockets can vanish between the `active_shared_socket_for_db`
            // probe and `rpc/methods`/`plugin/hello`/`store/open` (e.g. when a peer UI/daemon is
            // killed). Retry once if a replacement listener is accepting; fall back to a local
            // backend only on transport disconnect, keeping auth/protocol errors fail-closed.
            let unix_key = format!("unix:{}", sock.display());
            if let Some(driver) = guard.get(&unix_key).and_then(Weak::upgrade) {
                match RpcStoreBackend::open_on_driver(
                    driver,
                    open_params.clone(),
                    watch_filter.clone(),
                ) {
                    Ok(be) => return Ok(wrap_rpc_store(be)),
                    Err(e) if !e.disconnected => return Err(e.message),
                    Err(_) => {
                        guard.remove(&unix_key);
                    }
                }
            }
            match RpcStoreBackend::connect_unix_checked_filtered(
                &sock,
                open_params.clone(),
                watch_filter.clone(),
            ) {
                Ok(be) => {
                    guard.insert(unix_key, Arc::downgrade(&be.session.driver));
                    return Ok(wrap_rpc_store(be));
                }
                Err(e) if !e.disconnected => return Err(e.message),
                Err(_) if is_socket_connectable(&sock) => {
                    match RpcStoreBackend::connect_unix_checked_filtered(
                        &sock,
                        open_params.clone(),
                        watch_filter.clone(),
                    ) {
                        Ok(be) => {
                            guard.insert(unix_key, Arc::downgrade(&be.session.driver));
                            return Ok(wrap_rpc_store(be));
                        }
                        Err(e2) if !e2.disconnected => return Err(e2.message),
                        Err(_) => {}
                    }
                }
                Err(_) => {}
            }
        }
        let local_key = kind.plugin_name().unwrap_or("store").to_string();
        if let Some(driver) = guard.get(&local_key).and_then(Weak::upgrade) {
            let be = RpcStoreBackend::open_on_driver(driver, open_params, watch_filter)?;
            return Ok(wrap_rpc_store(be));
        }
        let be = self.open_local_backend(&kind, open_params, watch_filter)?;
        guard.insert(local_key, Arc::downgrade(&be.session.driver));
        Ok(wrap_rpc_store(be))
    }

    fn open_local_backend(
        &self,
        kind: &StoreBackendKind,
        open_params: StoreOpenParams,
        watch_filter: Option<WatchFilter>,
    ) -> Result<RpcStoreBackend, String> {
        let mut child_env: Vec<(String, String)> = Vec::new();
        if let Some(cp) = self.cfg_path.as_deref().filter(|p| p.is_file()) {
            child_env.push(("IMP_CONFIG_PATH".to_string(), cp.to_string_lossy().into_owned()));
        }
        if !self.store_plugin_roots.is_empty() {
            if let Ok(joined) = std::env::join_paths(&self.store_plugin_roots) {
                child_env.push((
                    impromptu_core::state::STORE_PLUGIN_ROOTS_ENV.to_string(),
                    joined.to_string_lossy().into_owned(),
                ));
            }
        }
        if let Some((entry, spec)) = self.resolve_inproc_builtin(kind) {
            if let StoreBackendKind::Plugin(pname) = kind {
                let short = pname
                    .strip_suffix("_store")
                    .or_else(|| pname.strip_suffix("-store"))
                    .unwrap_or(pname);
                let up = short.to_ascii_uppercase().replace('-', "_");
                for suffix in [
                    "URL",
                    "URL_FILE",
                    "PASSWORD_FILE",
                    "ALLOW_INSECURE_TLS",
                    "DATABASE",
                    "TARGET",
                    "DIRECT_URL",
                    "SCOPE",
                    "SCHEMA",
                ] {
                    let key = format!("IMP_{up}_{suffix}");
                    if !spec.env.contains_key(&key) && !child_env.iter().any(|(k, _)| k == &key) {
                        if let Some(val) = std::env::var(&key)
                            .ok()
                            .and_then(|v| opt_trimmed(Some(&v)))
                        {
                            child_env.push((key, val));
                        }
                    }
                }
                let shared_url = crate::adapter::resolve_store_url_from_env_lookup(|k| {
                    std::env::var(k).ok()
                })?;
                let shared_url_matches_kind = shared_url.as_ref().is_some_and(|u| {
                    crate::adapter::parse_store_uri_scheme(u.as_str())
                        .and_then(|(scheme, _)| {
                            crate::adapter::backend_kind_for_scheme(scheme).ok()
                        })
                        .is_some_and(|bk| match bk {
                            StoreBackendKind::Plugin(ref p) => p
                                .strip_suffix("_store")
                                .or_else(|| p.strip_suffix("-store"))
                                .unwrap_or(p)
                                .eq_ignore_ascii_case(short),
                            _ => false,
                        })
                });
                let pw_file_key = format!("IMP_{up}_PASSWORD_FILE");
                if (shared_url.is_none() || shared_url_matches_kind)
                    && !spec.env.contains_key(&pw_file_key)
                    && !child_env.iter().any(|(k, _)| k == &pw_file_key)
                {
                    if let Some(val) = std::env::var(crate::adapter::STORE_ENV_PASSWORD_FILE)
                        .ok()
                        .and_then(|v| opt_trimmed(Some(&v)))
                    {
                        child_env.push((pw_file_key, val));
                    }
                }
                if shared_url_matches_kind
                    && !spec.env.contains_key(STORE_BACKEND_ENV_TARGET)
                    && !child_env.iter().any(|(k, _)| k == STORE_BACKEND_ENV_TARGET)
                {
                    if let Some(resolved) = shared_url {
                        child_env.push((
                            STORE_BACKEND_ENV_TARGET.to_string(),
                            resolved.as_str().to_string(),
                        ));
                    }
                }
                // Forward only the explicitly named `[store.<backend>].password_env` variable when
                // it is a valid POSIX identifier so in-process plugins stay least-privilege.
                if let Some(pw_var) = self
                    .cfg
                    .plugin_section(short)
                    .or_else(|| {
                        self.cfg_path
                            .as_deref()
                            .filter(|p| p.is_file())
                            .and_then(|p| CoreStoreSection::load_from_path(Some(p)).ok())
                            .and_then(|c| c.plugin_section(short))
                    })
                    .and_then(|sec| sec.extra.get("password_env").and_then(Value::as_str).map(str::trim).map(str::to_string))
                    .filter(|v| {
                        let b = v.as_bytes();
                        !b.is_empty()
                            && (b[0].is_ascii_alphabetic() || b[0] == b'_')
                            && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
                    })
                {
                    if !spec.env.contains_key(&pw_var)
                        && !child_env.iter().any(|(k, _)| k == &pw_var)
                    {
                        if let Ok(val) = std::env::var(&pw_var) {
                            if !val.is_empty() {
                                child_env.push((pw_var, val));
                            }
                        }
                    }
                }
            }
            let env_refs: Vec<(&str, &str)> =
                child_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let inproc_res = RpcStoreBackend::connect_in_process_factory_filtered(
                entry,
                spec,
                &env_refs,
                open_params.clone(),
                watch_filter.clone(),
            );
            match inproc_res {
                Ok(be) => Ok(be),
                Err(inproc_err)
                    if matches!(kind, StoreBackendKind::Plugin(_))
                        && inproc_err.contains(DRIVERLESS_BACKEND_ERR_MARKER) =>
                {
                    if let Some((program, args)) =
                        self.resolve_plugin_cmd(kind).filter(|(p, _)| p.is_file())
                    {
                        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        match RpcStoreBackend::connect_stdio_filtered(
                            &program,
                            &arg_refs,
                            &env_refs,
                            open_params,
                            watch_filter,
                        ) {
                            Ok(be) => return Ok(be),
                            Err(oop_err) => {
                                return Err(redact_uri_passwords_in_text(&format!(
                                    "{inproc_err}; out-of-process fallback '{}' failed: {oop_err}",
                                    program.display()
                                )));
                            }
                        }
                    }
                    Err(redact_uri_passwords_in_text(&inproc_err))
                }
                Err(err) => Err(redact_uri_passwords_in_text(&err)),
            }
        } else {
            let env_refs: Vec<(&str, &str)> =
                child_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let (program, args) = self.resolve_plugin_cmd(kind).ok_or_else(|| {
                format!("no binary configured for store backend '{}'", kind.as_str())
            })?;
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            RpcStoreBackend::connect_stdio_filtered(
                &program,
                &arg_refs,
                &env_refs,
                open_params,
                watch_filter,
            )
            .map_err(|e| redact_uri_passwords_in_text(&e))
        }
    }

    /// Opens an existing SQLite file (or `file:` URI) strictly read-only (`SQLITE_OPEN_READ_ONLY`)
    /// through an isolated local `impromptu-store` RPC peer, bypassing `IMP_STORE_SOCKET` and any
    /// live shared store daemon socket so mirrors never mutate or block a running writer daemon.
    pub fn open_read_only_sqlite(&self, path: &Path) -> Result<Store, String> {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("read-only SQLite source path must not be empty".into());
        }
        let target_str = trimmed.strip_prefix("sqlite://").unwrap_or(trimmed);
        if is_remote_store_target(target_str) {
            return Err(format!(
                "expected local SQLite source path, got remote URI '{}'",
                redact_store_uri(target_str)
            ));
        }
        let resolved_target = if target_str.starts_with("file:") {
            target_str.to_string()
        } else {
            let p = resolve_path(target_str).unwrap_or_else(|| PathBuf::from(target_str));
            if !p.is_file() {
                return Err(format!("SQLite source store does not exist: {}", p.display()));
            }
            p.to_string_lossy().into_owned()
        };
        let open_params = StoreOpenParams {
            target: resolved_target,
            read_only: true,
            ..Default::default()
        };
        let fresh_admin = hex::encode(generate_store_secret()?);
        let owned_env = vec![
            (STORE_ADMIN_TOKEN_ENV.to_string(), fresh_admin.clone()),
            (STORE_BACKEND_ENV_TARGET.to_string(), String::new()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            (impromptu_core::state::STORE_PLUGIN_ROOTS_ENV.to_string(), String::new()),
        ];
        let kind = StoreBackendKind::Sqlite;
        let be = if let Some((entry, spec)) = self.resolve_inproc_builtin(&kind) {
            RpcStoreBackend::connect_in_process_factory_inner(
                entry,
                spec,
                owned_env,
                Some(fresh_admin),
                open_params,
                None,
            )?
        } else {
            let (program, args) = self
                .resolve_plugin_cmd(&kind)
                .ok_or_else(|| "no binary configured for sqlite store backend".to_string())?;
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let env_refs: Vec<(&str, &str)> =
                owned_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            RpcStoreBackend::connect_stdio_with_token(
                &program,
                &arg_refs,
                &env_refs,
                Some(fresh_admin),
                open_params,
            )
            .map_err(|e| {
                format!(
                    "failed to open read-only SQLite source via '{}': {} (set IMP_STORE_BIN or install impromptu-store on PATH)",
                    program.display(),
                    redact_uri_passwords_in_text(&e)
                )
            })?
        };
        Ok(wrap_rpc_store(be))
    }

    /// Executes an empty `*scratch*` simulation over `store/simulate_scratch` (`store_id: None`).
    pub fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let store = self.open(&StoreTarget::Memory)?;
        store.simulate_scratch_empty(known_tables, req)
    }
}

impl StoreOpener for RpcStoreOpener {
    fn open(&self, target: &StoreTarget) -> Result<Store, String> {
        self.open_with_params(target, None, None)
    }
}

impl impromptu_core::state::StoreBackendOpener for RpcStoreOpener {
    fn open_backend(
        &self,
        target: &impromptu_core::state::StoreTarget,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let resolved = match target {
            impromptu_core::state::StoreTarget::Sqlite(p) => {
                let raw = p.to_string_lossy();
                StoreTarget::Sqlite(
                    crate::daemon::local_io::resolve_path(&raw).unwrap_or_else(|| p.clone()),
                )
            }
            other => StoreTarget::from(other.clone()),
        };
        self.open(&resolved).map(|s| s.as_hooked_backend())
    }
}

impl StoreBackend for RpcStoreBackend {
    fn cancel_reconnect(&self) {
        if let Some(ref lease) = self.lease {
            lease.cancel_reconnect();
        } else {
            self.session.driver.cancel_reconnect();
        }
    }

    fn mutable_tag_prefixes(&self) -> Vec<String> {
        let prefixes: Vec<String> = self
            .session
            .mutable_tag_prefixes
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if prefixes.is_empty() {
            impromptu_core::state::host_protected_writes_rules().mutable_tag_prefixes
        } else {
            prefixes
        }
    }

    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        spec.validate()?;
        let seen_gen = {
            let cache = self
                .session
                .ensured_tables
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.specs.get(&spec.name) == Some(spec) {
                return Ok(());
            }
            cache.generation
        };
        let params = StoreEnsureTableParams {
            store_id: self.session.store_id.clone(),
            spec: spec.clone(),
        };
        self.roundtrip(|reply| DriverCmd::EnsureTable { params, reply })?;
        let mut cache = self
            .session
            .ensured_tables
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.generation == seen_gen {
            cache.specs.insert(spec.name.clone(), spec.clone());
        }
        Ok(())
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.session.hub.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.session.hub.isolated_edge_kinds()
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let params = StoreCommitParams {
            store_id: self.session.store_id.clone(),
            preconditions: preconditions.to_vec(),
            ops: ops.to_vec(),
            caller: None,
            delegated_tags: Vec::new(),
            isolated_edge_kinds: self.session.hub.isolated_edge_kinds(),
            client_op_id: None,
            request_hash: None,
            ..Default::default()
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::Commit { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        let res = self.recv_reply(rx).map_err(CommitError::Backend)?;
        if let Err(ref err) = res {
            if is_missing_table_err(&err.to_string()) {
                self.session.invalidate_all_ensured_tables();
            }
        }
        res
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let params = StoreCommitParams {
            store_id: self.session.store_id.clone(),
            preconditions: preconditions.to_vec(),
            ops: ops.to_vec(),
            caller: Some(caller.to_string()),
            delegated_tags: meta.delegated_tags.clone(),
            isolated_edge_kinds: self.session.hub.isolated_edge_kinds(),
            client_op_id: meta.client_op_id.clone(),
            request_hash: meta.request_hash.clone(),
            initiating_principal: meta.initiating_principal.clone(),
            provenance: meta.provenance,
            wake_token: meta.wake_token.clone(),
            caller_privilege: meta.caller_privilege,
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::Commit { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        let res = self.recv_reply(rx).map_err(CommitError::Backend)?;
        if let Err(ref err) = res {
            if is_missing_table_err(&err.to_string()) {
                self.session.invalidate_all_ensured_tables();
            }
        }
        res
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta(
            caller,
            preconditions,
            ops,
            &CommitMeta {
                delegated_tags: delegated_tags.to_vec(),
                ..Default::default()
            },
        )
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let params = StoreReserveOpParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            boot_id: boot_id.to_string(),
            request_hash: request_hash.to_string(),
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::ReserveOp { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        self.recv_reply(rx).map_err(CommitError::Backend)?
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        let params = StoreRenewOpParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            boot_id: boot_id.to_string(),
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::RenewOp { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        self.recv_reply(rx).map_err(CommitError::Backend)?
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let params = StoreCompleteOpParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            boot_id: boot_id.to_string(),
            completion,
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::CompleteOp { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        self.recv_reply(rx).map_err(CommitError::Backend)?
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let params = StoreFailOpUnknownParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            boot_id: boot_id.to_string(),
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::FailOpUnknown { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        self.recv_reply(rx).map_err(CommitError::Backend)?
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        let params = StoreOpStatusParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            current_boot_id: String::new(),
            expected_request_hash: Some(request_hash.to_string()),
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::OpStatus { params, reply: tx })
            .map_err(|_| CommitError::Backend("store rpc driver closed".into()))?;
        self.recv_reply(rx).map_err(CommitError::Backend)?
            .map(|r| r.commit)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let params = StoreOpStatusParams {
            store_id: self.session.store_id.clone(),
            caller: caller.to_string(),
            client_op_id: client_op_id.to_string(),
            current_boot_id: current_boot_id.to_string(),
            expected_request_hash: None,
        };
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.session.driver
            .tx
            .send(DriverCmd::OpStatus { params, reply: tx })
            .map_err(|_| "store rpc driver closed".to_string())?;
        self.recv_reply(rx)?
            .map(|r| r.record)
            .map_err(|e| e.to_string())
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let params = StorePruneEventsParams { store_id: self.session.store_id.clone(), through_seq };
        self.roundtrip(|reply| DriverCmd::PruneEvents { params, reply })
    }

    fn is_remote_rpc(&self) -> bool {
        true
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        match req {
            StoreRead::EventsSince { since_seq, limit } => self.read_events_via_pages(
                EventsPageQuery { since_seq, limit, ..Default::default() },
                StoreRead::EventsSince { since_seq, limit },
            ),
            StoreRead::EventsQuery { query } => {
                let page_req = EventsPageQuery::from(query.clone());
                self.read_events_via_pages(page_req, StoreRead::EventsQuery { query })
            }
            other => self.raw_read(other),
        }
    }

    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        let params = StoreActiveNodesPageParams {
            store_id: self.session.store_id.clone(),
            after_id: after_id.map(str::to_string),
            limit,
        };
        match self.roundtrip(|reply| DriverCmd::ActiveNodesPage { params, reply })? {
            Some(res) => Ok(res),
            None => default_active_nodes_page(self, after_id, limit),
        }
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        let params = StoreTaggedPageParams {
            store_id: self.session.store_id.clone(),
            req: req.clone(),
        };
        match self.roundtrip(|reply| DriverCmd::TaggedPage { params, reply })? {
            Some(res) => Ok(res),
            None => default_query_tagged_page(self, req),
        }
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        let params = StoreIncomingTreeParams {
            store_id: self.session.store_id.clone(),
            req: req.clone(),
        };
        match self.roundtrip(|reply| DriverCmd::IncomingTree { params, reply })? {
            Some(res) => Ok(res),
            None => default_query_incoming_tree(self, req),
        }
    }

    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        match self.try_events_page_rpc(req)? {
            Some(res) => Ok(res),
            None => self.raw_events_page_fallback(req),
        }
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        spec.validate()?;
        let store_id = self.session.store_id.clone();
        let params = serde_json::to_value(StoreTryReadTableParams {
            store_id: store_id.clone(),
            spec: spec.clone(),
            req,
        })
        .map_err(|e| format!("encode {METHOD_STORE_TRY_READ_TABLE} params: {e}"))?;
        let raw =
            match self.roundtrip(|reply| DriverCmd::TryReadTable { store_id, params, reply }) {
                Ok(v) => v,
                Err(err) => {
                    if is_missing_table_err(&err) {
                        self.session.invalidate_ensured_table(&spec.name);
                    }
                    return Err(err);
                }
            };
        let decoded: StoreTryReadTableResult = serde_json::from_value(raw)
            .map_err(|e| format!("decode {METHOD_STORE_TRY_READ_TABLE} result: {e}"))?;
        if decoded.result.is_none() {
            self.session.invalidate_ensured_table(&spec.name);
        }
        Ok(decoded.result)
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let clean = validate_table_revs_request(tables)?;
        let params = StoreTableRevsParams {
            store_id: self.session.store_id.clone(),
            tables: clean.clone(),
        };
        let revs = self.roundtrip(|reply| DriverCmd::TableRevs { params, reply })?;
        if let Some(ref map) = revs {
            if clean.iter().any(|t| !map.contains_key(t)) {
                let mut cache = self.session.ensured_tables.lock().unwrap_or_else(|e| e.into_inner());
                let mut removed = false;
                for table in &clean {
                    if !map.contains_key(table) && cache.specs.remove(table).is_some() {
                        removed = true;
                    }
                }
                if removed {
                    cache.generation = cache.generation.wrapping_add(1);
                }
            }
        }
        Ok(revs)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.session.hub.subscribe(handles, false)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.session.hub.subscribe(&[], true)
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        self.session.hub.subscribe_filtered(
            handles.unwrap_or(&[]),
            handles.is_none(),
            Some(filter.clone()),
        )
    }

    fn path(&self) -> Option<&Path> {
        self.session.path.as_deref()
    }

    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let store_id = Some(self.session.store_id.clone());
        match self.simulate_scratch_rpc(store_id, known_tables.to_vec(), req.clone()) {
            Ok(resp) => Ok(resp),
            Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => {
                crate::scratch::simulate_scratch_on_backend(Some(self), known_tables, req)
            }
            Err(e) => Err(e.message),
        }
    }

    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        match self.simulate_scratch_rpc(None, known_tables.to_vec(), req.clone()) {
            Ok(resp) => Ok(resp),
            Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => {
                crate::scratch::simulate_scratch_on_backend(None, known_tables, req)
            }
            Err(e) => Err(e.message),
        }
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let rel = crate::backend::validate_store_relative_path(path)?;
        let params = StoreFileActionParams {
            store_id: self.session.store_id.clone(),
            path: rel,
            action,
        };
        self.roundtrip(|reply| DriverCmd::FileAction { params, reply })
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let lease = self.fork_sibling_lease()?;
        let primary_base = self
            .session
            .path
            .as_deref()
            .filter(|p| !is_remote_store_target(&p.to_string_lossy()))
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str());
        let clean = validate_sibling_filename(filename, primary_base)?;
        let cache_absent = self.session.should_cache_absent_sibling();
        let wrap_sibling = move |session: Arc<RpcStoreSession>| -> Arc<dyn StoreBackend> {
            Arc::new(Self { session, lease })
        };
        {
            let guard = self
                .session
                .siblings
                .lock()
                .map_err(|_| "rpc store siblings lock poisoned".to_string())?;
            if let Some(cached) = guard.live.get(&clean) {
                return Ok(Some(wrap_sibling(Arc::clone(cached))));
            }
            if cache_absent && guard.is_absent(&clean) {
                return Ok(None);
            }
            if guard.live.len() >= crate::backend::MAX_SIBLING_STORES {
                return Err(format!(
                    "sibling store limit ({}) exceeded; cannot open '{clean}'",
                    crate::backend::MAX_SIBLING_STORES
                ));
            }
        }
        let fname = clean.clone();
        let opened = self.roundtrip(|reply| DriverCmd::OpenSibling {
            store_id: self.session.store_id.clone(),
            filename: fname,
            reply,
        })?;
        let Some(OpenedSibling { opened: res, hub, watch_cancel }) = opened else {
            if cache_absent {
                if let Ok(mut guard) = self.session.siblings.lock() {
                    guard.mark_absent(clean);
                }
            }
            return Ok(None);
        };
        let mut guard = self
            .session
            .siblings
            .lock()
            .map_err(|_| "rpc store siblings lock poisoned".to_string())?;
        if let Some(existing) = guard.live.get(&clean) {
            let existing = Arc::clone(existing);
            drop(guard);
            if existing.store_id != res.store_id {
                watch_cancel.cancel();
                self.session.driver.close_store_best_effort(res.store_id);
            }
            return Ok(Some(wrap_sibling(existing)));
        }
        if guard.live.len() >= crate::backend::MAX_SIBLING_STORES {
            let still_live = guard.live.values().any(|s| s.store_id == res.store_id);
            drop(guard);
            if !still_live {
                watch_cancel.cancel();
                self.session.driver.close_store_best_effort(res.store_id);
            }
            return Err(format!(
                "sibling store limit ({}) exceeded; cannot open '{clean}'",
                crate::backend::MAX_SIBLING_STORES
            ));
        }
        let read_only = self.session.read_only
            || res.path.as_deref().is_some_and(is_read_only_sqlite_target);
        let sib = Arc::new(RpcStoreSession {
            driver: Arc::clone(&self.session.driver),
            store_id: res.store_id,
            backend_name: res.backend,
            path: res.path.map(PathBuf::from),
            read_only,
            mutable_tag_prefixes: res.mutable_tag_prefixes,
            hub,
            watch_cancel,
            siblings: Mutex::new(SiblingCache::default()),
            ensured_tables: Mutex::new(EnsuredTableCache::default()),
        });
        guard.remove_absent(&clean);
        let entry = guard.live.entry(clean).or_insert(sib);
        Ok(Some(wrap_sibling(Arc::clone(entry))))
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let clean = crate::backend::validate_droppable_table(table)?;
        self.session.invalidate_ensured_table(&clean);
        let params = StoreDropTableParams {
            store_id: self.session.store_id.clone(),
            table: clean.clone(),
        };
        let res = self.roundtrip(|reply| DriverCmd::DropTable { params, reply });
        // Invalidate unconditionally: a timeout or disconnect can follow a server-side drop.
        self.session.invalidate_ensured_table(&clean);
        res
    }

    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        let params = StoreExportParams {
            store_id: self.session.store_id.clone(),
            req,
        };
        let res = self.roundtrip(|reply| DriverCmd::Export { params, reply });
        if res.as_ref().is_err_and(|e| is_missing_table_err(e)) {
            self.session.invalidate_all_ensured_tables();
        }
        res
    }
}

type DriverInitFuture = Pin<
    Box<dyn Future<Output = Result<(RpcPeer, Option<ChildProcessGroup>), ConnectError>> + Send>,
>;

type ReconnectFn = Arc<dyn Fn() -> DriverInitFuture + Send + Sync>;
type AuthTokenFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Resolves the `HelloParams.auth_token` for a Unix-socket client connection:
/// `IMP_STORE_AUTH_TOKEN` (scoped principal) -> `IMP_STORE_ADMIN_TOKEN` -> `0600 <socket>.token`.
pub fn resolve_unix_client_auth_token(socket_path: &Path) -> Option<String> {
    if let Ok(tok) = std::env::var(STORE_AUTH_TOKEN_ENV) {
        let t = tok.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(sec) = read_admin_token_env() {
        return Some(hex::encode(sec));
    }
    read_admin_token_file(&socket_admin_token_path(socket_path)).map(hex::encode)
}

/// Mints a principal-scoped `IMP_STORE_AUTH_TOKEN` (`"<principal>.<hex_hmac>"`) for a spawned
/// child actor connecting to `socket_path`, using `IMP_STORE_ADMIN_TOKEN` or `0600 <socket>.token`.
/// Returns `None` if the current process does not hold the admin secret (e.g. already a scoped
/// worker).
pub fn mint_principal_token_for_socket(
    socket_path: Option<&Path>,
    scope: Option<&str>,
    principal: &str,
) -> Option<String> {
    let secret = read_admin_token_env().or_else(|| {
        socket_path.and_then(|s| read_admin_token_file(&socket_admin_token_path(s)))
    })?;
    let eff_scope = scope.map(str::to_string).or_else(|| {
        std::env::var(crate::rpc_server::STORE_AUTH_SCOPE_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    mint_store_auth_token(&secret, eff_scope.as_deref(), principal).ok()
}

pub(crate) fn resolve_bare_store_exe(prog: &str, allow_cargo_bin: bool) -> PathBuf {
    if let Some(found) = resolve_bare_plugin_exe(prog) {
        return found;
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(prog);
            if cand.is_file() {
                return cand;
            }
        }
    }
    if allow_cargo_bin {
        if let Some(cargo_home) = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()) {
            let cand = PathBuf::from(cargo_home).join("bin").join(prog);
            if cand.is_file() {
                return cand;
            }
        }
        if let Some(cand) = resolve_path(&format!("~/.cargo/bin/{prog}")).filter(|p| p.is_file()) {
            return cand;
        }
    }
    PathBuf::from(prog)
}

fn spawn_driver<F>(init: F, auth_fn: AuthTokenFn) -> Result<Arc<DriverHandle>, String>
where
    F: FnOnce(&tokio::runtime::Handle) -> Result<(RpcPeer, Option<ChildProcessGroup>), String>
        + Send
        + 'static,
{
    spawn_driver_async(
        move || {
            let res = init(&tokio::runtime::Handle::current()).map_err(ConnectError::other);
            Box::pin(async move { res })
        },
        None,
        auth_fn,
    )
    .map_err(String::from)
}

fn spawn_driver_async<F>(
    init: F,
    reconnect: Option<ReconnectFn>,
    auth_fn: AuthTokenFn,
) -> Result<Arc<DriverHandle>, ConnectError>
where
    F: FnOnce() -> DriverInitFuture + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let stop = CancellationToken::new();
    let reconnect_stop = CancellationToken::new();
    let reconnecting = Arc::new(AtomicUsize::new(0));
    let (driver_stop, driver_reconnect_stop, driver_reconnecting) = (
        stop.clone(),
        reconnect_stop.clone(),
        Arc::clone(&reconnecting),
    );
    let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), ConnectError>>(1);
    let join = std::thread::Builder::new()
        .name("store-rpc-driver".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx
                        .send(Err(ConnectError::other(format!("build store rpc runtime: {e}"))));
                    return;
                }
            };
            rt.block_on(async move {
                let (peer, group) = match init().await {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                if let Err(e) = handshake_peer(&peer, (auth_fn)()).await {
                    let _ = ready_tx.send(Err(e));
                    drop(peer);
                    drop(group);
                    return;
                }
                let _ = ready_tx.send(Ok(()));
                driver_loop(
                    peer,
                    group,
                    reconnect,
                    auth_fn,
                    rx,
                    DriverLifecycle {
                        stop: driver_stop,
                        reconnect_stop: driver_reconnect_stop,
                        reconnecting: driver_reconnecting,
                    },
                )
                .await;
            });
        })
        .map_err(|e| ConnectError::other(format!("spawn store rpc driver thread: {e}")))?;

    match recv_blocking(&ready_rx) {
        Ok(Ok(())) => Ok(Arc::new(DriverHandle {
            tx,
            stop,
            reconnect_stop,
            reconnecting,
            shutting_down: AtomicBool::new(false),
            join: Mutex::new(Some(join)),
        })),
        Ok(Err(e)) => {
            join_driver_thread(join);
            Err(e)
        }
        Err(_) => {
            join_driver_thread(join);
            Err(ConnectError::disconnected("store rpc driver exited before handshake"))
        }
    }
}

async fn handshake_peer(peer: &RpcPeer, auth_token: Option<String>) -> Result<(), ConnectError> {
    // Validate `rpc/methods` specs once at handshake without populating `peer.remote_specs`:
    // `RpcPeer::discover_remote` caches the full inlined JSON Schemas (~194 KiB) and causes
    // `RpcPeer` to deep-clone `MethodSpec` and run redundant client-side `validate_json_schema`
    // on every RPC on the single-threaded `store-rpc-drive` loop. The server still enforces
    // input/output schemas and this client strictly serializes/deserializes typed Rust DTOs.
    let specs: Vec<MethodSpec> = peer
        .call_typed(
            RPC_METHODS_METHOD,
            &Value::Null,
            Some(DEFAULT_HANDSHAKE_TIMEOUT),
            None,
        )
        .await
        .map_err(|e| ConnectError::from_rpc(&e, format!("store plugin rpc/methods failed: {e}")))?;
    for spec in &specs {
        spec.validate().map_err(|e| {
            let err = RpcError::new(RpcErrorCode::InvalidResult, e);
            ConnectError::from_rpc(&err, format!("store plugin rpc/methods failed: {err}"))
        })?;
        if (spec.method == METHOD_PLUGIN_HELLO || spec.method.starts_with("store/"))
            && spec.is_notify()
        {
            return Err(ConnectError::other(format!(
                "store plugin method '{}' must not be notify-only",
                spec.method
            )));
        }
        if spec.method == METHOD_STORE_WATCH && spec.chunk_schema.is_none() {
            return Err(ConnectError::other(format!(
                "store plugin method '{METHOD_STORE_WATCH}' missing chunk_schema"
            )));
        }
    }
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "impromptu-store-client".into(),
                auth_token,
                ..Default::default()
            },
            Some(DEFAULT_HANDSHAKE_TIMEOUT),
            None,
        )
        .await
        .map_err(|e| ConnectError::from_rpc(&e, format!("store plugin hello failed: {e}")))?;
    if hello.rpc_version != RPC_VERSION {
        return Err(ConnectError::other(format!(
            "store plugin rpc_version mismatch: got {}, expected {RPC_VERSION}",
            hello.rpc_version
        )));
    }
    if !hello.methods.is_empty() {
        let advertised: HashSet<&str> = hello.methods.iter().map(|m| m.method.as_str()).collect();
        for req in [
            METHOD_STORE_OPEN,
            METHOD_STORE_READ,
            METHOD_STORE_COMMIT,
            METHOD_STORE_WATCH,
        ] {
            if !advertised.contains(req) {
                return Err(ConnectError::other(format!(
                    "store plugin '{}' missing required method '{req}' in HelloReply.methods",
                    hello.name.as_deref().unwrap_or("unknown")
                )));
            }
        }
    }
    Ok(())
}

async fn call_store<In: Serialize, Out: DeserializeOwned>(
    peer: &RpcPeer,
    method: &str,
    params: &In,
) -> Result<Out, RpcError> {
    peer.call_typed(method, params, Some(DEFAULT_RPC_TIMEOUT), None)
        .await
}

struct TrackedStore {
    params: StoreOpenParams,
    watch_filter: Option<WatchFilter>,
    sibling_of: Option<(String, String)>,
    remote_store_id: String,
    hub: Arc<PublishHub>,
    last_seq: Arc<AtomicU64>,
    watch_cancel: CancellationToken,
    table_specs: Vec<TableSpec>,
}

struct DriverConn {
    peer: RwLock<(u64, RpcPeer)>,
    stores: tokio::sync::Mutex<HashMap<String, TrackedStore>>,
    stores_changed: Arc<tokio::sync::Notify>,
    reconnect_lock: tokio::sync::Mutex<()>,
    reconnect: Option<ReconnectFn>,
    auth_fn: AuthTokenFn,
    stop: CancellationToken,
    reconnect_stop: CancellationToken,
    reconnecting: Arc<AtomicUsize>,
}

struct WatchTaskArgs {
    peer: RpcPeer,
    remote_store_id: String,
    filter: Option<WatchFilter>,
    since_seq: Option<u64>,
    poll_ms: Option<u64>,
    hub: Arc<PublishHub>,
    last_seq: Arc<AtomicU64>,
    cancel: CancellationToken,
    reconnectable: bool,
}

fn spawn_watch_task(args: WatchTaskArgs) {
    let WatchTaskArgs {
        peer,
        remote_store_id,
        filter,
        since_seq,
        poll_ms,
        hub,
        last_seq,
        cancel,
        reconnectable,
    } = args;
    tokio::spawn(async move {
        let wp = StoreWatchParams {
            store_id: remote_store_id,
            handles: None,
            filter,
            since_seq,
            poll_ms,
        };
        let hub_ev = Arc::clone(&hub);
        let last_seq_ev = Arc::clone(&last_seq);
        if let Ok(ended) = peer
            .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                METHOD_STORE_WATCH,
                &wp,
                None,
                Some(cancel.clone()),
                move |ev| {
                    last_seq_ev.fetch_max(ev.seq, Ordering::AcqRel);
                    hub_ev.notify_events(ev.seq, &[ev]);
                    Ok(())
                },
            )
            .await
        {
            last_seq.fetch_max(ended.last_seq, Ordering::AcqRel);
        }
        if !reconnectable {
            hub.close();
        }
    });
}

async fn open_with_watch(
    peer: &RpcPeer,
    params: StoreOpenParams,
    watch_filter: Option<WatchFilter>,
    hub: Arc<PublishHub>,
    last_seq: Arc<AtomicU64>,
    reconnectable: bool,
) -> Result<(StoreOpenResult, CancellationToken), ConnectError> {
    let filter = normalize_opt_watch_filter(watch_filter).map_err(ConnectError::other)?;
    let poll_ms = params.poll_ms;
    let opened: StoreOpenResult = call_store(peer, METHOD_STORE_OPEN, &params)
        .await
        .map_err(|e| ConnectError::from_rpc(&e, e.message.clone()))?;
    for k in &opened.isolated_edge_kinds {
        hub.isolate_edge_kind(k);
    }
    last_seq.fetch_max(opened.head_seq, Ordering::AcqRel);
    let cancel = CancellationToken::new();
    spawn_watch_task(WatchTaskArgs {
        peer: peer.clone(),
        remote_store_id: opened.store_id.clone(),
        filter,
        since_seq: Some(opened.head_seq),
        poll_ms,
        hub,
        last_seq,
        cancel: cancel.clone(),
        reconnectable,
    });
    // Let the current_thread driver poll the spawned watch task so `store/watch` hits the wire
    // before the `HeadSeq` barrier.
    tokio::task::yield_now().await;
    // Ensure the server-side stream registration runs before open returns.
    if let Err(e) = call_store::<_, StoreReadResult>(
        peer,
        METHOD_STORE_READ,
        &StoreReadParams {
            store_id: opened.store_id.clone(),
            req: StoreRead::HeadSeq,
        },
    )
    .await
    {
        cancel.cancel();
        return Err(ConnectError::from_rpc(&e, e.message.clone()));
    }
    Ok((opened, cancel))
}

impl DriverConn {
    async fn snapshot_peer(&self) -> (u64, RpcPeer) {
        let g = self.peer.read().await;
        (g.0, g.1.clone())
    }

    async fn resolve_remote_store_id(&self, logical_id: &str) -> String {
        let g = self.stores.lock().await;
        g.get(logical_id)
            .map(|s| s.remote_store_id.clone())
            .unwrap_or_else(|| logical_id.to_string())
    }

    async fn reconnect_from(&self, seen_epoch: u64) -> Result<(), String> {
        let Some(ref reconnect_fn) = self.reconnect else {
            return Err("store peer disconnected".into());
        };
        if self.stop.is_cancelled() || self.reconnect_stop.is_cancelled() {
            return Err("store driver shutting down".into());
        }
        let _active = ReconnectActiveGuard::enter(&self.reconnecting);
        let _guard = tokio::select! {
            _ = self.stop.cancelled() => return Err("store driver shutting down".into()),
            _ = self.reconnect_stop.cancelled() => return Err("store driver shutting down".into()),
            g = self.reconnect_lock.lock() => g,
        };
        if self.stop.is_cancelled() || self.reconnect_stop.is_cancelled() {
            return Err("store driver shutting down".into());
        }
        {
            let cur = self.peer.read().await;
            if cur.0 != seen_epoch && !cur.1.is_closed() {
                return Ok(());
            }
        }
        let mut last_err = String::from("store reconnect failed");
        // Keep early retries snappy while spanning a ~20.2s shared store-daemon restart gap
        // (e.g. an in-flight detached pool worker riding out a ~5-15s supervisor/UI restart,
        // `reap-cgroup` grace, or `RestartSec=3` recovery without permanently closing
        // `driver_loop`). `Store::cancel_reconnect` aborts this loop immediately on shutdown.
        for attempt in 0..86u32 {
            if self.stop.is_cancelled() || self.reconnect_stop.is_cancelled() {
                return Err("store driver shutting down".into());
            }
            let dial_res = tokio::select! {
                _ = self.stop.cancelled() => return Err("store driver shutting down".into()),
                _ = self.reconnect_stop.cancelled() => {
                    return Err("store driver shutting down".into());
                }
                r = reconnect_fn() => r,
            };
            match dial_res {
                Ok((new_peer, _)) => match handshake_peer(&new_peer, (self.auth_fn)()).await {
                    Ok(()) => {
                        let mut stores = self.stores.lock().await;
                        let mut reopen_ok = true;
                        // Reopen primary stores first, then sibling stores (which reference primary remote IDs).
                        let mut ordered_keys: Vec<String> = stores.keys().cloned().collect();
                        ordered_keys.sort_by_key(|k| {
                            if stores.get(k).and_then(|t| t.sibling_of.as_ref()).is_some() { 1 } else { 0 }
                        });
                        for k in ordered_keys {
                            let Some(mut tracked) = stores.remove(&k) else { continue; };
                            tracked.watch_cancel.cancel();
                            let reopen_res: Result<Option<StoreOpenResult>, RpcError> =
                                if let Some((ref primary_lid, ref fname)) = tracked.sibling_of {
                                    let primary_rid = stores
                                        .get(primary_lid)
                                        .map(|p| p.remote_store_id.clone())
                                        .unwrap_or_else(|| primary_lid.clone());
                                    call_store::<_, StoreOpenSiblingResult>(
                                        &new_peer,
                                        METHOD_STORE_OPEN_SIBLING,
                                        &StoreOpenSiblingParams {
                                            store_id: primary_rid,
                                            filename: fname.clone(),
                                        },
                                    )
                                    .await
                                    .map(|r| r.opened)
                                } else {
                                    call_store::<_, StoreOpenResult>(
                                        &new_peer,
                                        METHOD_STORE_OPEN,
                                        &tracked.params,
                                    )
                                    .await
                                    .map(Some)
                                };
                            match reopen_res {
                                Ok(Some(reopened)) => {
                                    for kind in &reopened.isolated_edge_kinds {
                                        tracked.hub.isolate_edge_kind(kind);
                                    }
                                    tracked.remote_store_id = reopened.store_id.clone();
                                    for spec in &tracked.table_specs {
                                        let _ = call_store::<_, StoreOkResult>(
                                            &new_peer,
                                            METHOD_STORE_ENSURE_TABLE,
                                            &StoreEnsureTableParams {
                                                store_id: tracked.remote_store_id.clone(),
                                                spec: spec.clone(),
                                            },
                                        )
                                        .await;
                                    }
                                    let new_cancel = CancellationToken::new();
                                    let since = Some(tracked.last_seq.load(Ordering::Acquire));
                                    spawn_watch_task(WatchTaskArgs {
                                        peer: new_peer.clone(),
                                        remote_store_id: tracked.remote_store_id.clone(),
                                        filter: tracked.watch_filter.clone(),
                                        since_seq: since,
                                        poll_ms: tracked.params.poll_ms,
                                        hub: Arc::clone(&tracked.hub),
                                        last_seq: Arc::clone(&tracked.last_seq),
                                        cancel: new_cancel.clone(),
                                        reconnectable: true,
                                    });
                                    tracked.watch_cancel = new_cancel;
                                    stores.insert(k, tracked);
                                }
                                Ok(None) => {
                                    stores.insert(k, tracked);
                                }
                                Err(e) => {
                                    stores.insert(k, tracked);
                                    last_err = e.message;
                                    reopen_ok = false;
                                    break;
                                }
                            }
                        }
                        if reopen_ok {
                            let mut w = self.peer.write().await;
                            w.0 = w.0.saturating_add(1);
                            w.1 = new_peer;
                            return Ok(());
                        }
                    }
                    Err(e) => last_err = e.message,
                },
                Err(e) => last_err = e.message,
            }
            let delay_ms = (30 + u64::from(attempt) * 20).min(250);
            tokio::select! {
                _ = self.stop.cancelled() => return Err("store driver shutting down".into()),
                _ = self.reconnect_stop.cancelled() => {
                    return Err("store driver shutting down".into());
                }
                _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
            }
        }
        Err(last_err)
    }
}

fn with_remote_store_id(mut params: Value, logical_id: &str, remote_id: &str) -> Value {
    if remote_id != logical_id {
        if let Some(obj) = params.as_object_mut() {
            obj.insert("store_id".to_string(), Value::String(remote_id.to_string()));
        }
    }
    params
}

/// Sends pre-encoded JSON params and returns the raw JSON result so callers serialize/deserialize
/// large `StoreReadResult` payloads on their own thread instead of blocking `store-rpc-drive`.
async fn call_store_value_with_reconnect(
    conn: &DriverConn,
    logical_store_id: &str,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    let (epoch, peer) = conn.snapshot_peer().await;
    let remote_id = conn.resolve_remote_store_id(logical_store_id).await;
    let retry_params = conn.reconnect.is_some().then(|| params.clone());
    let first = with_remote_store_id(params, logical_store_id, &remote_id);
    let res = peer.call(method, first, Some(DEFAULT_RPC_TIMEOUT), None).await;
    match (res, retry_params) {
        (Ok(v), _) => Ok(v),
        (Err(e), Some(saved))
            if peer.is_closed() || conn.snapshot_peer().await.1.is_closed() =>
        {
            if conn.reconnect_from(epoch).await.is_ok() {
                let (_, new_peer) = conn.snapshot_peer().await;
                let new_remote_id = conn.resolve_remote_store_id(logical_store_id).await;
                let retry = with_remote_store_id(saved, logical_store_id, &new_remote_id);
                new_peer.call(method, retry, Some(DEFAULT_RPC_TIMEOUT), None).await
            } else {
                Err(e)
            }
        }
        (Err(e), _) => Err(e),
    }
}

async fn call_store_with_reconnect<P, R>(
    conn: &DriverConn,
    logical_store_id: &str,
    method: &str,
    build_params: impl Fn(&str) -> P,
) -> Result<R, RpcError>
where
    P: serde::Serialize + Send + Sync,
    R: serde::de::DeserializeOwned + Send,
{
    let (epoch, peer) = conn.snapshot_peer().await;
    let remote_id = conn.resolve_remote_store_id(logical_store_id).await;
    let res = call_store(&peer, method, &build_params(&remote_id)).await;
    match res {
        Ok(v) => Ok(v),
        Err(e) if (peer.is_closed() || conn.snapshot_peer().await.1.is_closed()) && conn.reconnect.is_some() => {
            if conn.reconnect_from(epoch).await.is_ok() {
                let (_, new_peer) = conn.snapshot_peer().await;
                let new_remote_id = conn.resolve_remote_store_id(logical_store_id).await;
                call_store(&new_peer, method, &build_params(&new_remote_id)).await
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

async fn call_peer_with_reconnect<P, R>(
    conn: &DriverConn,
    method: &str,
    params: &P,
) -> Result<R, RpcError>
where
    P: serde::Serialize + Send + Sync,
    R: serde::de::DeserializeOwned + Send,
{
    let (epoch, peer) = conn.snapshot_peer().await;
    match call_store(&peer, method, params).await {
        Ok(v) => Ok(v),
        Err(e)
            if (peer.is_closed() || conn.snapshot_peer().await.1.is_closed())
                && conn.reconnect.is_some() =>
        {
            if conn.reconnect_from(epoch).await.is_ok() {
                let (_, new_peer) = conn.snapshot_peer().await;
                call_store(&new_peer, method, params).await
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

struct DriverLifecycle {
    stop: CancellationToken,
    reconnect_stop: CancellationToken,
    reconnecting: Arc<AtomicUsize>,
}

const MAX_OPEN_EPOCH_RETRIES: usize = 4;

async fn run_driver_open(
    conn: Arc<DriverConn>,
    params: StoreOpenParams,
    watch_filter: Option<WatchFilter>,
    hub: Arc<PublishHub>,
    reply: std_mpsc::SyncSender<Result<(StoreOpenResult, CancellationToken), ConnectError>>,
    reconnectable: bool,
) {
    for attempt in 0..MAX_OPEN_EPOCH_RETRIES {
        if conn.stop.is_cancelled() {
            hub.close();
            let _ = reply.try_send(Err(ConnectError::disconnected(
                "store driver shutting down",
            )));
            return;
        }
        let (open_epoch, open_peer) = conn.snapshot_peer().await;
        let last_seq = Arc::new(AtomicU64::new(0));
        let res = open_with_watch(
            &open_peer,
            params.clone(),
            watch_filter.clone(),
            Arc::clone(&hub),
            Arc::clone(&last_seq),
            reconnectable,
        )
        .await;
        match res {
            Ok((opened, tok)) => {
                // Acquire `stores` before `peer` (matching `reconnect_from`) so epoch checks
                // and `stores.insert` are atomic with respect to concurrent reconnects.
                let mut stores = conn.stores.lock().await;
                if conn.stop.is_cancelled() {
                    drop(stores);
                    tok.cancel();
                    hub.close();
                    let _ = reply.try_send(Err(ConnectError::disconnected(
                        "store driver shutting down",
                    )));
                    let _ = call_store::<_, StoreCloseResult>(
                        &open_peer,
                        METHOD_STORE_CLOSE,
                        &StoreCloseParams {
                            store_id: opened.store_id,
                        },
                    )
                    .await;
                    return;
                }
                let (cur_epoch, _) = conn.snapshot_peer().await;
                if cur_epoch != open_epoch {
                    drop(stores);
                    tok.cancel();
                    let _ = call_store::<_, StoreCloseResult>(
                        &open_peer,
                        METHOD_STORE_CLOSE,
                        &StoreCloseParams {
                            store_id: opened.store_id,
                        },
                    )
                    .await;
                    if reconnectable
                        && attempt + 1 < MAX_OPEN_EPOCH_RETRIES
                        && !conn.stop.is_cancelled()
                    {
                        continue;
                    }
                    hub.close();
                    let msg = if conn.stop.is_cancelled() {
                        "store driver shutting down"
                    } else {
                        "store peer reconnected while opening store"
                    };
                    let _ = reply.try_send(Err(ConnectError::disconnected(msg)));
                    return;
                }
                let store_id = opened.store_id.clone();
                stores.insert(
                    store_id.clone(),
                    TrackedStore {
                        params,
                        watch_filter,
                        sibling_of: None,
                        remote_store_id: store_id.clone(),
                        hub: Arc::clone(&hub),
                        last_seq,
                        watch_cancel: tok.clone(),
                        table_specs: Vec::new(),
                    },
                );
                if reply.try_send(Ok((opened, tok.clone()))).is_ok() {
                    drop(stores);
                    conn.stores_changed.notify_one();
                    return;
                }
                stores.remove(&store_id);
                drop(stores);
                tok.cancel();
                hub.close();
                let _ = call_store::<_, StoreCloseResult>(
                    &open_peer,
                    METHOD_STORE_CLOSE,
                    &StoreCloseParams { store_id },
                )
                .await;
                return;
            }
            Err(err) => {
                if reconnectable
                    && err.disconnected
                    && !conn.stop.is_cancelled()
                    && attempt + 1 < MAX_OPEN_EPOCH_RETRIES
                    && conn.snapshot_peer().await.0 != open_epoch
                {
                    continue;
                }
                hub.close();
                let _ = reply.try_send(Err(err));
                return;
            }
        }
    }
    hub.close();
    let _ = reply.try_send(Err(ConnectError::disconnected(
        "store peer reconnected while opening store",
    )));
}

async fn driver_loop(
    peer: RpcPeer,
    mut group: Option<ChildProcessGroup>,
    reconnect: Option<ReconnectFn>,
    auth_fn: AuthTokenFn,
    mut rx: mpsc::UnboundedReceiver<DriverCmd>,
    lifecycle: DriverLifecycle,
) {
    let DriverLifecycle {
        stop,
        reconnect_stop,
        reconnecting,
    } = lifecycle;
    let reconnectable = reconnect.is_some();
    let conn = Arc::new(DriverConn {
        peer: RwLock::new((0, peer)),
        stores: tokio::sync::Mutex::new(HashMap::new()),
        stores_changed: Arc::new(tokio::sync::Notify::new()),
        reconnect_lock: tokio::sync::Mutex::new(()),
        reconnect,
        auth_fn,
        stop: stop.clone(),
        reconnect_stop,
        reconnecting,
    });
    loop {
        let (cur_epoch, cur_peer) = conn.snapshot_peer().await;
        // Only arm the ~20.2s background reconnect loop once at least one store is open; if a
        // dying peer closes between `handshake_peer` and the initial `DriverCmd::Open`, let that
        // `Open` fail fast with a disconnect error instead of stalling behind `reconnect_from`.
        let has_stores = !conn.stores.lock().await.is_empty();
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = conn.stores_changed.notified(), if reconnectable => {}
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break; };
                match cmd {
                    DriverCmd::Open { params, watch_filter, hub, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(run_driver_open(
                            c,
                            params,
                            watch_filter,
                            hub,
                            reply,
                            reconnectable,
                        ));
                    }
                    DriverCmd::OpenSibling { store_id, filename, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let open_res: Result<StoreOpenSiblingResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &store_id,
                                    METHOD_STORE_OPEN_SIBLING,
                                    |rid| StoreOpenSiblingParams {
                                        store_id: rid.to_string(),
                                        filename: filename.clone(),
                                    },
                                )
                                .await;
                            match open_res {
                                Ok(StoreOpenSiblingResult { opened: Some(opened) }) => {
                                    let mut stores = c.stores.lock().await;
                                    if c.stop.is_cancelled() || !stores.contains_key(&store_id) {
                                        drop(stores);
                                        let (_, peer) = c.snapshot_peer().await;
                                        let _ = call_store::<_, StoreCloseResult>(
                                            &peer,
                                            METHOD_STORE_CLOSE,
                                            &StoreCloseParams { store_id: opened.store_id },
                                        )
                                        .await;
                                        let _ = reply.try_send(Err(format!(
                                            "primary store '{store_id}' closed while opening sibling '{filename}'"
                                        )));
                                        return;
                                    }
                                    if let Some(existing) = stores.get(&opened.store_id) {
                                        let hub = Arc::clone(&existing.hub);
                                        let watch_cancel = existing.watch_cancel.clone();
                                        drop(stores);
                                        let _ = reply.try_send(Ok(Some(OpenedSibling {
                                            opened,
                                            hub,
                                            watch_cancel,
                                        })));
                                        return;
                                    }
                                    let hub = Arc::new(PublishHub::default());
                                    for k in &opened.isolated_edge_kinds {
                                        hub.isolate_edge_kind(k);
                                    }
                                    let last_seq = Arc::new(AtomicU64::new(opened.head_seq));
                                    let cancel = CancellationToken::new();
                                    let (_, peer) = c.snapshot_peer().await;
                                    let sib_id = opened.store_id.clone();
                                    let head_seq = opened.head_seq;
                                    stores.insert(
                                        sib_id.clone(),
                                        TrackedStore {
                                            params: StoreOpenParams::default(),
                                            watch_filter: None,
                                            sibling_of: Some((store_id, filename)),
                                            remote_store_id: sib_id.clone(),
                                            hub: Arc::clone(&hub),
                                            last_seq: Arc::clone(&last_seq),
                                            watch_cancel: cancel.clone(),
                                            table_specs: Vec::new(),
                                        },
                                    );
                                    if reply
                                        .try_send(Ok(Some(OpenedSibling {
                                            opened,
                                            hub: Arc::clone(&hub),
                                            watch_cancel: cancel.clone(),
                                        })))
                                        .is_ok()
                                    {
                                        spawn_watch_task(WatchTaskArgs {
                                            peer,
                                            remote_store_id: sib_id,
                                            filter: None,
                                            since_seq: Some(head_seq),
                                            poll_ms: None,
                                            hub,
                                            last_seq,
                                            cancel,
                                            reconnectable,
                                        });
                                        drop(stores);
                                    } else {
                                        stores.remove(&sib_id);
                                        cancel.cancel();
                                        hub.close();
                                        drop(stores);
                                        let _ = call_store::<_, StoreCloseResult>(
                                            &peer,
                                            METHOD_STORE_CLOSE,
                                            &StoreCloseParams { store_id: sib_id },
                                        )
                                        .await;
                                    }
                                }
                                Ok(StoreOpenSiblingResult { opened: None }) => {
                                    let _ = reply.try_send(Ok(None));
                                }
                                Err(e) => {
                                    let _ = reply.try_send(Err(e.message));
                                }
                            }
                        });
                    }
                    DriverCmd::Close { store_id, reply } => {
                        let remote_id = {
                            let mut stores = conn.stores.lock().await;
                            if let Some(tracked) = stores.remove(&store_id) {
                                tracked.watch_cancel.cancel();
                                tracked.hub.close();
                                tracked.remote_store_id
                            } else {
                                store_id
                            }
                        };
                        let p = cur_peer.clone();
                        tokio::spawn(async move {
                            let res: Result<StoreCloseResult, RpcError> =
                                call_store(&p, METHOD_STORE_CLOSE, &StoreCloseParams { store_id: remote_id }).await;
                            let _ = reply.send(res.map(|_| ()).map_err(|e| e.message));
                        });
                    }
                    DriverCmd::EnsureTable { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let spec = params.spec.clone();
                            let res: Result<StoreOkResult, RpcError> =
                                call_store_with_reconnect(&c, &logical_id, METHOD_STORE_ENSURE_TABLE, |rid| {
                                    StoreEnsureTableParams {
                                        store_id: rid.to_string(),
                                        spec: spec.clone(),
                                    }
                                })
                                .await;
                            if res.is_ok() {
                                let mut stores = c.stores.lock().await;
                                if let Some(tracked) = stores.get_mut(&logical_id) {
                                    if let Some(existing) =
                                        tracked.table_specs.iter_mut().find(|s| s.name == spec.name)
                                    {
                                        *existing = spec;
                                    } else {
                                        tracked.table_specs.push(spec);
                                    }
                                }
                            }
                            let _ = reply.send(res.map(|_| ()).map_err(|e| e.message));
                        });
                    }
                    DriverCmd::Read { store_id, params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let res = call_store_value_with_reconnect(
                                &c,
                                &store_id,
                                METHOD_STORE_READ,
                                params,
                            )
                            .await;
                            let _ = reply.send(res.map_err(|e| e.message));
                        });
                    }
                    DriverCmd::ActiveNodesPage { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let after_id = params.after_id.clone();
                            let limit = params.limit;
                            let res: Result<Vec<Node>, RpcError> = call_store_with_reconnect(
                                &c,
                                &logical_id,
                                METHOD_STORE_ACTIVE_NODES_PAGE,
                                |rid| StoreActiveNodesPageParams {
                                    store_id: rid.to_string(),
                                    after_id: after_id.clone(),
                                    limit,
                                },
                            )
                            .await;
                            let out = match res {
                                Ok(v) => Ok(Some(v)),
                                Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => Ok(None),
                                Err(e) => Err(e.message),
                            };
                            let _ = reply.send(out);
                        });
                    }
                    DriverCmd::TaggedPage { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let req = params.req.clone();
                            let res: Result<TaggedPageResult, RpcError> =
                                call_store_with_reconnect(&c, &logical_id, METHOD_STORE_TAGGED_PAGE, |rid| {
                                    StoreTaggedPageParams {
                                        store_id: rid.to_string(),
                                        req: req.clone(),
                                    }
                                })
                                .await;
                            let out = match res {
                                Ok(v) => Ok(Some(v)),
                                Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => Ok(None),
                                Err(e) => Err(e.message),
                            };
                            let _ = reply.send(out);
                        });
                    }
                    DriverCmd::IncomingTree { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let req = params.req.clone();
                            let res: Result<IncomingTreeResult, RpcError> =
                                call_store_with_reconnect(&c, &logical_id, METHOD_STORE_INCOMING_TREE, |rid| {
                                    StoreIncomingTreeParams {
                                        store_id: rid.to_string(),
                                        req: req.clone(),
                                    }
                                })
                                .await;
                            let out = match res {
                                Ok(v) => Ok(Some(v)),
                                Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => Ok(None),
                                Err(e) => Err(e.message),
                            };
                            let _ = reply.send(out);
                        });
                    }
                    DriverCmd::EventsPage { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let req = params.req.clone();
                            let res: Result<EventsPageResult, RpcError> =
                                call_store_with_reconnect(&c, &logical_id, METHOD_STORE_EVENTS_PAGE, |rid| {
                                    StoreEventsPageParams {
                                        store_id: rid.to_string(),
                                        req: req.clone(),
                                    }
                                })
                                .await;
                            let out = match res {
                                Ok(v) => Ok(Some(v)),
                                Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => Ok(None),
                                Err(e) => Err(e.message),
                            };
                            let _ = reply.send(out);
                        });
                    }
                    DriverCmd::TryReadTable { store_id, params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let res = call_store_value_with_reconnect(
                                &c,
                                &store_id,
                                METHOD_STORE_TRY_READ_TABLE,
                                params,
                            )
                            .await;
                            let _ = reply.send(res.map_err(|e| e.message));
                        });
                    }
                    DriverCmd::TableRevs { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id;
                            let tables = params.tables;
                            let res: Result<StoreTableRevsResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &logical_id,
                                    METHOD_STORE_TABLE_REVS,
                                    |rid| StoreTableRevsParams {
                                        store_id: rid.to_string(),
                                        tables: tables.clone(),
                                    },
                                )
                                .await;
                            let out = match res {
                                Ok(v) => Ok(v.revs),
                                Err(e) if e.code == RpcErrorCode::MethodNotFound.code() => Ok(None),
                                Err(e) => Err(e.message),
                            };
                            let _ = reply.send(out);
                        });
                    }
                    DriverCmd::Commit { params, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let logical_id = params.store_id.clone();
                            let preconditions = params.preconditions.clone();
                            let ops = params.ops.clone();
                            let caller = params.caller.clone();
                            let delegated_tags = params.delegated_tags.clone();
                            let res: Result<CommitResult, RpcError> =
                                call_store_with_reconnect(&c, &logical_id, METHOD_STORE_COMMIT, |rid| {
                                    StoreCommitParams {
                                        store_id: rid.to_string(),
                                        preconditions: preconditions.clone(),
                                        ops: ops.clone(),
                                        caller: caller.clone(),
                                        delegated_tags: delegated_tags.clone(),
                                        isolated_edge_kinds: params.isolated_edge_kinds.clone(),
                                        client_op_id: params.client_op_id.clone(),
                                        request_hash: params.request_hash.clone(),
                                        initiating_principal: params.initiating_principal.clone(),
                                        provenance: params.provenance,
                                        wake_token: params.wake_token.clone(),
                                        caller_privilege: params.caller_privilege,
                                    }
                                })
                                .await;
                            if let Ok(ref committed) = res {
                                let stores = c.stores.lock().await;
                                if let Some(tracked) = stores.get(&logical_id) {
                                    tracked.last_seq.fetch_max(committed.head_seq, Ordering::AcqRel);
                                }
                            }
                            let _ = reply.send(res.map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::SimulateScratch { store_id, known_tables, req, reply } => {
                        let c = Arc::clone(&conn);
                        tokio::spawn(async move {
                            let res: Result<ScratchCommitResponse, RpcError> = match store_id {
                                Some(ref logical_id) => {
                                    call_store_with_reconnect(
                                        &c,
                                        logical_id,
                                        METHOD_STORE_SIMULATE_SCRATCH,
                                        |rid| StoreSimulateScratchParams {
                                            store_id: Some(rid.to_string()),
                                            known_tables: known_tables.clone(),
                                            req: req.clone(),
                                        },
                                    )
                                    .await
                                }
                                None => {
                                    call_peer_with_reconnect(
                                        &c,
                                        METHOD_STORE_SIMULATE_SCRATCH,
                                        &StoreSimulateScratchParams {
                                            store_id: None,
                                            known_tables,
                                            req,
                                        },
                                    )
                                    .await
                                }
                            };
                            let _ = reply.send(res);
                        });
                    }
                    DriverCmd::FileAction { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<StoreFileResult, RpcError> = call_store_with_reconnect(
                                &c,
                                &lid,
                                METHOD_STORE_FILE_ACTION,
                                |rid| StoreFileActionParams {
                                    store_id: rid.to_string(),
                                    path: params.path.clone(),
                                    action: params.action.clone(),
                                },
                            )
                            .await;
                            let _ = reply.send(res.map_err(|e| e.message));
                        });
                    }
                    DriverCmd::ReserveOp { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<OpReserveResult, RpcError> = call_store_with_reconnect(
                                &c,
                                &lid,
                                METHOD_STORE_RESERVE_OP,
                                |rid| StoreReserveOpParams {
                                    store_id: rid.to_string(),
                                    ..params.clone()
                                },
                            )
                            .await;
                            let _ = reply.send(res.map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::RenewOp { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<OpStatusRecord, RpcError> = call_store_with_reconnect(
                                &c,
                                &lid,
                                METHOD_STORE_RENEW_OP,
                                |rid| StoreRenewOpParams {
                                    store_id: rid.to_string(),
                                    ..params.clone()
                                },
                            )
                            .await;
                            let _ = reply.send(res.map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::CompleteOp { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<OpStatusRecord, RpcError> = call_store_with_reconnect(
                                &c,
                                &lid,
                                METHOD_STORE_COMPLETE_OP,
                                |rid| StoreCompleteOpParams {
                                    store_id: rid.to_string(),
                                    ..params.clone()
                                },
                            )
                            .await;
                            let _ = reply.send(res.map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::FailOpUnknown { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<StoreOpStatusResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &lid,
                                    METHOD_STORE_FAIL_OP_UNKNOWN,
                                    |rid| StoreFailOpUnknownParams {
                                        store_id: rid.to_string(),
                                        ..params.clone()
                                    },
                                )
                                .await;
                            let _ = reply.send(res.map(|r| r.record).map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::OpStatus { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<StoreOpStatusResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &lid,
                                    METHOD_STORE_OP_STATUS,
                                    |rid| StoreOpStatusParams {
                                        store_id: rid.to_string(),
                                        ..params.clone()
                                    },
                                )
                                .await;
                            let _ = reply.send(res.map_err(rpc_error_to_commit));
                        });
                    }
                    DriverCmd::PruneEvents { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        tokio::spawn(async move {
                            let res: Result<StorePruneEventsResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &lid,
                                    METHOD_STORE_PRUNE_EVENTS,
                                    |rid| StorePruneEventsParams {
                                        store_id: rid.to_string(),
                                        through_seq: params.through_seq,
                                    },
                                )
                                .await;
                            let _ = reply.send(res.map(|r| r.deleted).map_err(|e| e.message));
                        });
                    }
                    DriverCmd::DropTable { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        let table_name = params.table.clone();
                        tokio::spawn(async move {
                            let res: Result<StoreDropTableResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &lid,
                                    METHOD_STORE_DROP_TABLE,
                                    |rid| StoreDropTableParams {
                                        store_id: rid.to_string(),
                                        table: table_name.clone(),
                                    },
                                )
                                .await;
                            if res.is_ok() {
                                let mut stores = c.stores.lock().await;
                                if let Some(tracked) = stores.get_mut(&lid) {
                                    tracked.table_specs.retain(|s| s.name != table_name);
                                }
                            }
                            let _ = reply.send(res.map(|r| r.dropped).map_err(|e| e.message));
                        });
                    }
                    DriverCmd::Export { params, reply } => {
                        let c = Arc::clone(&conn);
                        let lid = params.store_id.clone();
                        let req = params.req;
                        tokio::spawn(async move {
                            let res: Result<StoreExportResult, RpcError> =
                                call_store_with_reconnect(
                                    &c,
                                    &lid,
                                    METHOD_STORE_EXPORT,
                                    |rid| StoreExportParams {
                                        store_id: rid.to_string(),
                                        req: req.clone(),
                                    },
                                )
                                .await;
                            let _ = reply.send(res.map_err(|e| e.message));
                        });
                    }
                    DriverCmd::Shutdown => break,
                }
            }
            _ = cur_peer.wait_closed(), if reconnectable && has_stores => {
                if conn.reconnect_from(cur_epoch).await.is_err() {
                    break;
                }
            }
        }
    }
    stop.cancel();
    {
        let mut stores = conn.stores.lock().await;
        for (_, tracked) in stores.drain() {
            tracked.watch_cancel.cancel();
            tracked.hub.close();
        }
    }
    let (_, peer) = conn.snapshot_peer().await;
    let _ = peer
        .notify(METHOD_PLUGIN_SHUTDOWN, serde_json::json!({}))
        .await;
    peer.close();
    peer.wait_closed().await;
    drop(peer);
    if let Some(mut g) = group.take() {
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if matches!(g.try_wait(), Ok(Some(_))) {
                    g.disarm();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await;
        drop(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryBackend;
    use crate::rpc::store_methods;
    use impromptu_core::rpc::RpcChunkSink;

    #[tokio::test]
    async fn driver_open_sibling_primary_close_and_dropped_reply_leave_no_orphan_or_watch() {
        for drop_reply_only in [false, true] {
            let entered = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
            let watch_ids = Arc::new(Mutex::new(Vec::<String>::new()));
            let entered_srv = Arc::clone(&entered);
            let release_srv = Arc::clone(&release);
            let closed_srv = Arc::clone(&closed_ids);
            let watch_srv = Arc::clone(&watch_ids);

            let (client_io, server_io) = tokio::io::duplex(256 * 1024);
            let (client_r, client_w) = tokio::io::split(client_io);
            let (server_r, server_w) = tokio::io::split(server_io);
            let srv_shutdown = CancellationToken::new();

            let mut reg = RpcRegistry::new();
            let stores = Arc::new(Mutex::new(HashMap::<String, Arc<MemoryBackend>>::new()));
            let next_id = Arc::new(AtomicU64::new(1));

            reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
                Ok(HelloReply {
                    rpc_version: RPC_VERSION,
                    name: Some("test-store".into()),
                    version: Some("0.1.0".into()),
                    methods: store_methods(),
                    ..Default::default()
                })
            })
            .unwrap();
            reg.register_notify(METHOD_PLUGIN_SHUTDOWN, |_v: serde_json::Value| async move {
                Ok(())
            })
            .unwrap();

            let stores_open = Arc::clone(&stores);
            let next_open = Arc::clone(&next_id);
            reg.register_rpc(METHOD_STORE_OPEN, move |_p: StoreOpenParams| {
                let stores_open = Arc::clone(&stores_open);
                let next_open = Arc::clone(&next_open);
                async move {
                    let id = format!("s-{}", next_open.fetch_add(1, Ordering::Relaxed));
                    stores_open.lock().unwrap().insert(id.clone(), Arc::new(MemoryBackend::new()));
                    Ok(StoreOpenResult {
                        store_id: id,
                        backend: "test".into(),
                        path: None,
                        head_seq: 0,
                        isolated_edge_kinds: Vec::new(),
                        mutable_tag_prefixes: Vec::new(),
                    })
                }
            })
            .unwrap();

            let stores_sib = Arc::clone(&stores);
            reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |_p: StoreOpenSiblingParams| {
                let stores_sib = Arc::clone(&stores_sib);
                let entered = Arc::clone(&entered_srv);
                let release = Arc::clone(&release_srv);
                async move {
                    entered.notify_one();
                    release.notified().await;
                    let sib_id = "sib-inflight".to_string();
                    stores_sib
                        .lock()
                        .unwrap()
                        .insert(sib_id.clone(), Arc::new(MemoryBackend::new()));
                    Ok(StoreOpenSiblingResult {
                        opened: Some(StoreOpenResult {
                            store_id: sib_id,
                            backend: "test".into(),
                            path: None,
                            head_seq: 0,
                            isolated_edge_kinds: Vec::new(),
                            mutable_tag_prefixes: Vec::new(),
                        }),
                    })
                }
            })
            .unwrap();

            let stores_read = Arc::clone(&stores);
            reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
                let stores_read = Arc::clone(&stores_read);
                async move {
                    let be = stores_read
                        .lock()
                        .unwrap()
                        .get(&p.store_id)
                        .cloned()
                        .ok_or_else(|| {
                            RpcError::new(
                                RpcErrorCode::NotFound,
                                format!("unknown store_id '{}'", p.store_id),
                            )
                        })?;
                    be.read(p.req)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                }
            })
            .unwrap();

            let stores_close = Arc::clone(&stores);
            reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
                let stores_close = Arc::clone(&stores_close);
                let closed = Arc::clone(&closed_srv);
                async move {
                    closed.lock().unwrap().push(p.store_id.clone());
                    let removed = stores_close.lock().unwrap().remove(&p.store_id).is_some();
                    Ok(StoreCloseResult { closed: removed })
                }
            })
            .unwrap();

            reg.register_stream(
                METHOD_STORE_WATCH,
                move |p: StoreWatchParams,
                      _sink: RpcChunkSink<StoreEvent>,
                      cancel: CancellationToken| {
                    let watch = Arc::clone(&watch_srv);
                    async move {
                        watch.lock().unwrap().push(p.store_id);
                        cancel.cancelled().await;
                        Ok(StoreWatchEnded { last_seq: 0, stopped: "cancelled".into() })
                    }
                },
            )
            .unwrap();

            let sd_srv = srv_shutdown.clone();
            let srv_task = tokio::spawn(async move {
                let _ = RpcPeer::serve(BufReader::new(server_r), server_w, reg, Some(sd_srv)).await;
            });

            let peer = RpcPeer::spawn(BufReader::new(client_r), client_w, RpcRegistry::new());
            handshake_peer(&peer, None).await.unwrap();

            let (tx, rx) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let reconnect_stop = CancellationToken::new();
            let reconnecting = Arc::new(AtomicUsize::new(0));
            let drv_task = tokio::spawn(driver_loop(
                peer,
                None,
                None,
                Arc::new(|| None),
                rx,
                DriverLifecycle {
                    stop: stop.clone(),
                    reconnect_stop,
                    reconnecting,
                },
            ));

            // Open primary store on driver_loop.
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams { target: "memory".into(), ..Default::default() },
                watch_filter: None,
                hub: Arc::new(PublishHub::default()),
                reply: open_tx,
            })
            .unwrap();
            let (primary, _primary_cancel) =
                tokio::task::spawn_blocking(move || open_rx.recv().unwrap())
                    .await
                    .unwrap()
                    .unwrap();

            // Dispatch OpenSibling and wait until it reaches the server barrier.
            let (sib_tx, sib_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::OpenSibling {
                store_id: primary.store_id.clone(),
                filename: "telemetry.db".into(),
                reply: sib_tx,
            })
            .unwrap();
            tokio::time::timeout(Duration::from_secs(2), entered.notified())
                .await
                .expect("server must receive store/open_sibling");

            if drop_reply_only {
                drop(sib_rx);
                release.notify_waiters();
            } else {
                // Close primary while OpenSibling is in flight.
                let (close_tx, close_rx) = std_mpsc::sync_channel(1);
                tx.send(DriverCmd::Close {
                    store_id: primary.store_id.clone(),
                    reply: close_tx,
                })
                .unwrap();
                tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio::task::spawn_blocking(move || close_rx.recv().unwrap()),
                )
                .await
                .expect("DriverCmd::Close must not be blocked by in-flight OpenSibling")
                .unwrap()
                .unwrap();

                release.notify_waiters();
                let res = tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio::task::spawn_blocking(move || sib_rx.recv().unwrap()),
                )
                .await
                .expect("OpenSibling must reply once barrier releases")
                .unwrap();
                assert!(
                    res.is_err(),
                    "OpenSibling must return Err when primary was closed in flight"
                );
            }

            // Wait for server-side store/close on the orphaned remote sibling store_id.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if closed_ids.lock().unwrap().iter().any(|id| id == "sib-inflight") {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "expected server store/close for sib-inflight (drop_reply_only={drop_reply_only}), closed={:?}",
                    *closed_ids.lock().unwrap()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                !watch_ids.lock().unwrap().iter().any(|id| id == "sib-inflight"),
                "no store/watch stream must be spawned for orphaned sibling (drop_reply_only={drop_reply_only})"
            );

            let _ = tx.send(DriverCmd::Shutdown);
            stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), drv_task).await;
            srv_shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }
    }

    fn make_test_driver(
        join: Option<std::thread::JoinHandle<()>>,
    ) -> (Arc<DriverHandle>, mpsc::UnboundedReceiver<DriverCmd>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let driver = Arc::new(DriverHandle {
            tx,
            stop: CancellationToken::new(),
            reconnect_stop: CancellationToken::new(),
            reconnecting: Arc::new(AtomicUsize::new(0)),
            shutting_down: AtomicBool::new(false),
            join: Mutex::new(join),
        });
        (driver, rx)
    }

    fn make_test_backend(
        driver: Arc<DriverHandle>,
        with_lease: bool,
    ) -> (RpcStoreBackend, Option<Arc<SharedDriverLeases>>) {
        let (leases, lease) = if with_lease {
            let (shared, lease) = SharedDriverLeases::new_with_lease(&driver);
            (Some(shared), Some(lease))
        } else {
            (None, None)
        };
        let session = Arc::new(RpcStoreSession {
            driver,
            store_id: "s-test".into(),
            backend_name: "test".into(),
            path: None,
            read_only: false,
            mutable_tag_prefixes: Vec::new(),
            hub: Arc::new(PublishHub::default()),
            watch_cancel: CancellationToken::new(),
            siblings: Mutex::new(SiblingCache::default()),
            ensured_tables: Mutex::new(EnsuredTableCache::default()),
        });
        (RpcStoreBackend { session, lease }, leases)
    }

    #[test]
    fn multi_thread_saturated_recv_reply_does_not_starve_unrelated_tasks() {
        const WORKERS: usize = 2;
        for with_lease in [false, true] {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(WORKERS)
                .enable_all()
                .build()
                .unwrap();

            let (driver, drv_rx) = make_test_driver(None);
            drop(drv_rx);

            let (entered_tx, entered_rx) = std_mpsc::channel();
            let mut reply_senders = Vec::with_capacity(WORKERS);
            let mut blocked_handles = Vec::with_capacity(WORKERS);

            for idx in 0..WORKERS {
                let (be, _leases) = make_test_backend(Arc::clone(&driver), with_lease);
                let (rep_tx, rep_rx) = std_mpsc::sync_channel::<usize>(1);
                let entered = entered_tx.clone();
                reply_senders.push(rep_tx);
                blocked_handles.push(rt.spawn(async move {
                    let _ = entered.send(idx);
                    be.recv_reply(rep_rx)
                }));
            }
            drop(entered_tx);

            for _ in 0..WORKERS {
                entered_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("worker task must enter recv_reply");
            }
            // Give spawned tasks a moment to settle inside the blocking channel wait.
            std::thread::sleep(Duration::from_millis(30));

            let (probe_tx, probe_rx) = std_mpsc::sync_channel::<()>(1);
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = probe_tx.send(());
            });

            probe_rx
                .recv_timeout(Duration::from_millis(500))
                .unwrap_or_else(|e| {
                    panic!(
                        "unrelated tokio::spawn task starved while all {WORKERS} workers waited in recv_reply (with_lease={with_lease}): {e}"
                    )
                });

            for (idx, tx) in reply_senders.into_iter().enumerate() {
                tx.send(idx).unwrap();
            }
            for (idx, handle) in blocked_handles.into_iter().enumerate() {
                let val = rt.block_on(handle).unwrap().unwrap();
                assert_eq!(val, idx);
            }
        }
    }

    #[test]
    fn multi_thread_saturated_open_close_shutdown_and_ready_do_not_starve_unrelated_tasks() {
        const WORKERS: usize = 2;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(WORKERS)
            .enable_all()
            .build()
            .unwrap();

        // 1. Saturate all workers in `open_session_on_driver` (`rx.recv()`).
        {
            let (driver, mut drv_rx) = make_test_driver(None);
            let mut handles = Vec::with_capacity(WORKERS);
            for _ in 0..WORKERS {
                let d = Arc::clone(&driver);
                handles.push(rt.spawn(async move {
                    RpcStoreBackend::open_session_on_driver(
                        d,
                        StoreOpenParams { target: "memory".into(), ..Default::default() },
                        None,
                    )
                }));
            }
            let mut pending_replies = Vec::with_capacity(WORKERS);
            for _ in 0..WORKERS {
                let cmd = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), drv_rx.recv())
                        .await
                        .expect("driver must receive Open cmd")
                        .expect("driver channel must stay open")
                });
                match cmd {
                    DriverCmd::Open { reply, .. } => pending_replies.push(reply),
                    _ => panic!("expected DriverCmd::Open"),
                }
            }
            std::thread::sleep(Duration::from_millis(30));

            let (probe_tx, probe_rx) = std_mpsc::sync_channel::<()>(1);
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = probe_tx.send(());
            });
            probe_rx
                .recv_timeout(Duration::from_millis(500))
                .expect("unrelated task starved during saturated open_session_on_driver");

            drop(pending_replies);
            drop(drv_rx);
            for h in handles {
                let res = rt.block_on(h).unwrap();
                assert!(res.is_err());
            }
        }

        // 2. Saturate all workers in `close_store_best_effort` (`rx.recv_timeout(2s)`).
        {
            let (driver, mut drv_rx) = make_test_driver(None);
            let mut handles = Vec::with_capacity(WORKERS);
            for i in 0..WORKERS {
                let d = Arc::clone(&driver);
                handles.push(rt.spawn(async move {
                    d.close_store_best_effort(format!("s-{i}"));
                }));
            }
            let mut pending_replies = Vec::with_capacity(WORKERS);
            for _ in 0..WORKERS {
                let cmd = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), drv_rx.recv())
                        .await
                        .expect("driver must receive Close cmd")
                        .expect("driver channel must stay open")
                });
                match cmd {
                    DriverCmd::Close { reply, .. } => pending_replies.push(reply),
                    _ => panic!("expected DriverCmd::Close"),
                }
            }
            std::thread::sleep(Duration::from_millis(30));

            let (probe_tx, probe_rx) = std_mpsc::sync_channel::<()>(1);
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = probe_tx.send(());
            });
            probe_rx
                .recv_timeout(Duration::from_millis(500))
                .expect("unrelated task starved during saturated close_store_best_effort");

            for rep in pending_replies {
                let _ = rep.send(Ok(()));
            }
            for h in handles {
                rt.block_on(h).unwrap();
            }
        }

        // 3. Saturate all workers in `DriverHandle::shutdown` (`handle.join()`).
        {
            let mut release_txs = Vec::with_capacity(WORKERS);
            let mut handles = Vec::with_capacity(WORKERS);
            let (entered_tx, entered_rx) = std_mpsc::channel();
            for i in 0..WORKERS {
                let (rel_tx, rel_rx) = std_mpsc::sync_channel::<()>(1);
                release_txs.push(rel_tx);
                let join = std::thread::spawn(move || {
                    let _ = rel_rx.recv();
                });
                let (driver, _drv_rx) = make_test_driver(Some(join));
                let entered = entered_tx.clone();
                handles.push(rt.spawn(async move {
                    let _ = entered.send(i);
                    driver.shutdown();
                }));
            }
            drop(entered_tx);
            for _ in 0..WORKERS {
                entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            std::thread::sleep(Duration::from_millis(30));

            let (probe_tx, probe_rx) = std_mpsc::sync_channel::<()>(1);
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = probe_tx.send(());
            });
            probe_rx
                .recv_timeout(Duration::from_millis(500))
                .expect("unrelated task starved during saturated DriverHandle::shutdown");

            for tx in release_txs {
                let _ = tx.send(());
            }
            for h in handles {
                rt.block_on(h).unwrap();
            }
        }

        // 4. Saturate all workers in `spawn_driver_async` (`ready_rx.recv()`).
        {
            let mut release_txs = Vec::with_capacity(WORKERS);
            let mut handles = Vec::with_capacity(WORKERS);
            let (entered_tx, entered_rx) = std_mpsc::channel();
            for i in 0..WORKERS {
                let (rel_tx, rel_rx) = tokio::sync::oneshot::channel::<()>();
                release_txs.push(rel_tx);
                let entered = entered_tx.clone();
                handles.push(rt.spawn(async move {
                    let _ = entered.send(i);
                    spawn_driver_async(
                        move || {
                            Box::pin(async move {
                                let _ = rel_rx.await;
                                Err(ConnectError::other("test abort"))
                            })
                        },
                        None,
                        Arc::new(|| None),
                    )
                }));
            }
            drop(entered_tx);
            for _ in 0..WORKERS {
                entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            std::thread::sleep(Duration::from_millis(30));

            let (probe_tx, probe_rx) = std_mpsc::sync_channel::<()>(1);
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = probe_tx.send(());
            });
            probe_rx
                .recv_timeout(Duration::from_millis(500))
                .expect("unrelated task starved during saturated spawn_driver_async");

            for tx in release_txs {
                let _ = tx.send(());
            }
            for h in handles {
                let res = rt.block_on(h).unwrap();
                assert!(res.is_err());
            }
        }
    }

    #[test]
    fn recv_reply_and_driver_waits_work_across_caller_contexts_fast_path_and_lease_stop() {
        let exercise_backend = |with_lease: bool| {
            let (driver, drv_rx) = make_test_driver(None);
            drop(drv_rx);
            let (be, _leases) = make_test_backend(Arc::clone(&driver), with_lease);

            // Fast path: already-ready reply.
            let (tx, rx) = std_mpsc::sync_channel(1);
            tx.send(42usize).unwrap();
            assert_eq!(be.recv_reply(rx).unwrap(), 42);

            // Fast path: already-disconnected channel preserves exact error string.
            let (tx, rx) = std_mpsc::sync_channel::<usize>(1);
            drop(tx);
            assert_eq!(
                be.recv_reply(rx).unwrap_err(),
                "store rpc driver dropped reply"
            );

            // Blocking path: reply delivered after entering wait.
            let (tx, rx) = std_mpsc::sync_channel(1);
            let sender = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                tx.send(99usize).unwrap();
            });
            assert_eq!(be.recv_reply(rx).unwrap(), 99);
            sender.join().unwrap();
        };

        // 1. CurrentThread Tokio runtime (must NOT panic on block_in_place).
        let ct = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        ct.block_on(async {
            exercise_backend(false);
            exercise_backend(true);

            let (driver, mut drv_rx) = make_test_driver(Some(std::thread::spawn(|| {})));
            let responder = std::thread::spawn(move || {
                if let Some(DriverCmd::Close { reply, .. }) = drv_rx.blocking_recv() {
                    let _ = reply.send(Ok(()));
                }
            });
            driver.close_store_best_effort("s-ct".into());
            responder.join().unwrap();
            driver.shutdown();
        });

        // 2. MultiThread `spawn_blocking` and nested `block_in_place`.
        let mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        mt.block_on(async {
            tokio::task::spawn_blocking(move || {
                exercise_backend(false);
                exercise_backend(true);
            })
            .await
            .unwrap();

            tokio::task::block_in_place(move || {
                exercise_backend(false);
                exercise_backend(true);
            });
        });

        // 3. Plain OS thread (no Tokio runtime).
        std::thread::spawn(move || {
            exercise_backend(false);
            exercise_backend(true);
        })
        .join()
        .unwrap();

        // 4. Lease-stop cancellation while reconnecting preserves exact error string.
        mt.block_on(async {
            let (driver, drv_rx) = make_test_driver(None);
            drop(drv_rx);
            driver.reconnecting.store(1, Ordering::Release);
            let (be, _leases) = make_test_backend(Arc::clone(&driver), true);
            let (_tx, rx) = std_mpsc::sync_channel::<usize>(1);
            let lease_stopper = Arc::new(AtomicBool::new(false));
            let lease_stopper_bg = Arc::clone(&lease_stopper);
            let be = Arc::new(be);
            let be_bg = Arc::clone(&be);
            let cancel_thread = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(25));
                be_bg.cancel_reconnect();
                lease_stopper_bg.store(true, Ordering::Release);
            });
            let err = be.recv_reply(rx).unwrap_err();
            cancel_thread.join().unwrap();
            assert!(lease_stopper.load(Ordering::Acquire));
            assert_eq!(err, "store driver shutting down");
        });
    }

    #[test]
    fn open_sibling_lease_propagates_parent_cancel_reconnect_without_affecting_drop_or_peers() {
        let test_open_res = |store_id: String| StoreOpenResult {
            store_id,
            backend: "test".into(),
            path: None,
            head_seq: 0,
            isolated_edge_kinds: Vec::new(),
            mutable_tag_prefixes: Vec::new(),
        };
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // 1. In-flight `recv_reply` on an `open_sibling` child unblocks promptly on
        //    `parent.cancel_reconnect()` while `driver.is_reconnecting()`, and once `active`
        //    drains to 0, `driver.reconnect_stop` is cancelled with zero double-decrement.
        rt.block_on(async {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                let mut held_replies = Vec::new();
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::OpenSibling { reply, .. } => {
                            let _ = reply.send(Ok(Some(OpenedSibling {
                                opened: test_open_res("s-sib".into()),
                                hub: Arc::new(PublishHub::default()),
                                watch_cancel: CancellationToken::new(),
                            })));
                        }
                        DriverCmd::Read { reply, .. } => {
                            // Keep reply sender alive to simulate a blocked reconnect wait.
                            held_replies.push(reply);
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            let sib_dyn = parent.open_sibling("telemetry.db").unwrap().unwrap();
            assert_eq!(leases.active.load(Ordering::Acquire), 2);

            driver.reconnecting.store(1, Ordering::Release);

            // Spawn an in-flight `read` on the sibling that blocks inside `recv_reply`.
            let sib_for_read = Arc::clone(&sib_dyn);
            let (entered_tx, entered_rx) = std_mpsc::sync_channel::<()>(1);
            let read_handle = std::thread::spawn(move || {
                let _ = entered_tx.send(());
                sib_for_read.read(StoreRead::HeadSeq)
            });
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            std::thread::sleep(Duration::from_millis(25));

            let started = std::time::Instant::now();
            parent.cancel_reconnect();
            let err = read_handle.join().unwrap().unwrap_err();
            assert_eq!(err, "store driver shutting down");
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "sibling recv_reply must unblock within ~20ms poll tick, took {:?}",
                started.elapsed()
            );
            // Idle/released child and parent leave active == 0 and cancel driver reconnect.
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            assert!(driver.reconnect_stop.is_cancelled());
            // Dropping child and parent afterwards must never underflow `active`.
            drop(sib_dyn);
            drop(parent);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            driver.shutdown();
            responder.join().unwrap();
        });

        // 1b. Live-socket RPC after `cancel_reconnect()` (when driver is NOT reconnecting) still
        //     completes cleanly because `cancel_reconnect()` only aborts reconnect waits.
        rt.block_on(async {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::OpenSibling { reply, .. } => {
                            let _ = reply.send(Ok(Some(OpenedSibling {
                                opened: test_open_res("s-live".into()),
                                hub: Arc::new(PublishHub::default()),
                                watch_cancel: CancellationToken::new(),
                            })));
                        }
                        DriverCmd::Read { reply, .. } => {
                            // Delay longer than one 20ms `recv_reply` poll tick while
                            // `driver.is_reconnecting() == false`, then reply cleanly.
                            std::thread::sleep(Duration::from_millis(45));
                            let val = serde_json::to_value(StoreReadResult::HeadSeq(42)).unwrap();
                            let _ = reply.send(Ok(val));
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            // Keep an unrelated peer lease alive so cancelling `parent` does NOT cancel
            // `driver.reconnect_stop` (keeping `driver.is_reconnecting() == false`).
            let peer_lease = UnixDriverLease::try_acquire(&leases).unwrap();
            let sib_live = parent.open_sibling("telemetry.db").unwrap().unwrap();
            parent.cancel_reconnect();
            assert!(!driver.is_reconnecting());
            match sib_live.read(StoreRead::HeadSeq).unwrap() {
                StoreReadResult::HeadSeq(seq) => assert_eq!(seq, 42),
                other => panic!("expected HeadSeq(42), got {other:?}"),
            }
            drop(sib_live);
            drop(parent);
            drop(peer_lease);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            driver.shutdown();
            responder.join().unwrap();
        });

        // 2. Idle held child & grandchild: `parent.cancel_reconnect()` marks both stopped and
        //    releases `active` down to 0 immediately (even if child never calls `recv_reply`),
        //    invoking `driver.cancel_reconnect()` while leaving unrelated peers untouched.
        {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                let mut n = 0usize;
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::OpenSibling { reply, .. } => {
                            n += 1;
                            let _ = reply.send(Ok(Some(OpenedSibling {
                                opened: test_open_res(format!("s-sib-{n}")),
                                hub: Arc::new(PublishHub::default()),
                                watch_cancel: CancellationToken::new(),
                            })));
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            let peer_lease = UnixDriverLease::try_acquire(&leases).unwrap();
            let sib = parent.open_sibling("telemetry.db").unwrap().unwrap();
            let grand = sib.open_sibling("audit.db").unwrap().unwrap();
            assert_eq!(leases.active.load(Ordering::Acquire), 4);

            parent.cancel_reconnect();
            // Peer remains active and healthy; parent + child + grandchild are all released.
            assert_eq!(leases.active.load(Ordering::Acquire), 1);
            assert!(!peer_lease.is_stopped());
            assert!(!driver.reconnect_stop.is_cancelled());
            // Cancelled parent and child reject new `open_sibling` calls.
            assert!(parent.open_sibling("next.db").is_err());
            assert!(sib.open_sibling("next.db").is_err());
            assert!(grand.open_sibling("next.db").is_err());
            // Dropping child, grandchild, and parent leaves peer's single active lease intact.
            drop(grand);
            drop(sib);
            drop(parent);
            assert_eq!(leases.active.load(Ordering::Acquire), 1);
            assert!(!driver.reconnect_stop.is_cancelled());
            // Dropping last peer cancels driver reconnect cleanly.
            drop(peer_lease);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            assert!(driver.reconnect_stop.is_cancelled());
            driver.shutdown();
            responder.join().unwrap();
        }

        // 3. Unidirectional child cancel + parent Drop without cancel:
        //    (a) `child.cancel_reconnect()` leaves `parent` healthy and reconnectable.
        //    (b) Dropping `parent` without calling `parent.cancel_reconnect()` leaves surviving
        //        `open_sibling` child healthy and reconnectable (`active == 1`).
        {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                let mut n = 0usize;
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::OpenSibling { reply, .. } => {
                            n += 1;
                            let _ = reply.send(Ok(Some(OpenedSibling {
                                opened: test_open_res(format!("s-sib-{n}")),
                                hub: Arc::new(PublishHub::default()),
                                watch_cancel: CancellationToken::new(),
                            })));
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            let sib_cancel = parent.open_sibling("telemetry.db").unwrap().unwrap();
            let sib_survive = parent.open_sibling("audit.db").unwrap().unwrap();
            assert_eq!(leases.active.load(Ordering::Acquire), 3);

            sib_cancel.cancel_reconnect();
            assert_eq!(leases.active.load(Ordering::Acquire), 2);
            assert!(!parent.lease.as_ref().unwrap().is_stopped());
            assert!(!driver.reconnect_stop.is_cancelled());
            assert!(sib_cancel.open_sibling("more.db").is_err());
            drop(sib_cancel);
            assert_eq!(leases.active.load(Ordering::Acquire), 2);

            // Parent Drop without explicit cancel must NOT cancel surviving child.
            drop(parent);
            assert_eq!(leases.active.load(Ordering::Acquire), 1);
            assert!(!driver.reconnect_stop.is_cancelled());
            // Surviving child can still open its own sibling (lease not stopped).
            let sib_child = sib_survive.open_sibling("extra.db").unwrap().unwrap();
            assert_eq!(leases.active.load(Ordering::Acquire), 2);
            drop(sib_child);
            drop(sib_survive);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            assert!(driver.reconnect_stop.is_cancelled());
            driver.shutdown();
            responder.join().unwrap();
        }

        // 4. `open_another` remains an independent peer lease (parent cancel does NOT stop it).
        {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::Open { reply, .. } => {
                            let _ = reply.send(Ok((
                                test_open_res("s-another".into()),
                                CancellationToken::new(),
                            )));
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            let another = parent
                .open_another(StoreOpenParams {
                    target: "memory".into(),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(leases.active.load(Ordering::Acquire), 2);
            parent.cancel_reconnect();
            assert_eq!(leases.active.load(Ordering::Acquire), 1);
            assert!(!another.lease.as_ref().unwrap().is_stopped());
            assert!(!driver.reconnect_stop.is_cancelled());
            drop(parent);
            drop(another);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            assert!(driver.reconnect_stop.is_cancelled());
            driver.shutdown();
            responder.join().unwrap();
        }

        // 5. Concurrent `open_sibling` racing `parent.cancel_reconnect()` never leaks `active`
        //    or leaves an uncancelled child after `parent.cancel_reconnect()` returns.
        for _ in 0..64 {
            let (driver, mut drv_rx) = make_test_driver(None);
            let responder = std::thread::spawn(move || {
                let mut n = 0usize;
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::OpenSibling { reply, .. } => {
                            n += 1;
                            let _ = reply.send(Ok(Some(OpenedSibling {
                                opened: test_open_res(format!("s-race-{n}")),
                                hub: Arc::new(PublishHub::default()),
                                watch_cancel: CancellationToken::new(),
                            })));
                        }
                        DriverCmd::Close { reply, .. } => {
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
            });
            let (parent, leases) = make_test_backend(Arc::clone(&driver), true);
            let leases = leases.unwrap();
            let parent = Arc::new(parent);
            let barrier = Arc::new(std::sync::Barrier::new(3));

            let p1 = Arc::clone(&parent);
            let b1 = Arc::clone(&barrier);
            let t_fork = std::thread::spawn(move || {
                b1.wait();
                p1.open_sibling("telemetry.db")
            });

            let p2 = Arc::clone(&parent);
            let b2 = Arc::clone(&barrier);
            let t_cancel = std::thread::spawn(move || {
                b2.wait();
                p2.cancel_reconnect();
            });

            barrier.wait();
            let sib_res = t_fork.join().unwrap();
            t_cancel.join().unwrap();

            // Whether `open_sibling` succeeded before cancel or errored after cancel,
            // every returned sibling must already be cancelled and `active` must be 0.
            if let Ok(Some(sib)) = sib_res {
                assert!(
                    sib.open_sibling("after-race.db").is_err(),
                    "child returned from racing open_sibling must be cancelled"
                );
                assert_eq!(leases.active.load(Ordering::Acquire), 0);
                assert!(driver.reconnect_stop.is_cancelled());
                drop(sib);
            }
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            assert!(driver.reconnect_stop.is_cancelled());
            drop(parent);
            assert_eq!(leases.active.load(Ordering::Acquire), 0);
            driver.shutdown();
            responder.join().unwrap();
        }
    }

    #[test]
    fn driver_handle_drop_shutdown_unwinding_and_self_join_are_safe() {
        // 1. Self-join safety: dropping a DriverHandle on its own driver thread must not panic or deadlock.
        let (slot_tx, slot_rx) = std_mpsc::sync_channel::<Arc<DriverHandle>>(1);
        let (done_tx, done_rx) = std_mpsc::sync_channel::<()>(1);
        let driver_thread = std::thread::spawn(move || {
            let driver = slot_rx.recv().unwrap();
            drop(driver);
            let _ = done_tx.send(());
        });
        let (driver, drv_rx) = make_test_driver(Some(driver_thread));
        drop(drv_rx);
        slot_tx.send(driver).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("self-drop on driver thread must complete without self-join deadlock");

        // 2. Shutdown drops `self.join` mutex before joining so concurrent callers do not block on the lock.
        let (rel_tx, rel_rx) = std_mpsc::sync_channel::<()>(1);
        let (joining_tx, joining_rx) = std_mpsc::sync_channel::<()>(1);
        let join = std::thread::spawn(move || {
            let _ = rel_rx.recv();
        });
        let (driver, drv_rx) = make_test_driver(Some(join));
        drop(drv_rx);
        let driver_t1 = Arc::clone(&driver);
        let t1 = std::thread::spawn(move || {
            let _ = joining_tx.send(());
            driver_t1.shutdown();
        });
        joining_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let (t2_done_tx, t2_done_rx) = std_mpsc::sync_channel::<()>(1);
        let driver_t2 = Arc::clone(&driver);
        let t2 = std::thread::spawn(move || {
            driver_t2.shutdown();
            let _ = t2_done_tx.send(());
        });
        t2_done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("concurrent shutdown must not block on self.join mutex while joining");
        let _ = rel_tx.send(());
        t1.join().unwrap();
        t2.join().unwrap();

        // 3. Dropping RpcStoreSession (close_store_best_effort) and DriverHandle (shutdown)
        // during panic unwinding on MultiThread and CurrentThread.
        let run_unwind_drop = |hold_sibling_driver: bool| {
            let (drv_tx, mut drv_rx) = mpsc::unbounded_channel();
            let closed = Arc::new(AtomicBool::new(false));
            let closed_bg = Arc::clone(&closed);
            let exited = Arc::new(AtomicBool::new(false));
            let exited_bg = Arc::clone(&exited);
            let join = std::thread::spawn(move || {
                while let Some(cmd) = drv_rx.blocking_recv() {
                    match cmd {
                        DriverCmd::Close { reply, .. } => {
                            closed_bg.store(true, Ordering::Release);
                            let _ = reply.send(Ok(()));
                        }
                        DriverCmd::Shutdown => break,
                        _ => {}
                    }
                }
                exited_bg.store(true, Ordering::Release);
            });
            let driver = Arc::new(DriverHandle {
                tx: drv_tx,
                stop: CancellationToken::new(),
                reconnect_stop: CancellationToken::new(),
                reconnecting: Arc::new(AtomicUsize::new(0)),
                shutting_down: AtomicBool::new(false),
                join: Mutex::new(Some(join)),
            });
            let sibling = hold_sibling_driver.then(|| Arc::clone(&driver));
            let (be, _leases) = make_test_backend(driver, false);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _keep = be;
                panic!("intentional unwind to test Drop");
            }));
            assert!(res.is_err());
            if hold_sibling_driver {
                assert!(closed.load(Ordering::Acquire));
                drop(sibling);
            }
            assert!(exited.load(Ordering::Acquire));
        };

        let mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mt_handle = mt.spawn(async move {
            run_unwind_drop(false);
            run_unwind_drop(true);
        });
        mt.block_on(mt_handle).unwrap();

        let ct = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        ct.block_on(async move {
            run_unwind_drop(false);
            run_unwind_drop(true);
        });
    }

    struct DuplexStoreServer {
        peer: RpcPeer,
        shutdown: CancellationToken,
        task: tokio::task::JoinHandle<()>,
        closed_ids: Arc<Mutex<Vec<String>>>,
        opened_ids: Arc<Mutex<Vec<String>>>,
        watch_ended_ids: Arc<Mutex<Vec<String>>>,
        slow_entered: Arc<tokio::sync::Notify>,
        slow_release: Arc<tokio::sync::Notify>,
    }

    async fn spawn_duplex_store_server(
        id_prefix: &'static str,
        kill_on_open: bool,
    ) -> DuplexStoreServer {
        let slow_entered = Arc::new(tokio::sync::Notify::new());
        let slow_release = Arc::new(tokio::sync::Notify::new());
        let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let opened_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let watch_ended_ids = Arc::new(Mutex::new(Vec::<String>::new()));

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (server_r, server_w) = tokio::io::split(server_io);
        let shutdown = CancellationToken::new();

        let mut reg = RpcRegistry::new();
        let stores = Arc::new(Mutex::new(HashMap::<String, Arc<MemoryBackend>>::new()));
        let next_id = Arc::new(AtomicU64::new(1));

        reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
            Ok(HelloReply {
                rpc_version: RPC_VERSION,
                name: Some("test-store".into()),
                version: Some("0.1.0".into()),
                methods: store_methods(),
                ..Default::default()
            })
        })
        .unwrap();
        reg.register_notify(METHOD_PLUGIN_SHUTDOWN, |_v: serde_json::Value| async move {
            Ok(())
        })
        .unwrap();

        let stores_open = Arc::clone(&stores);
        let next_open = Arc::clone(&next_id);
        let opened_srv = Arc::clone(&opened_ids);
        let entered_srv = Arc::clone(&slow_entered);
        let release_srv = Arc::clone(&slow_release);
        let kill_shutdown = shutdown.clone();
        reg.register_rpc(METHOD_STORE_OPEN, move |p: StoreOpenParams| {
            let stores_open = Arc::clone(&stores_open);
            let next_open = Arc::clone(&next_open);
            let opened_srv = Arc::clone(&opened_srv);
            let entered_srv = Arc::clone(&entered_srv);
            let release_srv = Arc::clone(&release_srv);
            let kill_shutdown = kill_shutdown.clone();
            async move {
                if kill_on_open {
                    entered_srv.notify_one();
                    kill_shutdown.cancel();
                    std::future::pending::<()>().await;
                }
                if p.target == "forbidden" {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "store open denied by policy",
                    ));
                }
                if p.target == "slow-open" {
                    entered_srv.notify_one();
                    release_srv.notified().await;
                }
                let id = format!(
                    "{id_prefix}-{}",
                    next_open.fetch_add(1, Ordering::Relaxed)
                );
                stores_open
                    .lock()
                    .unwrap()
                    .insert(id.clone(), Arc::new(MemoryBackend::new()));
                opened_srv.lock().unwrap().push(id.clone());
                Ok(StoreOpenResult {
                    store_id: id,
                    backend: "test".into(),
                    path: None,
                    head_seq: 0,
                    isolated_edge_kinds: Vec::new(),
                    mutable_tag_prefixes: Vec::new(),
                })
            }
        })
        .unwrap();

        let stores_read = Arc::clone(&stores);
        reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
            let stores_read = Arc::clone(&stores_read);
            async move {
                let be = stores_read
                    .lock()
                    .unwrap()
                    .get(&p.store_id)
                    .cloned()
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::NotFound,
                            format!("unknown store_id '{}'", p.store_id),
                        )
                    })?;
                be.read(p.req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .unwrap();

        let stores_commit = Arc::clone(&stores);
        reg.register_rpc(METHOD_STORE_COMMIT, move |p: StoreCommitParams| {
            let stores_commit = Arc::clone(&stores_commit);
            async move {
                let be = stores_commit
                    .lock()
                    .unwrap()
                    .get(&p.store_id)
                    .cloned()
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::NotFound,
                            format!("unknown store_id '{}'", p.store_id),
                        )
                    })?;
                be.commit(&p.preconditions, &p.ops)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
        })
        .unwrap();

        let stores_ensure = Arc::clone(&stores);
        reg.register_rpc(METHOD_STORE_ENSURE_TABLE, move |p: StoreEnsureTableParams| {
            let stores_ensure = Arc::clone(&stores_ensure);
            async move {
                let be = stores_ensure
                    .lock()
                    .unwrap()
                    .get(&p.store_id)
                    .cloned()
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::NotFound,
                            format!("unknown store_id '{}'", p.store_id),
                        )
                    })?;
                be.ensure_table_spec(&p.spec)
                    .map(|()| StoreOkResult { ok: true })
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .unwrap();

        let stores_close = Arc::clone(&stores);
        let closed_srv = Arc::clone(&closed_ids);
        reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
            let stores_close = Arc::clone(&stores_close);
            let closed_srv = Arc::clone(&closed_srv);
            async move {
                closed_srv.lock().unwrap().push(p.store_id.clone());
                let removed = stores_close.lock().unwrap().remove(&p.store_id).is_some();
                Ok(StoreCloseResult { closed: removed })
            }
        })
        .unwrap();

        let watch_ended_srv = Arc::clone(&watch_ended_ids);
        reg.register_stream(
            METHOD_STORE_WATCH,
            move |p: StoreWatchParams,
                  _sink: RpcChunkSink<StoreEvent>,
                  cancel: CancellationToken| {
                let watch_ended_srv = Arc::clone(&watch_ended_srv);
                async move {
                    cancel.cancelled().await;
                    watch_ended_srv.lock().unwrap().push(p.store_id);
                    Ok(StoreWatchEnded {
                        last_seq: 0,
                        stopped: "cancelled".into(),
                    })
                }
            },
        )
        .unwrap();

        let sd_srv = shutdown.clone();
        let task = tokio::spawn(async move {
            let _ = RpcPeer::serve(BufReader::new(server_r), server_w, reg, Some(sd_srv)).await;
        });

        let peer = RpcPeer::spawn(BufReader::new(client_r), client_w, RpcRegistry::new());
        handshake_peer(&peer, None).await.unwrap();

        DuplexStoreServer {
            peer,
            shutdown,
            task,
            closed_ids,
            opened_ids,
            watch_ended_ids,
            slow_entered,
            slow_release,
        }
    }

    async fn hub_is_closed(hub: &PublishHub) -> bool {
        let mut sub = hub.subscribe(&[], true);
        tokio::time::timeout(Duration::from_millis(50), sub.recv())
            .await
            .ok()
            .is_some_and(|v| v.is_none())
    }

    #[tokio::test]
    async fn driver_open_does_not_hol_block_concurrent_commands_and_inserts_before_reply() {
        let srv = spawn_duplex_store_server("s", false).await;
        let (tx, rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let drv_task = tokio::spawn(driver_loop(
            srv.peer.clone(),
            None,
            None,
            Arc::new(|| None),
            rx,
            DriverLifecycle {
                stop: stop.clone(),
                reconnect_stop: CancellationToken::new(),
                reconnecting: Arc::new(AtomicUsize::new(0)),
            },
        ));

        // Open primary store and a second store that we will close while open#2 is stalled.
        let open_store = |target: &str, hub: Arc<PublishHub>| {
            let (reply, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams {
                    target: target.into(),
                    ..Default::default()
                },
                watch_filter: None,
                hub,
                reply,
            })
            .unwrap();
            open_rx
        };

        let rx1 = open_store("memory", Arc::new(PublishHub::default()));
        let (s1, _c1) = tokio::task::spawn_blocking(move || rx1.recv().unwrap())
            .await
            .unwrap()
            .unwrap();

        let rx_close_target = open_store("memory", Arc::new(PublishHub::default()));
        let (s_closable, _c_closable) =
            tokio::task::spawn_blocking(move || rx_close_target.recv().unwrap())
                .await
                .unwrap()
                .unwrap();

        // Dispatch slow store/open#2 and wait for it to reach the server barrier.
        let slow_hub = Arc::new(PublishHub::default());
        let slow_rx = open_store("slow-open", Arc::clone(&slow_hub));
        tokio::time::timeout(Duration::from_secs(2), srv.slow_entered.notified())
            .await
            .expect("server must receive slow store/open#2");

        // While store/open#2 is blocked, Read, Commit, fast Open#3, Close, and rejected Open
        // must all complete without waiting for store/open#2.
        let (read_tx, read_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::Read {
            store_id: s1.store_id.clone(),
            params: serde_json::to_value(StoreReadParams {
                store_id: s1.store_id.clone(),
                req: StoreRead::HeadSeq,
            })
            .unwrap(),
            reply: read_tx,
        })
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || read_rx.recv().unwrap()),
        )
        .await
        .expect("DriverCmd::Read must not be HOL-blocked by in-flight Open")
        .unwrap()
        .unwrap();

        let (commit_tx, commit_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::Commit {
            params: StoreCommitParams {
                store_id: s1.store_id.clone(),
                ops: vec![CommitOp::PutNode {
                    id: Some("n-hol".into()),
                    tags: vec!["test".into()],
                    owner: "agent:test".into(),
                    body: serde_json::json!({"ok": true}),
                }],
                ..Default::default()
            },
            reply: commit_tx,
        })
        .unwrap();
        let committed = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || commit_rx.recv().unwrap()),
        )
        .await
        .expect("DriverCmd::Commit must not be HOL-blocked by in-flight Open")
        .unwrap()
        .unwrap();
        assert!(committed.head_seq >= 1);

        let fast_rx = open_store("fast-open", Arc::new(PublishHub::default()));
        let (s_fast, _c_fast) = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || fast_rx.recv().unwrap()),
        )
        .await
        .expect("fast DriverCmd::Open#3 must not be HOL-blocked by slow Open#2")
        .unwrap()
        .unwrap();
        assert_ne!(s_fast.store_id, s1.store_id);

        let (close_tx, close_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::Close {
            store_id: s_closable.store_id.clone(),
            reply: close_tx,
        })
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || close_rx.recv().unwrap()),
        )
        .await
        .expect("DriverCmd::Close must not be HOL-blocked by slow Open#2")
        .unwrap()
        .unwrap();

        // Auth/permission rejection stays ConnectError::other (disconnected == false).
        let forbidden_hub = Arc::new(PublishHub::default());
        let forbidden_rx = open_store("forbidden", Arc::clone(&forbidden_hub));
        let forbidden_err = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || forbidden_rx.recv().unwrap()),
        )
        .await
        .expect("forbidden DriverCmd::Open must not be HOL-blocked")
        .unwrap()
        .unwrap_err();
        assert!(
            !forbidden_err.disconnected,
            "Forbidden RPC error must stay ConnectError::other, got: {forbidden_err:?}"
        );
        assert!(hub_is_closed(&forbidden_hub).await);

        // Confirm slow open#2 is still pending until released.
        assert!(matches!(
            slow_rx.try_recv(),
            Err(std_mpsc::TryRecvError::Empty)
        ));

        // Release slow open#2; once reply arrives, TrackedStore must already be in conn.stores.
        srv.slow_release.notify_one();
        let (slow_opened, slow_cancel) = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || slow_rx.recv().unwrap()),
        )
        .await
        .expect("slow Open#2 must finish once released")
        .unwrap()
        .unwrap();

        // Immediately issue EnsureTable, Read, and Close on the newly opened store_id.
        let (ens_tx, ens_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::EnsureTable {
            params: StoreEnsureTableParams {
                store_id: slow_opened.store_id.clone(),
                spec: TableSpec::new(
                    "custom_items",
                    "id",
                    vec![crate::orm::ColSpec::new("id", crate::orm::ColType::Text)],
                ),
            },
            reply: ens_tx,
        })
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || ens_rx.recv().unwrap()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();

        let (rd2_tx, rd2_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::Read {
            store_id: slow_opened.store_id.clone(),
            params: serde_json::to_value(StoreReadParams {
                store_id: slow_opened.store_id.clone(),
                req: StoreRead::HeadSeq,
            })
            .unwrap(),
            reply: rd2_tx,
        })
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || rd2_rx.recv().unwrap()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();

        let (cl2_tx, cl2_rx) = std_mpsc::sync_channel(1);
        tx.send(DriverCmd::Close {
            store_id: slow_opened.store_id.clone(),
            reply: cl2_tx,
        })
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(move || cl2_rx.recv().unwrap()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert!(
            slow_cancel.is_cancelled(),
            "immediate Close must find TrackedStore already inserted before Open replied"
        );
        assert!(hub_is_closed(&slow_hub).await);

        let _ = tx.send(DriverCmd::Shutdown);
        stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), drv_task).await;
        srv.shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv.task).await;
    }

    #[tokio::test]
    async fn driver_open_arms_idle_reconnect_after_success_and_fast_fails_dying_initial_peer() {
        // Part A: After initial DriverCmd::Open succeeds on an otherwise idle reconnectable
        // driver, closing the peer triggers reconnect_from promptly via stores_changed.
        {
            let srv_a = spawn_duplex_store_server("a", false).await;
            let reconnect_calls = Arc::new(AtomicUsize::new(0));
            let reconnect_calls_fn = Arc::clone(&reconnect_calls);
            let srv_b_slot: Arc<Mutex<Option<DuplexStoreServer>>> = Arc::new(Mutex::new(None));
            let srv_b_slot_fn = Arc::clone(&srv_b_slot);
            let reopened_notify = Arc::new(tokio::sync::Notify::new());
            let reopened_notify_fn = Arc::clone(&reopened_notify);

            let reconnect: ReconnectFn = Arc::new(move || {
                let calls = Arc::clone(&reconnect_calls_fn);
                let slot = Arc::clone(&srv_b_slot_fn);
                let notify = Arc::clone(&reopened_notify_fn);
                Box::pin(async move {
                    let n = calls.fetch_add(1, Ordering::AcqRel);
                    if n > 0 {
                        return Err(ConnectError::disconnected("single test reconnect only"));
                    }
                    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
                    let (client_r, client_w) = tokio::io::split(client_io);
                    let (server_r, server_w) = tokio::io::split(server_io);
                    let shutdown = CancellationToken::new();
                    let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let opened_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let watch_ended_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let opened_srv = Arc::clone(&opened_ids);
                    let mut reg = RpcRegistry::new();
                    reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
                        Ok(HelloReply {
                            rpc_version: RPC_VERSION,
                            name: Some("test-store-b".into()),
                            version: Some("0.1.0".into()),
                            methods: store_methods(),
                            ..Default::default()
                        })
                    })
                    .unwrap();
                    reg.register_notify(
                        METHOD_PLUGIN_SHUTDOWN,
                        |_v: serde_json::Value| async move { Ok(()) },
                    )
                    .unwrap();
                    let notify_open = Arc::clone(&notify);
                    reg.register_rpc(METHOD_STORE_OPEN, move |_p: StoreOpenParams| {
                        let opened_srv = Arc::clone(&opened_srv);
                        let notify_open = Arc::clone(&notify_open);
                        async move {
                            let id = "b-reopened-1".to_string();
                            opened_srv.lock().unwrap().push(id.clone());
                            notify_open.notify_one();
                            Ok(StoreOpenResult {
                                store_id: id,
                                backend: "test".into(),
                                path: None,
                                head_seq: 0,
                                isolated_edge_kinds: Vec::new(),
                                mutable_tag_prefixes: Vec::new(),
                            })
                        }
                    })
                    .unwrap();
                    reg.register_stream(
                        METHOD_STORE_WATCH,
                        move |_p: StoreWatchParams,
                              _sink: RpcChunkSink<StoreEvent>,
                              cancel: CancellationToken| async move {
                            cancel.cancelled().await;
                            Ok(StoreWatchEnded {
                                last_seq: 0,
                                stopped: "cancelled".into(),
                            })
                        },
                    )
                    .unwrap();
                    let sd = shutdown.clone();
                    let task = tokio::spawn(async move {
                        let _ =
                            RpcPeer::serve(BufReader::new(server_r), server_w, reg, Some(sd)).await;
                    });
                    let peer = RpcPeer::spawn(BufReader::new(client_r), client_w, RpcRegistry::new());
                    *slot.lock().unwrap() = Some(DuplexStoreServer {
                        peer: peer.clone(),
                        shutdown,
                        task,
                        closed_ids,
                        opened_ids,
                        watch_ended_ids,
                        slow_entered: Arc::new(tokio::sync::Notify::new()),
                        slow_release: Arc::new(tokio::sync::Notify::new()),
                    });
                    Ok((peer, None))
                })
            });

            let (tx, rx) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let drv_task = tokio::spawn(driver_loop(
                srv_a.peer.clone(),
                None,
                Some(reconnect),
                Arc::new(|| None),
                rx,
                DriverLifecycle {
                    stop: stop.clone(),
                    reconnect_stop: CancellationToken::new(),
                    reconnecting: Arc::new(AtomicUsize::new(0)),
                },
            ));

            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams {
                    target: "memory".into(),
                    ..Default::default()
                },
                watch_filter: None,
                hub: Arc::new(PublishHub::default()),
                reply: open_tx,
            })
            .unwrap();
            let (_opened, _cancel) =
                tokio::task::spawn_blocking(move || open_rx.recv().unwrap())
                    .await
                    .unwrap()
                    .unwrap();

            // Send zero subsequent DriverCmds; close peer A and confirm prompt reconnect.
            srv_a.shutdown.cancel();
            srv_a.peer.close();
            tokio::time::timeout(Duration::from_secs(2), reopened_notify.notified())
                .await
                .expect("idle reconnectable driver must arm wait_closed after initial Open succeeds");
            assert_eq!(reconnect_calls.load(Ordering::Acquire), 1);

            let _ = tx.send(DriverCmd::Shutdown);
            stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), drv_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_a.task).await;
            let srv_b = srv_b_slot.lock().unwrap().take();
            if let Some(srv_b) = srv_b {
                srv_b.shutdown.cancel();
                let _ = tokio::time::timeout(Duration::from_secs(2), srv_b.task).await;
            }
        }

        // Part B: If the peer dies while initial DriverCmd::Open is still in flight (stores empty),
        // has_stores stays false and Open fails fast with ConnectError::disconnected without
        // entering reconnect_from.
        {
            let srv = spawn_duplex_store_server("dying", true).await;
            let reconnect_calls = Arc::new(AtomicUsize::new(0));
            let reconnect_calls_fn = Arc::clone(&reconnect_calls);
            let reconnect: ReconnectFn = Arc::new(move || {
                let calls = Arc::clone(&reconnect_calls_fn);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::AcqRel);
                    Err(ConnectError::disconnected("should not reconnect on empty stores"))
                })
            });

            let (tx, rx) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let drv_task = tokio::spawn(driver_loop(
                srv.peer.clone(),
                None,
                Some(reconnect),
                Arc::new(|| None),
                rx,
                DriverLifecycle {
                    stop: stop.clone(),
                    reconnect_stop: CancellationToken::new(),
                    reconnecting: Arc::new(AtomicUsize::new(0)),
                },
            ));

            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams {
                    target: "memory".into(),
                    ..Default::default()
                },
                watch_filter: None,
                hub: Arc::clone(&hub),
                reply: open_tx,
            })
            .unwrap();

            let err = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::task::spawn_blocking(move || open_rx.recv().unwrap()),
            )
            .await
            .expect("dying-peer initial Open must fail fast without waiting on reconnect_from")
            .unwrap()
            .unwrap_err();
            assert!(
                err.disconnected,
                "dying-peer initial Open must report ConnectError::disconnected, got: {err:?}"
            );
            assert_eq!(
                reconnect_calls.load(Ordering::Acquire),
                0,
                "reconnect_from must not be entered while stores is empty"
            );
            assert!(hub_is_closed(&hub).await);

            let _ = tx.send(DriverCmd::Shutdown);
            stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), drv_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), srv.task).await;
        }
    }

    #[tokio::test]
    async fn driver_open_shutdown_and_dropped_reply_exit_promptly_and_clean_up_orphans() {
        // Part A & B: DriverCmd::Shutdown and stop.cancel() exit driver_loop promptly without
        // waiting on an in-flight store/open, closing hub and returning ConnectError::disconnected.
        for use_shutdown_cmd in [true, false] {
            let srv = spawn_duplex_store_server("sd", false).await;
            let (tx, rx) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let drv_task = tokio::spawn(driver_loop(
                srv.peer.clone(),
                None,
                None,
                Arc::new(|| None),
                rx,
                DriverLifecycle {
                    stop: stop.clone(),
                    reconnect_stop: CancellationToken::new(),
                    reconnecting: Arc::new(AtomicUsize::new(0)),
                },
            ));

            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams {
                    target: "slow-open".into(),
                    ..Default::default()
                },
                watch_filter: None,
                hub: Arc::clone(&hub),
                reply: open_tx,
            })
            .unwrap();
            tokio::time::timeout(Duration::from_secs(2), srv.slow_entered.notified())
                .await
                .expect("server must receive slow store/open");

            if use_shutdown_cmd {
                tx.send(DriverCmd::Shutdown).unwrap();
            } else {
                stop.cancel();
            }

            tokio::time::timeout(Duration::from_secs(1), drv_task)
                .await
                .expect("driver_loop must exit immediately without waiting for in-flight Open")
                .unwrap();

            let err = tokio::time::timeout(
                Duration::from_secs(1),
                tokio::task::spawn_blocking(move || open_rx.recv().unwrap()),
            )
            .await
            .expect("in-flight Open must receive disconnected error on driver shutdown")
            .unwrap()
            .unwrap_err();
            assert!(
                err.disconnected,
                "shutdown error must be ConnectError::disconnected (use_shutdown_cmd={use_shutdown_cmd}), got: {err:?}"
            );
            assert!(hub_is_closed(&hub).await);

            srv.slow_release.notify_waiters();
            srv.shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv.task).await;
        }

        // Part C: Dropped reply receiver removes TrackedStore, cancels watch, closes hub, and
        // sends best-effort METHOD_STORE_CLOSE.
        {
            let srv = spawn_duplex_store_server("drop", false).await;
            let (tx, rx) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let drv_task = tokio::spawn(driver_loop(
                srv.peer.clone(),
                None,
                None,
                Arc::new(|| None),
                rx,
                DriverLifecycle {
                    stop: stop.clone(),
                    reconnect_stop: CancellationToken::new(),
                    reconnecting: Arc::new(AtomicUsize::new(0)),
                },
            ));

            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tx.send(DriverCmd::Open {
                params: StoreOpenParams {
                    target: "slow-open".into(),
                    ..Default::default()
                },
                watch_filter: None,
                hub: Arc::clone(&hub),
                reply: open_tx,
            })
            .unwrap();
            tokio::time::timeout(Duration::from_secs(2), srv.slow_entered.notified())
                .await
                .expect("server must receive slow store/open");

            drop(open_rx);
            srv.slow_release.notify_one();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if srv.closed_ids.lock().unwrap().iter().any(|id| id == "drop-1") {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "expected server store/close for orphaned drop-1, closed={:?}",
                    *srv.closed_ids.lock().unwrap()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let watch_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if srv
                    .watch_ended_ids
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|id| id == "drop-1")
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < watch_deadline,
                    "expected store/watch cancellation for orphaned drop-1"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(hub_is_closed(&hub).await);

            let _ = tx.send(DriverCmd::Shutdown);
            stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), drv_task).await;
            srv.shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv.task).await;
        }

        // Part D: When stop.cancel() fires while open_with_watch is blocked and open_with_watch
        // later resolves Ok on a still-live peer, run_driver_open cancels watch_cancel, closes
        // hub, sends METHOD_STORE_CLOSE best-effort, leaves conn.stores empty, and replies
        // Err(ConnectError::disconnected).
        {
            let srv = spawn_duplex_store_server("stopok", false).await;
            let stop = CancellationToken::new();
            let conn = Arc::new(DriverConn {
                peer: RwLock::new((0, srv.peer.clone())),
                stores: tokio::sync::Mutex::new(HashMap::new()),
                stores_changed: Arc::new(tokio::sync::Notify::new()),
                reconnect_lock: tokio::sync::Mutex::new(()),
                reconnect: None,
                auth_fn: Arc::new(|| None),
                stop: stop.clone(),
                reconnect_stop: CancellationToken::new(),
                reconnecting: Arc::new(AtomicUsize::new(0)),
            });
            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            let open_task = tokio::spawn(run_driver_open(
                Arc::clone(&conn),
                StoreOpenParams {
                    target: "slow-open".into(),
                    ..Default::default()
                },
                None,
                Arc::clone(&hub),
                open_tx,
                false,
            ));

            tokio::time::timeout(Duration::from_secs(2), srv.slow_entered.notified())
                .await
                .expect("server must receive slow store/open");
            stop.cancel();
            srv.slow_release.notify_one();

            tokio::time::timeout(Duration::from_secs(2), open_task)
                .await
                .expect("run_driver_open must finish after release")
                .unwrap();

            let err = open_rx.recv().unwrap().unwrap_err();
            assert!(
                err.disconnected,
                "post-stop Ok open must return ConnectError::disconnected, got: {err:?}"
            );
            assert!(conn.stores.lock().await.is_empty());
            assert!(hub_is_closed(&hub).await);
            assert!(
                srv.closed_ids.lock().unwrap().iter().any(|id| id == "stopok-1"),
                "expected best-effort METHOD_STORE_CLOSE for stopok-1, closed={:?}",
                *srv.closed_ids.lock().unwrap()
            );
            let watch_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if srv
                    .watch_ended_ids
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|id| id == "stopok-1")
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < watch_deadline,
                    "expected store/watch cancellation for stopok-1"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            srv.shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv.task).await;
        }
    }

    #[tokio::test]
    async fn driver_open_concurrent_reconnect_epoch_change_and_lock_order() {
        // Part A: Concurrent reconnect_from advancing peer epoch while open_with_watch is in
        // flight on the old peer (and holding conn.stores during reopen) must not deadlock,
        // must cancel/close the stale-epoch store on the old peer without inserting it, and
        // must reopen on the fresh peer while keeping hub open.
        {
            let srv_a = spawn_duplex_store_server("old", false).await;
            let srv_b_entered = Arc::new(tokio::sync::Notify::new());
            let srv_b_release = Arc::new(tokio::sync::Notify::new());
            let srv_b_entered_fn = Arc::clone(&srv_b_entered);
            let srv_b_release_fn = Arc::clone(&srv_b_release);
            let srv_b_slot: Arc<Mutex<Option<DuplexStoreServer>>> = Arc::new(Mutex::new(None));
            let srv_b_slot_fn = Arc::clone(&srv_b_slot);

            let reconnect: ReconnectFn = Arc::new(move || {
                let entered = Arc::clone(&srv_b_entered_fn);
                let release = Arc::clone(&srv_b_release_fn);
                let slot = Arc::clone(&srv_b_slot_fn);
                Box::pin(async move {
                    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
                    let (client_r, client_w) = tokio::io::split(client_io);
                    let (server_r, server_w) = tokio::io::split(server_io);
                    let shutdown = CancellationToken::new();
                    let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let opened_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let watch_ended_ids = Arc::new(Mutex::new(Vec::<String>::new()));
                    let stores = Arc::new(Mutex::new(HashMap::<String, Arc<MemoryBackend>>::new()));
                    let next_id = Arc::new(AtomicU64::new(1));
                    let mut reg = RpcRegistry::new();

                    reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
                        Ok(HelloReply {
                            rpc_version: RPC_VERSION,
                            name: Some("test-store-new".into()),
                            version: Some("0.1.0".into()),
                            methods: store_methods(),
                            ..Default::default()
                        })
                    })
                    .unwrap();
                    reg.register_notify(
                        METHOD_PLUGIN_SHUTDOWN,
                        |_v: serde_json::Value| async move { Ok(()) },
                    )
                    .unwrap();

                    let stores_open = Arc::clone(&stores);
                    let next_open = Arc::clone(&next_id);
                    let opened_srv = Arc::clone(&opened_ids);
                    reg.register_rpc(METHOD_STORE_OPEN, move |p: StoreOpenParams| {
                        let stores_open = Arc::clone(&stores_open);
                        let next_open = Arc::clone(&next_open);
                        let opened_srv = Arc::clone(&opened_srv);
                        let entered = Arc::clone(&entered);
                        let release = Arc::clone(&release);
                        async move {
                            if p.target == "existing-primary" {
                                entered.notify_one();
                                release.notified().await;
                            }
                            let id = format!("new-{}", next_open.fetch_add(1, Ordering::Relaxed));
                            stores_open
                                .lock()
                                .unwrap()
                                .insert(id.clone(), Arc::new(MemoryBackend::new()));
                            opened_srv.lock().unwrap().push(id.clone());
                            Ok(StoreOpenResult {
                                store_id: id,
                                backend: "test".into(),
                                path: None,
                                head_seq: 0,
                                isolated_edge_kinds: Vec::new(),
                                mutable_tag_prefixes: Vec::new(),
                            })
                        }
                    })
                    .unwrap();

                    let stores_read = Arc::clone(&stores);
                    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
                        let stores_read = Arc::clone(&stores_read);
                        async move {
                            let be = stores_read
                                .lock()
                                .unwrap()
                                .get(&p.store_id)
                                .cloned()
                                .ok_or_else(|| {
                                    RpcError::new(
                                        RpcErrorCode::NotFound,
                                        format!("unknown store_id '{}'", p.store_id),
                                    )
                                })?;
                            be.read(p.req)
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                        }
                    })
                    .unwrap();

                    let stores_close = Arc::clone(&stores);
                    let closed_srv = Arc::clone(&closed_ids);
                    reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
                        let stores_close = Arc::clone(&stores_close);
                        let closed_srv = Arc::clone(&closed_srv);
                        async move {
                            closed_srv.lock().unwrap().push(p.store_id.clone());
                            let removed =
                                stores_close.lock().unwrap().remove(&p.store_id).is_some();
                            Ok(StoreCloseResult { closed: removed })
                        }
                    })
                    .unwrap();

                    let watch_srv = Arc::clone(&watch_ended_ids);
                    reg.register_stream(
                        METHOD_STORE_WATCH,
                        move |p: StoreWatchParams,
                              _sink: RpcChunkSink<StoreEvent>,
                              cancel: CancellationToken| {
                            let watch_srv = Arc::clone(&watch_srv);
                            async move {
                                cancel.cancelled().await;
                                watch_srv.lock().unwrap().push(p.store_id);
                                Ok(StoreWatchEnded {
                                    last_seq: 0,
                                    stopped: "cancelled".into(),
                                })
                            }
                        },
                    )
                    .unwrap();

                    let sd = shutdown.clone();
                    let task = tokio::spawn(async move {
                        let _ =
                            RpcPeer::serve(BufReader::new(server_r), server_w, reg, Some(sd)).await;
                    });
                    let peer = RpcPeer::spawn(BufReader::new(client_r), client_w, RpcRegistry::new());
                    *slot.lock().unwrap() = Some(DuplexStoreServer {
                        peer: peer.clone(),
                        shutdown,
                        task,
                        closed_ids,
                        opened_ids,
                        watch_ended_ids,
                        slow_entered: Arc::new(tokio::sync::Notify::new()),
                        slow_release: Arc::new(tokio::sync::Notify::new()),
                    });
                    Ok((peer, None))
                })
            });

            let stop = CancellationToken::new();
            let conn = Arc::new(DriverConn {
                peer: RwLock::new((0, srv_a.peer.clone())),
                stores: tokio::sync::Mutex::new(HashMap::new()),
                stores_changed: Arc::new(tokio::sync::Notify::new()),
                reconnect_lock: tokio::sync::Mutex::new(()),
                reconnect: Some(reconnect),
                auth_fn: Arc::new(|| None),
                stop: stop.clone(),
                reconnect_stop: CancellationToken::new(),
                reconnecting: Arc::new(AtomicUsize::new(0)),
            });

            // Seed an existing tracked store so reconnect_from holds conn.stores across
            // the gated reopen before acquiring conn.peer.write().
            conn.stores.lock().await.insert(
                "primary-logical".into(),
                TrackedStore {
                    params: StoreOpenParams {
                        target: "existing-primary".into(),
                        ..Default::default()
                    },
                    watch_filter: None,
                    sibling_of: None,
                    remote_store_id: "old-primary".into(),
                    hub: Arc::new(PublishHub::default()),
                    last_seq: Arc::new(AtomicU64::new(0)),
                    watch_cancel: CancellationToken::new(),
                    table_specs: Vec::new(),
                },
            );

            // Start slow open on old peer (epoch 0).
            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            let open_task = tokio::spawn(run_driver_open(
                Arc::clone(&conn),
                StoreOpenParams {
                    target: "slow-open".into(),
                    ..Default::default()
                },
                None,
                Arc::clone(&hub),
                open_tx,
                true,
            ));
            tokio::time::timeout(Duration::from_secs(2), srv_a.slow_entered.notified())
                .await
                .expect("old peer must receive slow store/open");

            // Start reconnect_from(0) and wait until it holds conn.stores inside reopen.
            let conn_rec = Arc::clone(&conn);
            let rec_task = tokio::spawn(async move { conn_rec.reconnect_from(0).await });
            tokio::time::timeout(Duration::from_secs(2), srv_b_entered.notified())
                .await
                .expect("reconnect_from must hold conn.stores while reopening primary on new peer");

            // Release old peer's slow open while reconnect_from holds conn.stores, then
            // release reconnect_from so it acquires conn.peer.write() without deadlocking.
            srv_a.slow_release.notify_one();
            tokio::time::sleep(Duration::from_millis(25)).await;
            srv_b_release.notify_one();

            tokio::time::timeout(Duration::from_secs(2), rec_task)
                .await
                .expect("reconnect_from must not deadlock with run_driver_open")
                .unwrap()
                .unwrap();

            tokio::time::timeout(Duration::from_secs(2), open_task)
                .await
                .expect("run_driver_open must finish after epoch retry")
                .unwrap();

            let (opened, _tok) = open_rx.recv().unwrap().unwrap();
            assert!(
                opened.store_id.starts_with("new-"),
                "open must retry onto fresh peer epoch, got {}",
                opened.store_id
            );
            assert!(
                srv_a.opened_ids.lock().unwrap().iter().any(|id| id == "old-1"),
                "old peer must have completed initial open"
            );
            assert!(
                srv_a.closed_ids.lock().unwrap().iter().any(|id| id == "old-1"),
                "stale-epoch store old-1 must be closed on old peer, closed={:?}",
                *srv_a.closed_ids.lock().unwrap()
            );
            let watch_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if srv_a
                    .watch_ended_ids
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|id| id == "old-1")
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < watch_deadline,
                    "stale-epoch watch for old-1 must be cancelled"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            {
                let stores = conn.stores.lock().await;
                assert!(
                    !stores.contains_key("old-1"),
                    "stale-epoch store_id must never be inserted into conn.stores"
                );
                assert!(
                    stores.contains_key(&opened.store_id),
                    "fresh-epoch store_id must be inserted into conn.stores"
                );
            }
            assert!(
                !hub_is_closed(&hub).await,
                "hub must remain open across successful epoch retry"
            );

            stop.cancel();
            srv_a.shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_a.task).await;
            let srv_b = srv_b_slot.lock().unwrap().take();
            if let Some(srv_b) = srv_b {
                srv_b.shutdown.cancel();
                let _ = tokio::time::timeout(Duration::from_secs(2), srv_b.task).await;
            }
        }

        // Part B: Exhausting bounded epoch retries cleans up every stale store, closes hub,
        // leaves conn.stores empty, and replies Err(ConnectError::disconnected).
        {
            let (client_io, server_io) = tokio::io::duplex(256 * 1024);
            let (client_r, client_w) = tokio::io::split(client_io);
            let (server_r, server_w) = tokio::io::split(server_io);
            let shutdown = CancellationToken::new();
            let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
            let opened_ids = Arc::new(Mutex::new(Vec::<String>::new()));
            let stores_srv = Arc::new(Mutex::new(HashMap::<String, Arc<MemoryBackend>>::new()));
            let next_id = Arc::new(AtomicU64::new(1));

            let peer = RpcPeer::spawn(BufReader::new(client_r), client_w, RpcRegistry::new());
            let conn = Arc::new(DriverConn {
                peer: RwLock::new((0, peer.clone())),
                stores: tokio::sync::Mutex::new(HashMap::new()),
                stores_changed: Arc::new(tokio::sync::Notify::new()),
                reconnect_lock: tokio::sync::Mutex::new(()),
                reconnect: Some(Arc::new(|| {
                    Box::pin(async { Err(ConnectError::disconnected("unused")) })
                })),
                auth_fn: Arc::new(|| None),
                stop: CancellationToken::new(),
                reconnect_stop: CancellationToken::new(),
                reconnecting: Arc::new(AtomicUsize::new(0)),
            });

            let mut reg = RpcRegistry::new();
            reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
                Ok(HelloReply {
                    rpc_version: RPC_VERSION,
                    name: Some("test-store-churn".into()),
                    version: Some("0.1.0".into()),
                    methods: store_methods(),
                    ..Default::default()
                })
            })
            .unwrap();
            let conn_open = Arc::clone(&conn);
            let stores_open = Arc::clone(&stores_srv);
            let next_open = Arc::clone(&next_id);
            let opened_open = Arc::clone(&opened_ids);
            reg.register_rpc(METHOD_STORE_OPEN, move |_p: StoreOpenParams| {
                let conn_open = Arc::clone(&conn_open);
                let stores_open = Arc::clone(&stores_open);
                let next_open = Arc::clone(&next_open);
                let opened_open = Arc::clone(&opened_open);
                async move {
                    let id = format!("churn-{}", next_open.fetch_add(1, Ordering::Relaxed));
                    stores_open
                        .lock()
                        .unwrap()
                        .insert(id.clone(), Arc::new(MemoryBackend::new()));
                    opened_open.lock().unwrap().push(id.clone());
                    // Advance epoch on every open to force retry exhaustion.
                    conn_open.peer.write().await.0 += 1;
                    Ok(StoreOpenResult {
                        store_id: id,
                        backend: "test".into(),
                        path: None,
                        head_seq: 0,
                        isolated_edge_kinds: Vec::new(),
                        mutable_tag_prefixes: Vec::new(),
                    })
                }
            })
            .unwrap();
            let stores_read = Arc::clone(&stores_srv);
            reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
                let stores_read = Arc::clone(&stores_read);
                async move {
                    let be = stores_read
                        .lock()
                        .unwrap()
                        .get(&p.store_id)
                        .cloned()
                        .ok_or_else(|| {
                            RpcError::new(
                                RpcErrorCode::NotFound,
                                format!("unknown store_id '{}'", p.store_id),
                            )
                        })?;
                    be.read(p.req)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                }
            })
            .unwrap();
            let stores_close = Arc::clone(&stores_srv);
            let closed_srv = Arc::clone(&closed_ids);
            reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
                let stores_close = Arc::clone(&stores_close);
                let closed_srv = Arc::clone(&closed_srv);
                async move {
                    closed_srv.lock().unwrap().push(p.store_id.clone());
                    let removed = stores_close.lock().unwrap().remove(&p.store_id).is_some();
                    Ok(StoreCloseResult { closed: removed })
                }
            })
            .unwrap();
            reg.register_stream(
                METHOD_STORE_WATCH,
                move |_p: StoreWatchParams,
                      _sink: RpcChunkSink<StoreEvent>,
                      cancel: CancellationToken| async move {
                    cancel.cancelled().await;
                    Ok(StoreWatchEnded {
                        last_seq: 0,
                        stopped: "cancelled".into(),
                    })
                },
            )
            .unwrap();

            let sd = shutdown.clone();
            let srv_task = tokio::spawn(async move {
                let _ = RpcPeer::serve(BufReader::new(server_r), server_w, reg, Some(sd)).await;
            });
            handshake_peer(&peer, None).await.unwrap();

            let hub = Arc::new(PublishHub::default());
            let (open_tx, open_rx) = std_mpsc::sync_channel(1);
            tokio::time::timeout(
                Duration::from_secs(2),
                run_driver_open(
                    Arc::clone(&conn),
                    StoreOpenParams {
                        target: "memory".into(),
                        ..Default::default()
                    },
                    None,
                    Arc::clone(&hub),
                    open_tx,
                    true,
                ),
            )
            .await
            .expect("bounded epoch retry must terminate promptly");

            let err = open_rx.recv().unwrap().unwrap_err();
            assert!(
                err.disconnected,
                "exhausted epoch retries must return ConnectError::disconnected, got: {err:?}"
            );
            assert_eq!(opened_ids.lock().unwrap().len(), MAX_OPEN_EPOCH_RETRIES);
            assert_eq!(closed_ids.lock().unwrap().len(), MAX_OPEN_EPOCH_RETRIES);
            assert!(conn.stores.lock().await.is_empty());
            assert!(hub_is_closed(&hub).await);

            shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }
    }
}
