//! `Store` commit-hook pipeline (`store.commit.before` / `store.commit.after`), read-recording +
//! write-overlay `StateFn`, monotonic non-recursive `after_cursor` replay, non-panicking sync/async
//! commit bridge, and `scoped_state_fn` / `scoped_state_put_fn` adapters.

mod after_loop;
mod state_query;

pub use after_loop::{DEFAULT_AFTER_LOOP_LEASE_TTL_MS, DEFAULT_AFTER_LOOP_POLL_INTERVAL};
use after_loop::{
    apply_store_after_commit, commit_backend_fenced, commit_fenced_as_store,
    has_leader_subscribers, process_after_batch, DistributedAfterLoop, FencedCommitOutcome,
    LeaseFenceGuard,
};
pub use state_query::{store_read_state_fn, store_write_state_fn};
use state_query::{
    exec_edges_state_query, exec_events_state_query, exec_nodes_state_query,
    exec_table_state_query, parse_table_state_query, recording_after_state_fn, TablePkKey,
};

use crate::backend::{
    extend_unique, validate_commit_inputs, validate_edge_kind, Caller, CommitAuthResolver,
    CommitCallerAuth, CommitError, CommitMeta, CommitOp, CommitPrivilege, CommitProvenance,
    CommitResult, Handle, Node, Precondition, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
    OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::orm::{
    EdgeSchema, GraphSchemaHandle, GraphSchemaProvider, GraphSchemaRegistry, NodeSchema, TypedEdge,
    TypedNode,
};
use crate::pipeline::{
    CommitNormalizeContext, CommitNormalizer, CommitNormalizerHandle, CommitValidator,
    CommitValidatorHandle,
};
use crate::policy::{
    format_state_node_id, DeclarativePolicyEngine, ProtectedWrites,
    DECLARATIVE_POLICY_NORMALIZER_NAME, PERMISSION_DENIED_PREFIX, PROTECTED_WRITES_PLUGIN,
};
use crate::plugin_bridge::StoreRuntimeBridge;
use impromptu_core::plugin::ExecPlugins;
use impromptu_core::{matches_event, BoxFut, Context, Event, Input, Output, Plugin, StateFn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};
use tokio::runtime::RuntimeFlavor;
use tokio::sync::{mpsc, Notify, OnceCell};

pub use impromptu_core::state::{
    StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY, EVENT_STORE_COMMIT_BEFORE,
};
pub const DEFAULT_MAX_COMMIT_DEPTH: u32 = 16;
pub const MAX_DISTRIBUTED_BEFORE_RETRIES: usize = 3;

#[derive(Clone)]
pub(crate) struct RootCascade {
    pub pending: Arc<AtomicUsize>,
    pub done: Arc<Notify>,
}

impl RootCascade {
    fn new() -> Self {
        Self {
            pending: Arc::new(AtomicUsize::new(0)),
            done: Arc::new(Notify::new()),
        }
    }

    fn inc(&self) {
        self.pending.fetch_add(1, Ordering::AcqRel);
    }

    fn dec(&self) {
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done.notify_waiters();
        }
    }

    async fn wait_drained(&self) {
        loop {
            let notified = self.done.notified();
            if self.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CommitCallMeta {
    pub depth: u32,
    pub in_before: bool,
    pub root: Option<RootCascade>,
    pub delegated_tags: Vec<String>,
    pub client_op_id: Option<String>,
    pub request_hash: Option<String>,
    pub initiating_principal: Option<String>,
    pub provenance: Option<CommitProvenance>,
    pub caller_privilege: Option<CommitPrivilege>,
    pub wake_verified: bool,
    pub caller_auth: Option<CommitCallerAuth>,
    pub server_now_ms: Option<i64>,
    pub validator_error: Option<Arc<Mutex<Option<CommitError>>>>,
    pub scope_token: Option<crate::policy::ScopeToken>,
    pub(self) lease_fence: Option<LeaseFenceGuard>,
}

impl CommitCallMeta {
    pub(crate) fn apply_commit_meta(&mut self, cm: CommitMeta) {
        if !cm.delegated_tags.is_empty() {
            self.delegated_tags.extend(cm.delegated_tags);
        }
        self.client_op_id = cm.client_op_id;
        self.request_hash = cm.request_hash;
        self.initiating_principal = cm.initiating_principal;
        self.provenance = cm.provenance;
        self.caller_privilege = cm.caller_privilege;
        self.wake_verified = cm.wake_verified;
    }
}

tokio::task_local! {
    static TASK_COMMIT_META: CommitCallMeta;
}

pub(crate) fn current_commit_meta() -> CommitCallMeta {
    TASK_COMMIT_META.try_with(Clone::clone).unwrap_or_default()
}

pub(crate) fn set_validator_error(err: Option<CommitError>) {
    let _ = TASK_COMMIT_META.try_with(|meta| {
        if let Some(ref slot) = meta.validator_error {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = err;
        }
    });
}

struct AfterBatch {
    events: Vec<StoreEvent>,
    head_seq: u64,
    before_emits: Vec<Event>,
    depth: u32,
    replay: bool,
    from_log: bool,
    advance_cursor: bool,
    fence_token: Option<u64>,
    fence_lost: Option<Arc<std::sync::atomic::AtomicBool>>,
    dispatched_count: Option<Arc<std::sync::atomic::AtomicU64>>,
    root: RootCascade,
    provenance: Option<CommitProvenance>,
    initiating_principal: Option<String>,
}

/// Dedicated background single-thread Tokio runtime that survives across short-lived caller
/// runtimes and drives the single-flight `store.commit.after` worker + sync `CurrentThread` /
/// non-Tokio commits without ever panicking.
struct OwnedHookRuntime {
    handle: tokio::runtime::Handle,
    rt: Option<tokio::runtime::Runtime>,
}

impl OwnedHookRuntime {
    fn spawn() -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("imp-store-hooks")
            .enable_all()
            .build()
            .map_err(|e| format!("build store hook runtime: {e}"))?;
        let handle = rt.handle().clone();
        Ok(Self { handle, rt: Some(rt) })
    }
}

impl Drop for OwnedHookRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

/// Shared commit-hook engine attached to an authoritative [`crate::store::Store`].
pub struct StoreHooks {
    store_id: String,
    backend: std::sync::Weak<dyn StoreBackend>,
    ctx: RwLock<Arc<Context>>,
    policy: RwLock<Option<ProtectedWrites>>,
    schema_registry: RwLock<Option<GraphSchemaHandle>>,
    validators: RwLock<Option<CommitValidatorHandle>>,
    normalizers: CommitNormalizerHandle,
    policy_engine: Arc<DeclarativePolicyEngine>,
    commit_gate: tokio::sync::Mutex<()>,
    after_tx: mpsc::UnboundedSender<AfterBatch>,
    after_errors: Mutex<Vec<String>>,
    oop_plugins: Mutex<Option<ExecPlugins>>,
    oop_load_once: OnceCell<usize>,
    init_done: std::sync::atomic::AtomicBool,
    init_lock: Mutex<()>,
    cron_started: std::sync::atomic::AtomicBool,
    cron_cancel: tokio_util::sync::CancellationToken,
    after_loop: Option<Arc<DistributedAfterLoop>>,
    runtime: OwnedHookRuntime,
}

impl Drop for StoreHooks {
    fn drop(&mut self) {
        self.cron_cancel.cancel();
        if let (Some(ref al), Some(backend)) = (&self.after_loop, self.backend.upgrade()) {
            al.release_lease_bounded(backend);
        }
    }
}

impl StoreHooks {
    pub fn new(
        store_id: impl Into<String>,
        backend: Arc<dyn StoreBackend>,
        ctx: Context,
    ) -> Result<Arc<Self>, String> {
        Self::new_with_policy_and_schema(store_id, backend, ctx, None, None)
    }

    pub(crate) fn new_with_policy_and_schema(
        store_id: impl Into<String>,
        backend: Arc<dyn StoreBackend>,
        mut ctx: Context,
        policy: Option<ProtectedWrites>,
        schema_registry: Option<GraphSchemaHandle>,
    ) -> Result<Arc<Self>, String> {
        if ctx.max_event_depth == 0 {
            ctx.max_event_depth = DEFAULT_MAX_COMMIT_DEPTH;
        }
        {
            use impromptu_core::{EntityScope, PluginContractMeta};
            use impromptu_core::contracts::ContextContractExt;
            ctx.declare_plugin_contract(
                PluginContractMeta::new("store", EntityScope::Store)
                    .kind(impromptu_core::contracts::PluginGroupKind::Capability)
                    .pinned(true)
                    .binary("impromptu-store")
                    .description("Authoritative Store commit dispatcher (store.commit.* and cron.tick).")
                    .emit_schemes(&["store"])
                    .lifecycle_emits(&["store.commit.before", "store.commit.after", "cron.tick"]),
            );
        }
        let runtime = OwnedHookRuntime::spawn()?;
        let (after_tx, after_rx) = mpsc::unbounded_channel::<AfterBatch>();
        let validators = policy.as_ref().map(ProtectedWrites::validator_handle);
        let policy_engine = policy
            .as_ref()
            .map(ProtectedWrites::policy_engine)
            .unwrap_or_else(|| Arc::new(DeclarativePolicyEngine::new()));
        let cron_cancel = tokio_util::sync::CancellationToken::new();
        let after_loop = backend
            .is_distributed()
            .then(|| Arc::new(DistributedAfterLoop::new(cron_cancel.clone())));
        let hooks = Arc::new(Self {
            store_id: store_id.into(),
            backend: Arc::downgrade(&backend),
            ctx: RwLock::new(Arc::new(ctx)),
            policy: RwLock::new(policy),
            schema_registry: RwLock::new(schema_registry),
            validators: RwLock::new(validators),
            normalizers: CommitNormalizerHandle::default(),
            policy_engine,
            commit_gate: tokio::sync::Mutex::new(()),
            after_tx,
            after_errors: Mutex::new(Vec::new()),
            oop_plugins: Mutex::new(None),
            oop_load_once: OnceCell::new(),
            init_done: std::sync::atomic::AtomicBool::new(false),
            init_lock: Mutex::new(()),
            cron_started: std::sync::atomic::AtomicBool::new(false),
            cron_cancel,
            after_loop,
            runtime,
        });
        let weak_hooks = Arc::downgrade(&hooks);
        let weak_backend = Arc::downgrade(&backend);
        hooks.runtime.handle.spawn(run_after_worker(weak_hooks, weak_backend, after_rx));
        Ok(hooks)
    }

    pub fn with_default_policy(
        store_id: impl Into<String>,
        backend: Arc<dyn StoreBackend>,
        policy: ProtectedWrites,
    ) -> Result<Arc<Self>, String> {
        let mut ctx = Context::new();
        ctx.max_event_depth = DEFAULT_MAX_COMMIT_DEPTH;
        let schema_handle = policy.schema_handle();
        let stored_policy = policy.shared_clone();
        ctx.install(&policy)?;
        Self::new_with_policy_and_schema(
            store_id,
            backend,
            ctx,
            Some(stored_policy),
            Some(schema_handle),
        )
    }

    pub(crate) fn run_initializer_once(
        &self,
        f: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        if self.init_done.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.init_done.load(Ordering::Relaxed) {
            return Ok(());
        }
        f()?;
        self.init_done.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn clear_schema_handle(&self) {
        *self.policy.write().unwrap_or_else(|e| e.into_inner()) = None;
        *self.schema_registry.write().unwrap_or_else(|e| e.into_inner()) = None;
        *self.validators.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Atomically updates the active [`ProtectedWrites`] policy installed on this hook engine
    /// while preserving its shared [`GraphSchemaHandle`] and [`CommitValidatorHandle`] (zero
    /// split-brain between schema/validator registrations and pre-commit enforcement).
    /// Returns `Ok(false)` when `ProtectedWrites` is not active or nothing changed.
    pub fn update_protected_writes(
        &self,
        f: impl FnOnce(&mut ProtectedWrites),
    ) -> Result<bool, String> {
        let shared_handle = {
            let guard = self.schema_registry.read().unwrap_or_else(|e| e.into_inner());
            let Some(h) = guard.as_ref() else {
                return Ok(false);
            };
            h.share()
        };
        let shared_validators = {
            let guard = self.validators.read().unwrap_or_else(|e| e.into_inner());
            let Some(v) = guard.as_ref() else {
                return Ok(false);
            };
            v.share()
        };
        let mut pguard = self.policy.write().unwrap_or_else(|e| e.into_inner());
        let Some(current) = pguard.as_ref() else {
            return Ok(false);
        };
        let validators_before = shared_validators.snapshot();
        let mut next = current.shared_clone();
        f(&mut next);
        next.set_schema_handle(shared_handle);
        next.set_validator_handle(shared_validators.share());
        next.set_policy_engine(Arc::clone(&self.policy_engine));
        if &next == current {
            return Ok(!Arc::ptr_eq(&validators_before, &shared_validators.snapshot()));
        }
        let install_copy = next.shared_clone();
        let replaced = self.mutate_context(|ctx| {
            let is_pw = |func: &impromptu_core::Func| {
                func.name == crate::policy::PROTECTED_WRITES_PLUGIN
                    || func
                        .meta
                        .get("plugin")
                        .and_then(serde_json::Value::as_str)
                        == Some(crate::policy::PROTECTED_WRITES_PLUGIN)
            };
            if !ctx.funcs.iter().any(is_pw) {
                return Ok(false);
            }
            let mut tmp = Context::new();
            tmp.install(&install_copy)?;
            ctx.funcs.retain(|func| !is_pw(func));
            for func in tmp.funcs {
                ctx.func(func);
            }
            Ok(true)
        })?;
        if replaced {
            *pguard = Some(next);
        }
        Ok(replaced)
    }

    pub fn has_schema_registry(&self) -> bool {
        self.schema_registry.read().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn require_schema_handle(&self) -> Result<GraphSchemaHandle, String> {
        self.schema_registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(GraphSchemaHandle::share)
            .ok_or_else(|| {
                "cannot configure GraphSchemaRegistry: ProtectedWrites is not active on StoreHooks"
                    .to_string()
            })
    }

    /// Snapshots the active [`GraphSchemaRegistry`] enforced by [`ProtectedWrites`].
    pub fn graph_schema_registry(&self) -> GraphSchemaRegistry {
        self.schema_registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| (*h.snapshot()).clone())
            .unwrap_or_default()
    }

    pub fn has_registered_node_kind(&self, kind: &str) -> bool {
        self.schema_registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| h.has_node_kind(kind))
    }

    pub(crate) fn live_protected_writes_cloned(&self) -> Option<ProtectedWrites> {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
    }

    /// Mutates the [`GraphSchemaRegistry`] enforced in O(1) by [`ProtectedWrites`] without
    /// registering any additional `store.commit.before` hook.
    pub fn register_graph_schemas(
        &self,
        f: impl FnOnce(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String> {
        self.require_schema_handle()?.try_mutate(f)
    }

    pub fn register_schema_provider<P: GraphSchemaProvider>(
        &self,
        provider: &P,
    ) -> Result<(), String> {
        self.register_graph_schemas(|reg| provider.register_graph_schemas(reg))
    }

    pub fn register_node_schema(&self, schema: NodeSchema) -> Result<(), String> {
        self.register_graph_schemas(|reg| reg.register_node(schema))
    }

    pub fn register_edge_schema(&self, schema: EdgeSchema) -> Result<(), String> {
        self.register_graph_schemas(|reg| reg.register_edge(schema))
    }

    pub fn register_typed_node<T: TypedNode>(&self) -> Result<(), String> {
        self.register_graph_schemas(GraphSchemaRegistry::register_typed_node::<T>)
    }

    pub fn register_typed_edge<E: TypedEdge>(&self) -> Result<(), String> {
        self.register_graph_schemas(GraphSchemaRegistry::register_typed_edge::<E>)
    }

    pub fn set_enforce_registered_schemas(&self, enforce: bool) -> Result<(), String> {
        self.require_schema_handle()?.mutate(|reg| reg.enforce_registered_schemas = enforce);
        Ok(())
    }

    pub fn set_require_non_empty_edge_kinds(&self, require: bool) -> Result<(), String> {
        self.require_schema_handle()?.mutate(|reg| reg.require_non_empty_edge_kinds = require);
        Ok(())
    }

    pub fn set_schema_warn_only(&self, warn_only: bool) -> Result<(), String> {
        self.require_schema_handle()?.mutate(|reg| reg.warn_only = warn_only);
        Ok(())
    }

    /// Registers a [`CommitNormalizer`] executed after caller stamping, `client_op_id`
    /// hashing, and dedupe lookup, and before `store.commit.before` hooks.
    pub fn register_commit_normalizer(
        &self,
        normalizer: Arc<dyn CommitNormalizer>,
    ) -> Result<(), String> {
        self.normalizers.register(normalizer)
    }

    pub fn has_commit_normalizer(&self, name: &str) -> bool {
        self.normalizers.has(name)
    }

    pub fn commit_normalizer_names(&self) -> Vec<String> {
        self.normalizers.names()
    }

    pub(crate) fn copy_normalizers_from(&self, other: &Self) {
        self.normalizers.replace_from(&other.normalizers);
    }

    fn require_validator_handle(&self) -> Result<CommitValidatorHandle, String> {
        self.validators
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(CommitValidatorHandle::share)
            .ok_or_else(|| {
                "cannot register CommitValidator: ProtectedWrites is not active on StoreHooks"
                    .to_string()
            })
    }

    /// Registers a read-only [`CommitValidator`] executed inside [`ProtectedWrites`]
    /// without adding an extra `store.commit.before` hook.
    pub fn register_commit_validator(
        &self,
        validator: Arc<dyn CommitValidator>,
    ) -> Result<(), String> {
        self.require_validator_handle()?.register(validator)
    }

    pub fn has_commit_validator(&self, name: &str) -> bool {
        self.validators
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| h.has(name))
    }

    pub fn commit_validator_names(&self) -> Vec<String> {
        self.validators
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(CommitValidatorHandle::names)
            .unwrap_or_default()
    }

    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    pub(crate) fn runtime_handle(&self) -> &tokio::runtime::Handle {
        &self.runtime.handle
    }

    pub fn policy_engine(&self) -> Arc<DeclarativePolicyEngine> {
        Arc::clone(&self.policy_engine)
    }

    pub(crate) fn apply_policy_isolated_edge_kinds(&self) {
        let Some(backend) = self.backend.upgrade() else {
            return;
        };
        let kinds = self.policy_engine.isolated_edge_kinds(backend.as_ref());
        if !kinds.is_empty() {
            self.apply_isolated_edge_kinds(kinds.iter().map(String::as_str));
        }
    }

    /// Returns this hook engine's unique `holder_boot_id` on distributed backends.
    pub fn after_loop_boot_id(&self) -> Option<&str> {
        self.after_loop.as_deref().map(DistributedAfterLoop::boot_id)
    }

    /// Returns the currently held `lease:store:after_loop` fencing token, if this replica leads.
    pub fn after_loop_fencing_token(&self) -> Option<u64> {
        self.after_loop.as_deref().and_then(|al| al.held_lease().map(|h| h.fencing_token))
    }

    pub fn context_snapshot(&self) -> Arc<Context> {
        self.ctx.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn mutate_context<R>(
        &self,
        f: impl FnOnce(&mut Context) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.ctx.write().unwrap_or_else(|e| e.into_inner());
        let mut next = (**guard).clone();
        // Preserve the shared cancel token & max_event_depth across installations.
        next.cancel = guard.cancel.clone();
        next.max_event_depth = guard.max_event_depth;
        let out = f(&mut next)?;
        let wake_leader = has_leader_subscribers(&next);
        *guard = Arc::new(next);
        drop(guard);
        if wake_leader {
            if let Some(ref al) = self.after_loop {
                al.wake();
            }
        }
        Ok(out)
    }

    pub fn install_plugin<P: Plugin>(&self, plugin: &P) -> Result<(), String> {
        let mut isolated = Vec::new();
        self.mutate_context(|ctx| {
            let before = ctx.funcs.len();
            ctx.install(plugin)?;
            for f in &ctx.funcs[before..] {
                if let Some(arr) = f.meta.get("isolated_edge_kinds").and_then(|v| v.as_array()) {
                    for k in arr.iter().filter_map(|v| v.as_str()) {
                        isolated.push(k.to_string());
                    }
                }
            }
            Ok(())
        })?;
        if let Some(backend) = self.backend.upgrade() {
            for k in &isolated {
                if let Ok(valid) = validate_edge_kind(Some(k)) {
                    backend.isolate_edge_kind(&valid);
                }
            }
        }
        Ok(())
    }

    fn apply_isolated_edge_kinds<'a>(&self, kinds: impl IntoIterator<Item = &'a str>) {
        let Some(backend) = self.backend.upgrade() else {
            return;
        };
        for k in kinds {
            if let Ok(valid) = validate_edge_kind(Some(k)) {
                backend.isolate_edge_kind(&valid);
            }
        }
    }

    fn apply_oop_isolated_edge_kinds(&self, exec: &ExecPlugins) {
        self.apply_isolated_edge_kinds(
            exec.specs()
                .iter()
                .flat_map(|spec| spec.isolated_edge_kinds.iter().map(String::as_str)),
        );
    }

    /// Atomically enables or disables every `core::Func` owned by `group` on this
    /// Store's `Context` (refusing pinned groups such as `store`).
    pub fn set_group_enabled(&self, group: &str, enabled: bool) -> Result<bool, String> {
        use impromptu_core::contracts::ContextContractExt;
        self.mutate_context(|ctx| ctx.set_plugin_group_enabled(group, enabled))
    }

    /// Atomically enables or disables a coupled set of `core::Plugin` groups under
    /// one `StoreHooks` write lock, validating pinned/known invariants before mutating.
    pub fn set_groups_enabled(&self, groups: &[String], enabled: bool) -> Result<usize, String> {
        use impromptu_core::contracts::ContextContractExt;
        self.mutate_context(|ctx| ctx.set_plugin_groups_enabled(groups, enabled))
    }

    /// Returns whether `group` is currently enabled on this Store's `Context`.
    pub fn is_group_enabled(&self, group: &str) -> bool {
        use impromptu_core::contracts::ContextContractExt;
        self.context_snapshot().is_plugin_group_enabled(group)
    }

    /// Reloads `config.toml` into any running Store-scoped OOP [`ExecPlugins`]
    /// via live `config/reload` (`group_configs`), without restarting sibling groups.
    pub async fn reload_oop_configs(&self, cfg_path: &Path) -> Result<usize, String> {
        let reload = self
            .oop_plugins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|ep| ep.reload_handle());
        match reload {
            Some(rh) => rh
                .reload_from_config(
                    Some(cfg_path),
                    &std::collections::BTreeMap::new(),
                    &std::collections::BTreeMap::new(),
                    std::time::Duration::from_secs(5),
                )
                .await
                .map(|v| v.len()),
            None => Ok(0),
        }
    }

    pub fn set_max_event_depth(&self, max_depth: u32) {
        let _ = self.mutate_context(|ctx| {
            ctx.max_event_depth = max_depth.max(1);
            Ok(())
        });
    }

    pub fn after_errors(&self) -> Vec<String> {
        self.after_errors.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn record_after_error(&self, err: String) {
        self.after_errors.lock().unwrap_or_else(|e| e.into_inner()).push(err);
    }

    /// Discovers, launches, and installs configured OOP store plugins (`scope = "store"`,
    /// configured under `[plugins]`) onto this store's `Context` at most once across shared
    /// multiplexed connections using [`ExecPlugins`].
    pub async fn load_oop_store_plugins(
        &self,
        cfg_path: Option<&Path>,
        roots: &[std::path::PathBuf],
        mut host_ctx: impromptu_core::plugin::HostContext,
    ) -> Result<usize, String> {
        self.oop_load_once
            .get_or_try_init(|| async move {
                let resolved_cfg = crate::daemon::local_io::resolve_config_path(cfg_path);
                let (spawnable_roots, skipped_isolated) =
                    filter_ungranted_missing_store_roots(resolved_cfg.as_deref(), roots)?;
                let mut exec = ExecPlugins::from_store_config_with_roots(
                    cfg_path,
                    &spawnable_roots,
                    Arc::new(StoreRuntimeBridge),
                )?;
                if exec.specs().is_empty() {
                    self.apply_isolated_edge_kinds(skipped_isolated.iter().map(String::as_str));
                    return Ok(0);
                }
                if host_ctx.config_path.is_none() {
                    host_ctx.config_path = resolved_cfg;
                }
                exec.apply_host_context(&host_ctx);
                let count = exec.specs().len();
                exec.prepare().await?;
                self.install_plugin(&exec)?;
                self.apply_isolated_edge_kinds(skipped_isolated.iter().map(String::as_str));
                self.apply_oop_isolated_edge_kinds(&exec);
                *self.oop_plugins.lock().unwrap_or_else(|e| e.into_inner()) = Some(exec);
                Ok(count)
            })
            .await
            .copied()
    }

    /// Installs an already-constructed [`ExecPlugins`] bundle of OOP store plugins onto this
    /// store's `Context` (used by both production openers and integration tests).
    pub async fn install_oop_plugins(&self, mut exec: ExecPlugins) -> Result<usize, String> {
        let count = exec.specs().len();
        if count == 0 {
            return Ok(0);
        }
        exec.prepare().await?;
        self.install_plugin(&exec)?;
        self.apply_oop_isolated_edge_kinds(&exec);
        *self.oop_plugins.lock().unwrap_or_else(|e| e.into_inner()) = Some(exec);
        Ok(count)
    }

    pub fn has_subscribers(&self, event_kind: &str) -> bool {
        self.context_snapshot()
            .funcs
            .iter()
            .any(|f| matches_event(&f.on, event_kind))
    }

    /// Spawns at most one shutdown-aware periodic `cron.tick` loop for this authoritative
    /// `StoreHooks` when any installed store hook subscribes to `"cron.tick"`. The loop holds a
    /// `Weak<StoreHooks>` (so dropping the store stops it immediately) and cancels on either
    /// `shutdown` or [`Self::shutdown_oop_plugins`].
    pub fn start_periodic_cron_tick(
        self: &Arc<Self>,
        backend: Arc<dyn StoreBackend>,
        interval: std::time::Duration,
        shutdown: Option<tokio_util::sync::CancellationToken>,
    ) {
        if let Some(ref al) = self.after_loop {
            if let Some(ref ext) = shutdown {
                al.attach_shutdown(self, ext.clone());
            }
            if has_leader_subscribers(&self.context_snapshot()) {
                al.ensure_started(self);
                al.wake();
            }
        }
        if interval.is_zero() || !self.has_subscribers("cron.tick") {
            return;
        }
        if self
            .cron_started
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let weak = Arc::downgrade(self);
        let weak_backend = if self.backend.strong_count() > 0 {
            self.backend.clone()
        } else {
            Arc::downgrade(&backend)
        };
        let local_cancel = self.cron_cancel.clone();
        self.runtime.handle.spawn(async move {
            loop {
                match &shutdown {
                    Some(ext) => {
                        tokio::select! {
                            biased;
                            _ = local_cancel.cancelled() => break,
                            _ = ext.cancelled() => break,
                            _ = tokio::time::sleep(interval) => {}
                        }
                    }
                    None => {
                        tokio::select! {
                            biased;
                            _ = local_cancel.cancelled() => break,
                            _ = tokio::time::sleep(interval) => {}
                        }
                    }
                }
                let (Some(hooks), Some(backend)) = (weak.upgrade(), weak_backend.upgrade()) else {
                    break;
                };
                if local_cancel.is_cancelled()
                    || shutdown.as_ref().is_some_and(|s| s.is_cancelled())
                {
                    drop(hooks);
                    drop(backend);
                    break;
                }
                if hooks.has_subscribers("cron.tick") {
                    let ev = Event::new(
                        "cron.tick",
                        json!({
                            "now_ms": backend.now_ms(),
                            "source": STORE_PRINCIPAL,
                        }),
                    );
                    if let Err(e) = hooks.dispatch_store_event(&backend, ev).await {
                        hooks.record_after_error(format!("periodic cron.tick failed: {e}"));
                    }
                }
                drop(hooks);
                drop(backend);
            }
        });
    }

    pub async fn shutdown_oop_plugins(&self) {
        self.cron_cancel.cancel();
        if let (Some(ref al), Some(backend)) = (&self.after_loop, self.backend.upgrade()) {
            let al = Arc::clone(al);
            let _ = tokio::task::spawn_blocking(move || al.release_lease(backend.as_ref())).await;
        }
        let taken = self.oop_plugins.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut exec) = taken {
            exec.shutdown().await;
        }
    }

    /// Executes the 3-step commit pipeline asynchronously:
    /// 1. `store.commit.before` (priority-ordered, read-recording + write-overlay `StateFn`).
    /// 2. Atomic `backend.commit(merged_pre, merged_ops)` + unconditional release of `commit_gate`.
    /// 3. Single-flight `store.commit.after` drain + monotonic `backend.advance_after_cursor`.
    pub(crate) async fn commit_async(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: CommitCallMeta,
    ) -> Result<CommitResult, CommitError> {
        if meta.in_before {
            return Err(CommitError::Validation(
                "recursive Store::commit inside store.commit.before is forbidden; return Output.state_patch"
                    .into(),
            ));
        }
        let ctx = self.context_snapshot();
        let max_depth = ctx.max_event_depth.max(1);
        if meta.depth >= max_depth {
            return Err(CommitError::DepthExceeded { depth: meta.depth, max: max_depth });
        }

        let (dedupe_caller, stamped) = crate::backend::prepare_commit_caller_and_ops(
            backend.as_ref(),
            caller,
            ops,
            meta.client_op_id.is_some(),
        )?;
        let dedupe_meta = match meta.client_op_id.as_deref() {
            Some(raw_id) => {
                let op_id = crate::backend::validate_client_op_id(raw_id)
                    .map_err(CommitError::Validation)?;
                let req_hash = match meta.request_hash.as_deref() {
                    Some(h) => {
                        crate::backend::validate_request_hash(h).map_err(CommitError::Validation)?
                    }
                    None => {
                        crate::backend::compute_commit_request_hash(preconditions, &stamped, None)
                    }
                };
                Some(crate::backend::CommitMeta {
                    client_op_id: Some(op_id),
                    request_hash: Some(req_hash),
                    delegated_tags: meta.delegated_tags.clone(),
                    ..Default::default()
                })
            }
            None => None,
        };
        validate_commit_inputs(preconditions, &stamped)?;

        let is_top_level = meta.depth == 0 && meta.root.is_none();
        let root = meta.root.clone().unwrap_or_else(RootCascade::new);

        let distributed = backend.is_distributed();
        let max_attempts = if distributed { MAX_DISTRIBUTED_BEFORE_RETRIES } else { 1 };

        let (result, before_emits) = {
            let gate_guard = if distributed {
                None
            } else {
                Some(self.commit_gate.lock().await)
            };

            if let Some(ref token) = meta.scope_token {
                let caller_trim = dedupe_caller.trim();
                if caller_trim != token.actor() {
                    return Err(crate::policy::ScopeError::ActorMismatch {
                        token_actor: token.actor().to_string(),
                        caller: caller_trim.to_string(),
                    }
                    .into());
                }
                crate::policy::verify_scope_token_live(backend.as_ref(), token)?;
            }

            if let Some(ref dm) = dedupe_meta {
                if let (Some(op_id), Some(req_hash)) =
                    (dm.client_op_id.as_deref(), dm.request_hash.as_deref())
                {
                    if let Some(cached) =
                        backend.lookup_commit_dedupe(&dedupe_caller, op_id, req_hash)?
                    {
                        if let Some(ref token) = meta.scope_token {
                            crate::policy::verify_commit_result_in_scope(
                                backend.as_ref(),
                                token,
                                &cached,
                            )?;
                        }
                        return Ok(cached);
                    }
                }
            }

            let normalizers = self.normalizers.snapshot();
            let mut attempt = 0usize;
            let committed = loop {
                attempt += 1;
                let mut attempt_ops: Option<Vec<CommitOp>> = None;
                let mut attempt_state: Option<BeforeAttemptState> = None;
                let run_policy_norm = !self.normalizers.has(DECLARATIVE_POLICY_NORMALIZER_NAME)
                    && self.policy_engine.needs_normalization(backend.as_ref(), &stamped)?;
                if run_policy_norm || !normalizers.is_empty() {
                    let auth_be = self.backend.upgrade();
                    let state = BeforeAttemptState::new(
                        backend,
                        auth_be.as_deref().unwrap_or(backend.as_ref()),
                        &ctx,
                        caller,
                        &meta,
                    )?;
                    let mut ops_buf = stamped.clone();
                    let mut eff_normalizers: Vec<Arc<dyn CommitNormalizer>> =
                        Vec::with_capacity(normalizers.len() + usize::from(run_policy_norm));
                    if run_policy_norm {
                        eff_normalizers.push(self.policy_engine.commit_normalizer());
                    }
                    eff_normalizers.extend(normalizers.iter().cloned());
                    run_commit_normalizers(
                        backend.as_ref(),
                        &eff_normalizers,
                        &dedupe_caller,
                        preconditions,
                        &stamped,
                        &mut ops_buf,
                        &state,
                    )
                    .await?;
                    attempt_ops = Some(ops_buf);
                    attempt_state = Some(state);
                }
                let mut scope_pre = Vec::new();
                if let Some(ref token) = meta.scope_token {
                    let base_ops = attempt_ops.as_deref().unwrap_or(&stamped);
                    let eff_prov = attempt_state
                        .as_ref()
                        .and_then(|s| s.auth.eff_prov)
                        .or(meta.provenance);
                    let (scoped_ops, extra_pre) = crate::policy::prepare_scoped_commit(
                        backend.as_ref(),
                        token,
                        &dedupe_caller,
                        preconditions,
                        base_ops,
                        eff_prov,
                    )?;
                    attempt_ops = Some(scoped_ops);
                    scope_pre = extra_pre;
                }
                let eff_ops = attempt_ops.as_deref().unwrap_or(&stamped);
                let step1 = self
                    .run_before_hooks(
                        backend,
                        &ctx,
                        BeforeHookInput {
                            caller,
                            preconditions,
                            ops: eff_ops,
                            meta: &meta,
                        },
                        attempt_state,
                    )
                    .await?;
                let stamp_prov = step1.stamp_event_prov.then_some(step1.provenance).flatten();
                let merged_ops = finalize_merged_ops(
                    &dedupe_caller,
                    eff_ops,
                    &step1.known_nodes,
                    &step1.recorded_state_versions,
                    step1.state_overlay,
                    stamp_prov,
                    step1.initiating_principal.as_deref(),
                )?;
                let non_create_patch_ids =
                    collect_non_create_patch_ids(preconditions, &merged_ops, &step1.known_nodes)?;
                let mut recorded_pre = step1.recorded_pre;
                if !scope_pre.is_empty() {
                    recorded_pre.extend(scope_pre);
                }
                let merged_pre =
                    merge_preconditions(preconditions, recorded_pre, &non_create_patch_ids);
                let commit_res = commit_backend_fenced(
                    self.after_loop.as_deref(),
                    backend.as_ref(),
                    &merged_pre,
                    meta.lease_fence.as_ref().map(|f| f.token),
                    |pre| match &dedupe_meta {
                        Some(dm) => backend.commit_with_meta(&dedupe_caller, pre, &merged_ops, dm),
                        None => backend.commit_as_caller(
                            &dedupe_caller,
                            pre,
                            &merged_ops,
                            &meta.delegated_tags,
                        ),
                    },
                );
                match commit_res {
                    FencedCommitOutcome::Committed(res) => {
                        self.policy_engine.invalidate_if_ops_touch_policy(&merged_ops);
                        self.apply_policy_isolated_edge_kinds();
                        break (res, step1.emits, stamp_prov, step1.initiating_principal);
                    }
                    FencedCommitOutcome::FenceLost => {
                        return Err(LeaseFenceGuard::mark_lost(meta.lease_fence.as_ref()));
                    }
                    FencedCommitOutcome::Failed(CommitError::PreconditionFailed(_))
                        if distributed
                            && attempt < max_attempts
                            && explicit_preconditions_hold(backend.as_ref(), preconditions) =>
                    {
                        continue;
                    }
                    FencedCommitOutcome::Failed(e) => return Err(e),
                }
            };

            // On distributed backends, skip per-commit local `after_tx` enqueue and
            // `wait_drained()`; the single `lease:store:after_loop` leader tails persisted
            // `events > after_cursor` in strict `seq` order. On local backends, enqueue `.after`
            // while still ordered by `commit_gate`, then drop `gate_guard` before awaiting.
            // Deduplicated replays never re-fire `.after` subscribers.
            if distributed {
                if !committed.0.deduped && !committed.0.events.is_empty() {
                    if let Some(ref al) = self.after_loop {
                        al.record_cascade_depths(&committed.0.events, meta.depth + 1);
                        if has_after_subscribers(&ctx) {
                            al.ensure_started(self);
                            al.wake_on_commit(backend.now_ms());
                        }
                    }
                }
            } else {
                let has_after_work = !committed.0.deduped
                    && (has_after_subscribers(&ctx)
                        || !committed.1.is_empty()
                        || !committed.0.events.is_empty());
                if has_after_work {
                    root.inc();
                    let batch = AfterBatch {
                        events: committed.0.events.clone(),
                        head_seq: committed.0.head_seq,
                        before_emits: committed.1.clone(),
                        depth: meta.depth + 1,
                        replay: false,
                        from_log: false,
                        advance_cursor: true,
                        fence_token: None,
                        fence_lost: None,
                        dispatched_count: None,
                        root: root.clone(),
                        provenance: committed.2,
                        initiating_principal: committed.3,
                    };
                    if self.after_tx.send(batch).is_err() {
                        root.dec();
                    }
                }
            }
            drop(gate_guard);
            (committed.0, committed.1)
        };
        // `commit_gate` is guaranteed released here.
        let _ = before_emits;
        if is_top_level && !distributed {
            root.wait_drained().await;
        }
        Ok(result)
    }

    /// Non-panicking synchronous bridge for [`Self::commit_async`] across:
    /// - plain OS threads (no Tokio runtime),
    /// - multi-thread Tokio runtimes (`block_in_place`), and
    /// - current-thread Tokio runtimes (`#[tokio::test]`, offloaded to the owned hook thread).
    pub(crate) fn commit_sync(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        commit_meta: crate::backend::CommitMeta,
        scope_token: Option<crate::policy::ScopeToken>,
    ) -> Result<CommitResult, CommitError> {
        let mut meta = current_commit_meta();
        meta.apply_commit_meta(commit_meta);
        if scope_token.is_some() {
            meta.scope_token = scope_token;
        }
        if meta.in_before {
            return Err(CommitError::Validation(
                "recursive Store::commit inside store.commit.before is forbidden; return Output.state_patch"
                    .into(),
            ));
        }
        match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| {
                    h.block_on(self.commit_async(backend, caller, preconditions, ops, meta))
                })
            }
            Ok(_) | Err(_) => {
                let this = Arc::clone(self);
                let backend = Arc::clone(backend);
                let caller = caller.clone();
                let pre = preconditions.to_vec();
                let ops = ops.to_vec();
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                self.runtime.handle.spawn(async move {
                    let res = this.commit_async(&backend, &caller, &pre, &ops, meta).await;
                    // Release cloned strong refs before signaling `rx.recv()` so a caller
                    // dropping the last `Store` right after `commit` closes synchronously.
                    drop(this);
                    drop(backend);
                    let _ = tx.send(res);
                });
                rx.recv()
                    .map_err(|e| CommitError::Backend(format!("store hook worker stopped: {e}")))?
            }
        }
    }

    /// Replays any committed `StoreEvent`s with `seq > backend.after_cursor()` through
    /// `store.commit.after` in strict `seq` order and advances `after_cursor` monotonically.
    /// Pages in bounded chunks so backlogs larger than a backend's default `EventsSince` limit
    /// (500 rows) replay to completion without dropping tail events.
    pub async fn replay_after_cursor(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
    ) -> Result<usize, String> {
        if let Some(ref al) = self.after_loop {
            let auth_backend = self.backend.upgrade().unwrap_or_else(|| Arc::clone(backend));
            let drained = al.drain_once(self, &auth_backend, true).await?;
            al.ensure_started(self);
            return Ok(drained);
        }
        const REPLAY_PAGE_LIMIT: usize = 500;
        let mut cursor = backend.after_cursor()?;
        let target_head = match backend.read(StoreRead::HeadSeq)? {
            StoreReadResult::HeadSeq(s) => s,
            other => return Err(format!("unexpected HeadSeq result: {other:?}")),
        };
        if target_head <= cursor {
            return Ok(0);
        }
        let mut total = 0usize;
        while cursor < target_head {
            let mut events = match backend.read(StoreRead::EventsSince {
                since_seq: cursor,
                limit: Some(REPLAY_PAGE_LIMIT),
            })? {
                StoreReadResult::Events(es) => es,
                other => return Err(format!("unexpected EventsSince result: {other:?}")),
            };
            events.retain(|e| e.seq <= target_head);
            if events.is_empty() {
                // Either no unapplied events remain or only events > `target_head` exist
                // (committed mid-replay and dispatched by their own live `AfterBatch`es).
                break;
            }
            let page_len = events.len();
            let head_seq = events.last().map_or(cursor, |e| e.seq);
            if head_seq <= cursor {
                return Err(format!(
                    "non-monotonic EventsSince page during replay: head_seq={head_seq} <= cursor={cursor}"
                ));
            }
            let root = RootCascade::new();
            root.inc();
            let batch = AfterBatch {
                events,
                head_seq,
                before_emits: Vec::new(),
                depth: 1,
                replay: true,
                from_log: true,
                advance_cursor: true,
                fence_token: None,
                fence_lost: None,
                dispatched_count: None,
                root: root.clone(),
                provenance: None,
                initiating_principal: None,
            };
            if self.after_tx.send(batch).is_err() {
                root.dec();
                return Err("store.commit.after worker is stopped".into());
            }
            root.wait_drained().await;
            total += page_len;
            cursor = head_seq;
        }
        Ok(total)
    }

    pub fn replay_after_cursor_sync(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
    ) -> Result<usize, String> {
        match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| h.block_on(self.replay_after_cursor(backend)))
            }
            Ok(_) | Err(_) => {
                let this = Arc::clone(self);
                let backend = Arc::clone(backend);
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                self.runtime.handle.spawn(async move {
                    let res = this.replay_after_cursor(&backend).await;
                    // Release cloned strong refs before signaling `rx.recv()` so a caller
                    // dropping the last `Store` right after replay closes synchronously.
                    drop(this);
                    drop(backend);
                    let _ = tx.send(res);
                });
                rx.recv().map_err(|e| format!("store hook worker stopped: {e}"))?
            }
        }
    }

    /// Dispatches an arbitrary store-scoped event (e.g. `spawn.before`) against `store_ctx` with
    /// read-recording + write-overlay `StateFn`, atomically persisting any folded `state_patch`
    /// under `state:store:<key>` (or aborting on veto).
    pub async fn dispatch_store_event(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
        event: Event,
    ) -> Result<Vec<Output>, CommitError> {
        let ctx = self.context_snapshot();
        let distributed = backend.is_distributed();
        let fence_token = if distributed && event.kind == "cron.tick" {
            if !after_loop::has_cron_subscribers(&ctx) {
                return Ok(Vec::new());
            }
            if let Some(ref al) = self.after_loop {
                let Some(held) =
                    al.ensure_lease(backend.as_ref()).map_err(CommitError::Backend)?
                else {
                    return Ok(Vec::new());
                };
                al.ensure_started(self);
                Some(held.fencing_token)
            } else {
                None
            }
        } else {
            None
        };
        let max_attempts = if distributed { MAX_DISTRIBUTED_BEFORE_RETRIES } else { 1 };
        let gate_guard = if distributed { None } else { Some(self.commit_gate.lock().await) };
        let mut attempt = 0usize;
        let (outputs, emits, committed) = loop {
            attempt += 1;
            let recorder = Arc::new(BeforeStateRecorder::new(Arc::clone(backend)));
            let state_fn = recorder.as_state_fn();
            let seq = read_head_seq(backend.as_ref());
            let mut ordered: Vec<(usize, &impromptu_core::Func)> = ctx
                .funcs
                .iter()
                .enumerate()
                .filter(|(_, f)| matches_event(&f.on, &event.kind))
                .collect();
            ordered.sort_by_key(|(idx, f)| (f.priority, *idx));

            let mut outputs = Vec::with_capacity(ordered.len());
            let mut emits = Vec::new();
            let inner_meta = CommitCallMeta {
                in_before: true,
                client_op_id: None,
                request_hash: None,
                ..current_commit_meta()
            };
            for (_, func) in ordered {
                let inp = Input::new(&func.name, event.clone(), seq).with_ctx(Arc::clone(&ctx));
                let out = TASK_COMMIT_META
                    .scope(inner_meta.clone(), func.invoke(inp, Some(state_fn.clone())))
                    .await
                    .map_err(|reason| CommitError::Vetoed { func: func.name.clone(), reason })?;
                if !out.state_patch.is_empty() {
                    recorder.apply_patch(&out.state_patch);
                }
                if !out.emit.is_empty() {
                    emits.extend(out.emit.clone());
                }
                outputs.push(out);
            }
            let snap = recorder.finish();
            if snap.overlay.is_empty() {
                break (outputs, emits, None);
            }
            let ops = state_overlay_to_ops(&snap.state_versions, snap.overlay)?;
            if ops.is_empty() {
                break (outputs, emits, None);
            }
            match commit_backend_fenced(
                self.after_loop.as_deref(),
                backend.as_ref(),
                &snap.preconditions,
                fence_token,
                |pre| backend.commit_as_caller(STORE_PRINCIPAL, pre, &ops, &[]),
            ) {
                FencedCommitOutcome::Committed(res) => break (outputs, emits, Some(res)),
                FencedCommitOutcome::FenceLost => return Ok(Vec::new()),
                FencedCommitOutcome::Failed(CommitError::PreconditionFailed(_)) if distributed => {
                    if attempt < max_attempts {
                        continue;
                    }
                    return Err(CommitError::PreconditionFailed(
                        "dispatch_store_event state_patch CAS retries exhausted".into(),
                    ));
                }
                FencedCommitOutcome::Failed(e) => return Err(e),
            }
        };
        let root = RootCascade::new();
        if distributed {
            let head_seq = match &committed {
                Some(r) => {
                    if !r.events.is_empty() {
                        if let Some(ref al) = self.after_loop {
                            if has_after_subscribers(&ctx) {
                                al.ensure_started(self);
                                al.wake();
                            }
                        }
                    }
                    r.head_seq
                }
                None if !emits.is_empty() => read_head_seq(backend.as_ref()),
                None => 0,
            };
            if !emits.is_empty() {
                root.inc();
                if self
                    .after_tx
                    .send(AfterBatch {
                        events: Vec::new(),
                        head_seq,
                        before_emits: emits,
                        depth: 1,
                        replay: false,
                        from_log: false,
                        advance_cursor: false,
                        fence_token,
                        fence_lost: None,
                        dispatched_count: None,
                        root: root.clone(),
                        provenance: None,
                        initiating_principal: None,
                    })
                    .is_err()
                {
                    root.dec();
                }
            }
        } else if committed.is_some() || !emits.is_empty() {
            let (events, head_seq) = match committed {
                Some(r) => (r.events, r.head_seq),
                None => (Vec::new(), read_head_seq(backend.as_ref())),
            };
            root.inc();
            if self
                .after_tx
                .send(AfterBatch {
                    events,
                    head_seq,
                    before_emits: emits,
                    depth: 1,
                    replay: false,
                    from_log: false,
                    advance_cursor: true,
                    fence_token: None,
                    fence_lost: None,
                    dispatched_count: None,
                    root: root.clone(),
                    provenance: None,
                    initiating_principal: None,
                })
                .is_err()
            {
                root.dec();
            }
        }
        drop(gate_guard);
        root.wait_drained().await;
        Ok(outputs)
    }

    async fn run_before_hooks(
        &self,
        backend: &Arc<dyn StoreBackend>,
        ctx: &Arc<Context>,
        input: BeforeHookInput<'_>,
        prepared: Option<BeforeAttemptState>,
    ) -> Result<BeforeHookOutcome, CommitError> {
        let mut ordered: Vec<(usize, &impromptu_core::Func)> = ctx
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| matches_event(&f.on, EVENT_STORE_COMMIT_BEFORE))
            .collect();
        if ordered.is_empty() {
            return Ok(match prepared {
                Some(state) => state.into_outcome(Vec::new()),
                None => BeforeHookOutcome::default(),
            });
        }
        ordered.sort_by_key(|(idx, f)| (f.priority, *idx));

        let state = match prepared {
            Some(s) => s,
            None => {
                let auth_be = self.backend.upgrade();
                BeforeAttemptState::new(
                    backend,
                    auth_be.as_deref().unwrap_or(backend.as_ref()),
                    ctx,
                    input.caller,
                    input.meta,
                )?
            }
        };
        let state_fn = state.recorder.as_state_fn();
        let seq = read_head_seq(backend.as_ref());
        let meta = input.meta;
        let auth = &state.auth;
        let mut ev_meta_map = serde_json::Map::new();
        ev_meta_map.insert("commit_depth".into(), json!(meta.depth));
        if !meta.delegated_tags.is_empty() {
            ev_meta_map.insert("delegated_tags".into(), json!(meta.delegated_tags));
        }
        if let Some(p) = auth.eff_prov {
            ev_meta_map.insert("provenance".into(), json!(p.as_str()));
        }
        if let Some(ref init) = auth.eff_init {
            ev_meta_map.insert("initiating_principal".into(), json!(init));
        }
        if meta.wake_verified {
            ev_meta_map.insert("wake_verified".into(), json!(true));
        }
        if let Some(ref a) = auth.caller_auth {
            ev_meta_map.insert("multi_user".into(), json!(a.multi_user));
            let ev_priv = if a.multi_user {
                a.privilege
            } else {
                auth.eff_priv.map_or(a.privilege, |cp| a.privilege.min(cp))
            };
            ev_meta_map.insert("caller_privilege".into(), json!(ev_priv.as_str()));
        } else if let Some(cp) = auth.eff_priv {
            ev_meta_map.insert("caller_privilege".into(), json!(cp.as_str()));
        }
        let ev_meta = Value::Object(ev_meta_map);
        let mut payload = json!({
            "store_id": self.store_id,
            "caller": input.caller.principal,
            "preconditions": input.preconditions,
            "ops": input.ops,
        });
        if auth.eff_prov.is_some()
            || auth.eff_init.is_some()
            || meta.wake_verified
            || meta.caller_privilege.is_some()
        {
            payload["meta"] = ev_meta.clone();
        }
        let event = Event::new(EVENT_STORE_COMMIT_BEFORE, payload).with_meta(ev_meta);
        let validator_error = Arc::new(Mutex::new(None));
        let mut call_meta = state.call_meta.clone();
        call_meta.validator_error = Some(Arc::clone(&validator_error));

        let mut emits = Vec::new();
        for (_, func) in ordered {
            let inp = Input::new(&func.name, event.clone(), seq).with_ctx(Arc::clone(ctx));
            let res = TASK_COMMIT_META
                .scope(call_meta.clone(), func.invoke(inp, Some(state_fn.clone())))
                .await;
            match res {
                Ok(out) => {
                    if !out.state_patch.is_empty() {
                        state.recorder.apply_patch(&out.state_patch);
                    }
                    if !out.emit.is_empty() {
                        if out.emit.iter().any(|e| e.kind == EVENT_STORE_COMMIT_APPLY) {
                            return Err(CommitError::Vetoed {
                                func: func.name.clone(),
                                reason: format!(
                                    "'{EVENT_STORE_COMMIT_APPLY}' is forbidden during '{EVENT_STORE_COMMIT_BEFORE}'"
                                ),
                            });
                        }
                        if backend.is_distributed() {
                            return Err(CommitError::Vetoed {
                                func: func.name.clone(),
                                reason: format!(
                                    "non-empty Output.emit is forbidden during '{EVENT_STORE_COMMIT_BEFORE}' on distributed backends"
                                ),
                            });
                        }
                        emits.extend(out.emit);
                    }
                }
                Err(reason) => {
                    if func.name == PROTECTED_WRITES_PLUGIN {
                        if let Some(err) =
                            validator_error.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            return Err(err);
                        }
                    }
                    return Err(map_before_error(&func.name, reason));
                }
            }
        }
        Ok(state.into_outcome(emits))
    }
}

struct BeforeHookInput<'a> {
    caller: &'a Caller,
    preconditions: &'a [Precondition],
    ops: &'a [CommitOp],
    meta: &'a CommitCallMeta,
}

struct ResolvedBeforeAuth {
    caller_auth: Option<CommitCallerAuth>,
    eff_prov: Option<CommitProvenance>,
    eff_priv: Option<CommitPrivilege>,
    eff_init: Option<String>,
    stamp_event_prov: bool,
}

struct BeforeAttemptState {
    recorder: Arc<BeforeStateRecorder>,
    server_now_ms: i64,
    auth: ResolvedBeforeAuth,
    call_meta: CommitCallMeta,
}

impl BeforeAttemptState {
    fn new(
        backend: &Arc<dyn StoreBackend>,
        auth_backend: &dyn StoreBackend,
        ctx: &Context,
        caller: &Caller,
        meta: &CommitCallMeta,
    ) -> Result<Self, CommitError> {
        let recorder = Arc::new(BeforeStateRecorder::new(Arc::clone(backend)));
        let server_now_ms = backend.now_ms();
        // Resolve server-side caller auth against the authoritative backend so scoped sessions
        // denied direct `store_members` reads (e.g. Guest) still get their live provenance tier.
        let auth = resolve_before_auth(auth_backend, ctx, caller, meta)?;
        let call_meta = CommitCallMeta {
            depth: meta.depth,
            in_before: true,
            root: meta.root.clone(),
            delegated_tags: meta.delegated_tags.clone(),
            client_op_id: None,
            request_hash: None,
            initiating_principal: auth.eff_init.clone(),
            provenance: auth.eff_prov,
            caller_privilege: auth.eff_priv,
            wake_verified: meta.wake_verified,
            caller_auth: auth.caller_auth.clone(),
            server_now_ms: Some(server_now_ms),
            validator_error: None,
            scope_token: meta.scope_token.clone(),
            lease_fence: None,
        };
        Ok(Self { recorder, server_now_ms, auth, call_meta })
    }

    fn into_outcome(self, emits: Vec<Event>) -> BeforeHookOutcome {
        let snap = self.recorder.finish();
        BeforeHookOutcome {
            recorded_pre: snap.preconditions,
            known_nodes: snap.known_nodes,
            recorded_state_versions: snap.state_versions,
            state_overlay: snap.overlay,
            emits,
            provenance: self.auth.eff_prov,
            initiating_principal: self.auth.eff_init,
            stamp_event_prov: self.auth.stamp_event_prov,
        }
    }
}

fn resolve_before_auth(
    backend: &dyn StoreBackend,
    ctx: &Context,
    caller: &Caller,
    meta: &CommitCallMeta,
) -> Result<ResolvedBeforeAuth, CommitError> {
    let has_resolver = ctx.extensions.get::<CommitAuthResolver>().is_some();
    let resolve_auth = |p: &str| -> Result<Option<CommitCallerAuth>, CommitError> {
        after_loop::resolve_caller_auth_with_fallback(backend, ctx, p)
            .map_err(CommitError::Backend)
    };
    let cp_trim = caller.principal.trim();
    let mut caller_auth = if cp_trim == STORE_PRINCIPAL {
        None
    } else if has_resolver
        || meta.wake_verified
        || crate::backend::is_human_principal(cp_trim)
        || crate::policy::owned_agent_namespace_owner(cp_trim).is_some()
    {
        resolve_auth(cp_trim)?
    } else {
        None
    };
    let clamp = |a: Option<CommitProvenance>, b: Option<CommitProvenance>| match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    };
    let mut eff_prov = meta.provenance;
    if let Some(ref mut a) = caller_auth {
        if a.multi_user {
            if meta.wake_verified {
                if let Some(ref init) = meta.initiating_principal {
                    if let Some(ia) = resolve_auth(init)? {
                        eff_prov = clamp(
                            eff_prov,
                            Some(ia.provenance.unwrap_or(CommitProvenance::UntrustedData)),
                        );
                    }
                }
                if a.provenance == Some(CommitProvenance::UntrustedData) {
                    eff_prov = Some(CommitProvenance::UntrustedData);
                }
            } else {
                eff_prov = clamp(eff_prov, a.provenance);
            }
            if eff_prov == Some(CommitProvenance::UntrustedData)
                || (a.privilege == CommitPrivilege::Owner
                    && eff_prov == Some(CommitProvenance::Request))
            {
                a.privilege = CommitPrivilege::None;
            }
            if let Some(cp) = meta.caller_privilege {
                a.privilege = a.privilege.min(cp);
            }
        }
    }
    let eff_priv = match (meta.caller_privilege, eff_prov) {
        (_, Some(CommitProvenance::UntrustedData)) => Some(CommitPrivilege::None),
        (cp, Some(CommitProvenance::Request)) => {
            if let Some(a) = caller_auth.as_ref().filter(|a| a.multi_user) {
                Some(a.privilege)
            } else {
                match cp {
                    None => None,
                    Some(CommitPrivilege::Admin) => Some(CommitPrivilege::Admin),
                    Some(CommitPrivilege::Owner | CommitPrivilege::None) => {
                        Some(CommitPrivilege::None)
                    }
                }
            }
        }
        (cp, _) => cp,
    };
    let eff_init = meta
        .initiating_principal
        .clone()
        .or_else(|| caller_auth.as_ref().and_then(|a| a.initiating_principal.clone()));
    let stamp_event_prov = eff_prov.is_some()
        && (meta.provenance.is_some() || caller_auth.as_ref().is_some_and(|a| a.multi_user));
    Ok(ResolvedBeforeAuth { caller_auth, eff_prov, eff_priv, eff_init, stamp_event_prov })
}

async fn run_commit_normalizers(
    backend: &dyn StoreBackend,
    normalizers: &[Arc<dyn CommitNormalizer>],
    caller_canon: &str,
    preconditions: &[Precondition],
    original_ops: &[CommitOp],
    attempt_ops: &mut [CommitOp],
    state: &BeforeAttemptState,
) -> Result<(), CommitError> {
    let state_fn = state.recorder.as_state_fn();
    let nctx = CommitNormalizeContext {
        caller: Caller::raw(caller_canon.to_string()),
        server_now_ms: state.server_now_ms,
        meta: CommitMeta {
            delegated_tags: state.call_meta.delegated_tags.clone(),
            initiating_principal: state.auth.eff_init.clone(),
            provenance: state.auth.eff_prov,
            caller_privilege: state.auth.eff_priv,
            wake_verified: state.call_meta.wake_verified,
            ..Default::default()
        },
        caller_auth: state.auth.caller_auth.clone(),
    };
    for normalizer in normalizers {
        TASK_COMMIT_META
            .scope(
                state.call_meta.clone(),
                normalizer.normalize(&nctx, &state_fn, attempt_ops),
            )
            .await?;
    }
    if attempt_ops != original_ops {
        validate_commit_inputs(preconditions, attempt_ops)?;
        // Strict-first so canonical normalized commits perform zero `store:meta` reads.
        if let Err(err) =
            crate::backend::validate_multi_user_commit(Some(caller_canon), attempt_ops)
        {
            if crate::backend::is_multi_user_backend(backend)? {
                return Err(err);
            }
        }
    }
    Ok(())
}

fn map_before_error(func_name: &str, reason: String) -> CommitError {
    if func_name == PROTECTED_WRITES_PLUGIN {
        if reason.starts_with(PERMISSION_DENIED_PREFIX) {
            CommitError::PermissionDenied(reason)
        } else {
            CommitError::Validation(reason)
        }
    } else {
        CommitError::Vetoed { func: func_name.to_string(), reason }
    }
}

fn has_after_subscribers(ctx: &Context) -> bool {
    ctx.funcs.iter().any(|f| matches_event(&f.on, EVENT_STORE_COMMIT_AFTER))
}

fn read_head_seq(backend: &dyn StoreBackend) -> u64 {
    match backend.read(StoreRead::HeadSeq) {
        Ok(StoreReadResult::HeadSeq(s)) => s,
        _ => 0,
    }
}

#[derive(Default)]
struct BeforeHookOutcome {
    recorded_pre: Vec<Precondition>,
    known_nodes: BTreeMap<String, Option<Node>>,
    recorded_state_versions: BTreeMap<String, u64>,
    state_overlay: BTreeMap<String, Option<Value>>,
    emits: Vec<Event>,
    provenance: Option<CommitProvenance>,
    initiating_principal: Option<String>,
    stamp_event_prov: bool,
}

#[derive(Default)]
struct RecorderState {
    node_versions: BTreeMap<String, u64>,
    known_nodes: BTreeMap<String, Option<Node>>,
    table_versions: BTreeMap<(String, TablePkKey), u64>,
    known_table_rows: BTreeMap<(String, String), Option<Value>>,
    state_versions: BTreeMap<String, u64>,
    edge_checks: Vec<Precondition>,
    overlay: BTreeMap<String, Option<Value>>,
}

struct RecorderSnapshot {
    preconditions: Vec<Precondition>,
    known_nodes: BTreeMap<String, Option<Node>>,
    state_versions: BTreeMap<String, u64>,
    overlay: BTreeMap<String, Option<Value>>,
}

struct BeforeStateRecorder {
    backend: Arc<dyn StoreBackend>,
    inner: Mutex<RecorderState>,
}

impl BeforeStateRecorder {
    fn new(backend: Arc<dyn StoreBackend>) -> Self {
        Self { backend, inner: Mutex::new(RecorderState::default()) }
    }

    fn apply_patch(&self, patch: &BTreeMap<String, Option<Value>>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (k, v) in patch {
            g.overlay.insert(k.clone(), v.clone());
        }
    }

    fn record_node(&self, id: &str) -> Result<Option<Node>, String> {
        if let Some(cached) =
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).known_nodes.get(id).cloned()
        {
            return Ok(cached);
        }
        let fetched = match self.backend.read(StoreRead::Node { id: id.to_string() })? {
            StoreReadResult::Node(n) => n,
            other => return Err(format!("unexpected Node result: {other:?}")),
        };
        let expected = fetched.as_ref().filter(|n| !n.deleted).map_or(0, |n| n.version);
        let active = fetched.filter(|n| !n.deleted);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.node_versions.entry(id.to_string()).or_insert(expected);
        g.known_nodes.entry(id.to_string()).or_insert_with(|| active.clone());
        Ok(active)
    }

    fn read_key(&self, key: &str) -> Result<Option<Value>, String> {
        if let Some(id) = key.strip_prefix("node:") {
            let active = self.record_node(id.trim())?;
            return active
                .map(|n| serde_json::to_value(n).map_err(|e| e.to_string()))
                .transpose();
        }
        if let Some(id) = key.strip_prefix("tag_entries:") {
            let clean = id.trim();
            let _ = self.record_node(clean)?;
            let entries = match self.backend.read(StoreRead::NodeTagEntries {
                id: Some(clean.to_string()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: None,
            })? {
                StoreReadResult::NodeTagEntries(es) => es,
                other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
            };
            return serde_json::to_value(entries).map(Some).map_err(|e| e.to_string());
        }
        if let Some(tbl) = key.strip_prefix("table:") {
            return self.read_table(tbl);
        }
        if key == "nodes" || key.starts_with("nodes?") {
            let nodes = exec_nodes_state_query(self.backend.as_ref(), key)?;
            {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                for n in &nodes {
                    g.node_versions.entry(n.id.clone()).or_insert(n.version);
                    g.known_nodes.entry(n.id.clone()).or_insert_with(|| Some(n.clone()));
                }
            }
            return serde_json::to_value(nodes).map(Some).map_err(|e| e.to_string());
        }
        if key == "edges" || key.starts_with("edges?") {
            let (src, dst, kind, edges) = exec_edges_state_query(self.backend.as_ref(), key)?;
            if let (Some(s), Some(d)) = (src, dst) {
                if let Ok(dst_handle) = Handle::parse(&d) {
                    let pre = Precondition::EdgeExists {
                        src: s,
                        dst: dst_handle,
                        kind,
                        exists: !edges.is_empty(),
                    };
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    extend_unique(&mut g.edge_checks, [pre]);
                }
            }
            return serde_json::to_value(edges).map(Some).map_err(|e| e.to_string());
        }
        if key == "events" || key.starts_with("events?") {
            let events = exec_events_state_query(self.backend.as_ref(), key)?;
            return serde_json::to_value(events).map(Some).map_err(|e| e.to_string());
        }
        if key == "head_seq" {
            return Ok(Some(json!(read_head_seq(self.backend.as_ref()))));
        }

        // Rule KV key -> write overlay first, then `state:store:<key>` with recorded NodeVersion.
        if let Some(staged) =
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).overlay.get(key).cloned()
        {
            return Ok(staged);
        }
        let sid = format_state_node_id(STORE_PRINCIPAL, key)?;
        let active = self.record_node(&sid)?;
        let ver = active.as_ref().map_or(0, |n| n.version);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state_versions
            .entry(sid)
            .or_insert(ver);
        Ok(active.map(|n| n.body))
    }

    fn read_table(&self, raw: &str) -> Result<Option<Value>, String> {
        let parsed = parse_table_state_query(raw)?;
        if parsed.file.is_none() {
            if let Some(ref pk) = parsed.pk {
                let cache_key = (parsed.table.clone(), pk.clone());
                if let Some(cached) = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .known_table_rows
                    .get(&cache_key)
                    .cloned()
                {
                    return Ok(cached);
                }
            }
        }
        let outcome = exec_table_state_query(self.backend.as_ref(), &parsed)?;
        if let Some((table, pk_key, expected)) = outcome.recorded {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.table_versions.entry((table.clone(), pk_key)).or_insert(expected);
            if let Some(ref raw_pk) = parsed.pk {
                g.known_table_rows
                    .entry((table, raw_pk.clone()))
                    .or_insert_with(|| outcome.value.clone());
            }
        }
        Ok(outcome.value)
    }

    fn as_state_fn(self: &Arc<Self>) -> StateFn {
        let this = Arc::clone(self);
        Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
            let res = this.read_key(&key);
            Box::pin(async move { res })
        })
    }

    fn finish(&self) -> RecorderSnapshot {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Ensure any blind write in `overlay` that wasn't read first also records its current
        // `state:store:<key>` version so blind `.before` writes stay CAS-protected too.
        let overlay_keys: Vec<String> = g.overlay.keys().cloned().collect();
        drop(g);
        for key in overlay_keys {
            if let Ok(sid) = format_state_node_id(STORE_PRINCIPAL, &key) {
                let already = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .state_versions
                    .contains_key(&sid);
                if !already {
                    if let Ok(active) = self.record_node(&sid) {
                        let ver = active.as_ref().map_or(0, |n| n.version);
                        self.inner
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .state_versions
                            .insert(sid, ver);
                    }
                }
            }
        }
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut preconditions = Vec::with_capacity(
            g.node_versions.len() + g.table_versions.len() + g.edge_checks.len(),
        );
        for (id, expected) in &g.node_versions {
            preconditions.push(Precondition::NodeVersion { id: id.clone(), expected: *expected });
        }
        for ((table, pk), expected) in &g.table_versions {
            preconditions.push(Precondition::TableVersion {
                table: table.clone(),
                pk: pk.clone().into_sql_val(),
                expected: *expected,
            });
        }
        preconditions.extend(g.edge_checks.iter().cloned());
        RecorderSnapshot {
            preconditions,
            known_nodes: g.known_nodes.clone(),
            state_versions: g.state_versions.clone(),
            overlay: g.overlay.clone(),
        }
    }
}

fn collect_non_create_patch_ids(
    explicit_pre: &[Precondition],
    ops: &[CommitOp],
    known_nodes: &BTreeMap<String, Option<Node>>,
) -> Result<BTreeSet<String>, CommitError> {
    let mut staged: BTreeMap<&str, bool> = BTreeMap::new();
    let mut non_create = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(id), .. } => {
                staged.insert(id.trim(), true);
            }
            CommitOp::DeleteNode { id, .. } => {
                staged.insert(id.trim(), false);
            }
            CommitOp::PatchNode { id, .. } => {
                let nid = id.trim();
                let created_earlier = staged.get(nid).copied();
                let explicit_create =
                    crate::backend::has_create_if_absent_node_pre(explicit_pre, nid);
                if created_earlier != Some(true) && !explicit_create {
                    if created_earlier == Some(false)
                        || known_nodes
                            .get(nid)
                            .is_some_and(|n| n.as_ref().is_none_or(|nd| nd.deleted))
                    {
                        return Err(CommitError::PreconditionFailed(format!(
                            "node '{nid}' does not exist"
                        )));
                    }
                    non_create.insert(nid.to_string());
                }
                staged.insert(nid, true);
            }
            _ => {}
        }
    }
    Ok(non_create)
}

fn normalize_precondition(p: Precondition) -> Precondition {
    match p {
        Precondition::NodeVersion { id, expected } => {
            Precondition::NodeVersion { id: id.trim().to_string(), expected }
        }
        Precondition::EdgeExists { src, dst, kind, exists } => {
            Precondition::EdgeExists { src: src.trim().to_string(), dst, kind, exists }
        }
        other @ Precondition::TableVersion { .. } => other,
    }
}

fn merge_preconditions(
    explicit: &[Precondition],
    recorded: Vec<Precondition>,
    non_create_patch_ids: &BTreeSet<String>,
) -> Vec<Precondition> {
    let mut out = Vec::with_capacity(explicit.len() + recorded.len());
    extend_unique(&mut out, explicit.iter().cloned().map(normalize_precondition));
    for p in recorded {
        let p = normalize_precondition(p);
        if matches!(
            &p,
            Precondition::NodeVersion { id, expected: 0 } if non_create_patch_ids.contains(id)
        ) {
            continue;
        }
        extend_unique(&mut out, [p]);
    }
    out
}

fn state_overlay_to_ops(
    state_versions: &BTreeMap<String, u64>,
    overlay: BTreeMap<String, Option<Value>>,
) -> Result<Vec<CommitOp>, CommitError> {
    let mut ops = Vec::new();
    for (key, val) in overlay {
        let sid = format_state_node_id(STORE_PRINCIPAL, &key).map_err(CommitError::Validation)?;
        match val {
            Some(body) => ops.push(CommitOp::PutNode {
                id: Some(sid),
                tags: vec!["state".to_string()],
                owner: STORE_PRINCIPAL.to_string(),
                body,
            }),
            None => {
                if state_versions.get(&sid).copied().unwrap_or(0) > 0 {
                    ops.push(CommitOp::DeleteNode {
                        id: sid,
                        actor: STORE_PRINCIPAL.to_string(),
                    });
                }
            }
        }
    }
    Ok(ops)
}

fn finalize_merged_ops(
    caller: &str,
    stamped_ops: &[CommitOp],
    _known_nodes: &BTreeMap<String, Option<Node>>,
    state_versions: &BTreeMap<String, u64>,
    overlay: BTreeMap<String, Option<Value>>,
    stamp_prov: Option<CommitProvenance>,
    initiating_principal: Option<&str>,
) -> Result<Vec<CommitOp>, CommitError> {
    let mut out = Vec::with_capacity(stamped_ops.len() + overlay.len());
    let mut staged_owners: BTreeMap<String, String> = BTreeMap::new();
    for op in stamped_ops {
        match op {
            CommitOp::PutNode { id, tags, owner, body } => {
                // Backends preserve `prev.owner` on live node updates and use `op.owner` as the
                // initial owner on fresh inserts plus the `node.put` event `actor` on updates.
                // Stamp `caller` whenever `owner` was omitted or matched `existing.owner` so the
                // event `actor` is always the authenticated caller while `prev.owner` stays intact.
                let final_owner = if owner == OMITTED_ACTOR || caller != STORE_PRINCIPAL {
                    caller.to_string()
                } else {
                    owner.clone()
                };
                out.push(CommitOp::PutNode {
                    id: id.clone(),
                    tags: tags.clone(),
                    owner: final_owner,
                    body: body.clone(),
                });
            }
            CommitOp::DeleteNode { id, .. } => {
                staged_owners.remove(id);
                out.push(op.clone());
            }
            CommitOp::EmitEvent { kind, actor, target, payload } if stamp_prov.is_some() => {
                let mut pl = payload.clone();
                if let (Some(p), Some(obj)) = (stamp_prov, pl.as_object_mut()) {
                    obj.insert("provenance".into(), json!(p.as_str()));
                    if let Some(init) = initiating_principal {
                        obj.insert("initiating_principal".into(), json!(init));
                    } else {
                        obj.remove("initiating_principal");
                    }
                }
                out.push(CommitOp::EmitEvent {
                    kind: kind.clone(),
                    actor: actor.clone(),
                    target: target.clone(),
                    payload: pl,
                });
            }
            other => out.push(other.clone()),
        }
    }
    out.extend(state_overlay_to_ops(state_versions, overlay)?);
    Ok(out)
}

fn explicit_preconditions_hold(backend: &dyn StoreBackend, pre: &[Precondition]) -> bool {
    for p in pre {
        match p {
            Precondition::NodeVersion { id, expected } => {
                let got = match backend.read(StoreRead::Node { id: id.trim().to_string() }) {
                    Ok(StoreReadResult::Node(Some(n))) if !n.deleted => n.version,
                    Ok(StoreReadResult::Node(_)) => 0,
                    _ => return false,
                };
                if got != *expected {
                    return false;
                }
            }
            Precondition::EdgeExists { src, dst, kind, exists } => {
                let k = validate_edge_kind(kind.as_deref()).ok();
                let found = match backend.read(StoreRead::Edges {
                    src: Some(src.trim().to_string()),
                    dst: Some(dst.as_str()),
                    kind: k,
                }) {
                    Ok(StoreReadResult::Edges(es)) => !es.is_empty(),
                    _ => return false,
                };
                if found != *exists {
                    return false;
                }
            }
            Precondition::TableVersion { table, pk, expected } => {
                let got = match backend
                    .read(StoreRead::TableGet { table: table.clone(), pk: pk.clone() })
                {
                    Ok(StoreReadResult::TableRow(Some(r))) => r.version.unwrap_or(1),
                    Ok(StoreReadResult::TableRow(None)) => 0,
                    _ => return false,
                };
                if got != *expected {
                    return false;
                }
            }
        }
    }
    true
}

async fn run_after_worker(
    weak_hooks: std::sync::Weak<StoreHooks>,
    weak_backend: std::sync::Weak<dyn StoreBackend>,
    mut rx: mpsc::UnboundedReceiver<AfterBatch>,
) {
    while let Some(batch) = rx.recv().await {
        let (Some(hooks), Some(backend)) = (weak_hooks.upgrade(), weak_backend.upgrade()) else {
            batch.root.dec();
            continue;
        };
        process_after_batch(&hooks, &backend, &batch).await;
        // Release upgraded strong refs before signaling `root.wait_drained()` so a caller that
        // drops the last `Store` right after `commit` returns closes the backend synchronously.
        drop(hooks);
        drop(backend);
        batch.root.dec();
    }
}

async fn dispatch_after_event(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    ctx: &Arc<Context>,
    call_meta: &CommitCallMeta,
    seq: u64,
    event: &Event,
    fence_token: Option<u64>,
) -> bool {
    let mut pending = std::collections::VecDeque::from([(event.clone(), call_meta.depth)]);
    let max_depth = ctx.max_event_depth.max(1);
    while let Some((cur_ev, depth)) = pending.pop_front() {
        if cur_ev.kind == EVENT_STORE_COMMIT_APPLY {
            let apply_meta = CommitCallMeta { depth, ..call_meta.clone() };
            if !apply_store_after_commit(
                hooks,
                backend,
                cur_ev.payload,
                apply_meta,
                seq,
                fence_token,
                &mut pending,
            )
            .await
            {
                return false;
            }
            continue;
        }
        let mut ordered: Vec<(usize, &impromptu_core::Func)> = ctx
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| matches_event(&f.on, &cur_ev.kind))
            .collect();
        ordered.sort_by_key(|(idx, f)| (f.priority, *idx));
        let step_meta = CommitCallMeta { depth, ..call_meta.clone() };
        const MAX_AFTER_STATE_CAS_ATTEMPTS: usize = 4;
        for (_, func) in ordered {
            for attempt in 0..MAX_AFTER_STATE_CAS_ATTEMPTS {
                let read_versions: Arc<Mutex<BTreeMap<String, u64>>> =
                    Arc::new(Mutex::new(BTreeMap::new()));
                let rec_state_fn = recording_after_state_fn(
                    Arc::clone(backend),
                    STORE_PRINCIPAL,
                    Arc::clone(&read_versions),
                );
                let inp = Input::new(&func.name, cur_ev.clone(), seq).with_ctx(Arc::clone(ctx));
                match TASK_COMMIT_META
                    .scope(step_meta.clone(), func.invoke(inp, Some(rec_state_fn)))
                    .await
                {
                    Ok(out) => {
                        if !out.state_patch.is_empty() {
                            let recorded =
                                read_versions.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            match persist_after_state_patch(
                                hooks,
                                backend,
                                out.state_patch,
                                &recorded,
                                &step_meta,
                                fence_token,
                            )
                            .await
                            {
                                Ok(true) => {}
                                Ok(false) => return false,
                                Err(CommitError::PreconditionFailed(_))
                                    if attempt + 1 < MAX_AFTER_STATE_CAS_ATTEMPTS =>
                                {
                                    // Concurrent `.before` or `.after` mutated a read `state:store:*`
                                    // node; re-run `func` against fresh state instead of clobbering
                                    // or emitting stale follow-up commits.
                                    continue;
                                }
                                Err(e) => {
                                    // Skip paired `out.emit` (e.g. stale `StoreAfterCommit`) so
                                    // follow-up mutations never commit without their state patch.
                                    hooks.record_after_error(format!(
                                        "after hook '{}' state_patch failed: {e}",
                                        func.name
                                    ));
                                    break;
                                }
                            }
                        }
                        for emitted in out.emit {
                            if depth + 1 >= max_depth {
                                hooks.record_after_error(
                                    CommitError::DepthExceeded { depth: depth + 1, max: max_depth }
                                        .to_string(),
                                );
                            } else {
                                pending.push_back((emitted, depth + 1));
                            }
                        }
                        break;
                    }
                    Err(e) => {
                        hooks.record_after_error(format!("after hook '{}' failed: {e}", func.name));
                        break;
                    }
                }
            }
        }
    }
    true
}

async fn persist_after_state_patch(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    patch: BTreeMap<String, Option<Value>>,
    recorded_versions: &BTreeMap<String, u64>,
    meta: &CommitCallMeta,
    fence_token: Option<u64>,
) -> Result<bool, CommitError> {
    let mut expected_versions: BTreeMap<String, u64> = recorded_versions.clone();
    let mut ops = Vec::with_capacity(patch.len());
    for (k, v) in patch {
        let sid = format_state_node_id(STORE_PRINCIPAL, &k).map_err(CommitError::Validation)?;
        let expected = match expected_versions.get(&sid) {
            Some(&ver) => ver,
            None => {
                let ver = match backend
                    .read(StoreRead::Node { id: sid.clone() })
                    .map_err(CommitError::Backend)?
                {
                    StoreReadResult::Node(Some(n)) if !n.deleted => n.version,
                    StoreReadResult::Node(_) => 0,
                    other => {
                        return Err(CommitError::Backend(format!(
                            "unexpected Node result for '{sid}': {other:?}"
                        )));
                    }
                };
                expected_versions.insert(sid.clone(), ver);
                ver
            }
        };
        match v {
            Some(body) => {
                ops.push(CommitOp::PutNode {
                    id: Some(sid),
                    tags: vec!["state".to_string()],
                    owner: STORE_PRINCIPAL.to_string(),
                    body,
                });
            }
            None => {
                if expected > 0 {
                    ops.push(CommitOp::DeleteNode { id: sid, actor: STORE_PRINCIPAL.to_string() });
                }
            }
        }
    }
    if ops.is_empty() {
        for (id, expected) in &expected_versions {
            let cur = match backend
                .read(StoreRead::Node { id: id.clone() })
                .map_err(CommitError::Backend)?
            {
                StoreReadResult::Node(Some(n)) if !n.deleted => n.version,
                StoreReadResult::Node(_) => 0,
                other => {
                    return Err(CommitError::Backend(format!(
                        "unexpected Node result for '{id}': {other:?}"
                    )));
                }
            };
            if cur != *expected {
                return Err(CommitError::PreconditionFailed(format!(
                    "node '{id}' version {cur} != expected {expected}"
                )));
            }
        }
        return Ok(true);
    }
    let preconditions: Vec<Precondition> = expected_versions
        .into_iter()
        .map(|(id, expected)| Precondition::NodeVersion { id, expected })
        .collect();
    match commit_fenced_as_store(hooks, backend, &preconditions, &ops, meta.clone(), fence_token)
        .await
    {
        FencedCommitOutcome::Committed(_) => Ok(true),
        FencedCommitOutcome::FenceLost => Ok(false),
        FencedCommitOutcome::Failed(e) => Err(e),
    }
}

/// Filters ambient `IMP_STORE_PLUGIN_ROOTS` entries for standalone OOP store
/// binaries (e.g. `impromptu-postgres-store`) that do not link the host's
/// in-process store-plugin built-ins.
///
/// An ambient root is skipped only when it is neither registered in-process nor
/// backed by an executable on disk, AND the operator did not explicitly enable,
/// grant capabilities to, or override `cmd` for it (or any of its store-scoped
/// groups). Explicitly enabled/granted roots and `[plugins].paths` entries stay
/// strictly fail-closed. Declared `isolated_edge_kinds` from enabled skipped
/// manifests are returned so pub/sub edge isolation still applies before the
/// first commit.
fn filter_ungranted_missing_store_roots(
    cfg_path: Option<&Path>,
    roots: &[std::path::PathBuf],
) -> Result<(Vec<std::path::PathBuf>, Vec<String>), String> {
    use crate::plugin_bridge::{
        is_store_backend_plugin, load_spec_from_path, policy_for_plugin, resolve_command_program,
    };
    use impromptu_core::plugin::{is_spec_enabled_in_config, lookup_builtin_for_spec};

    if roots.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let root_val = cfg_path
        .filter(|p| p.exists())
        .map(crate::daemon::local_io::load_config_json)
        .transpose()?;
    let root_obj = root_val.as_ref().and_then(Value::as_object);
    let mut kept = Vec::with_capacity(roots.len());
    let mut skipped_isolated = Vec::new();
    for root in roots {
        let manifest_ok = if root.is_dir() {
            root.join("plugin.toml").is_file()
        } else {
            root.is_file()
        };
        if !manifest_ok {
            continue;
        }
        let mut spec = load_spec_from_path(root, cfg_path)?;
        if !spec.is_store_oop_eligible()
            || is_store_backend_plugin(&spec.name)
            || spec.cmd.is_empty()
            || lookup_builtin_for_spec(&spec).is_some()
        {
            kept.push(root.clone());
            continue;
        }
        let policy = policy_for_plugin(cfg_path, &spec.name)?;
        let mut explicitly_requested = policy.enabled == Some(true)
            || policy.grant_manifest
            || policy.allow.is_some()
            || policy.cmd.is_some()
            || spec.cmd_overridden
            || !spec.allowed.0.is_empty();
        if !explicitly_requested {
            for group in spec.groups_in_scope("store") {
                if policy_for_plugin(cfg_path, &group.name)?.enabled == Some(true) {
                    explicitly_requested = true;
                    break;
                }
            }
        }
        if explicitly_requested {
            kept.push(root.clone());
            continue;
        }
        let prog = &spec.cmd[0];
        let Ok(resolved) = resolve_command_program(prog, &spec) else {
            kept.push(root.clone());
            continue;
        };
        let is_bare = !prog.contains('/') && !prog.contains('\\');
        let exists = resolved.is_file()
            || (is_bare && crate::rpc_backend::resolve_bare_store_exe(prog, false).is_file());
        if exists {
            kept.push(root.clone());
            continue;
        }
        spec.scope = Some("store".to_string());
        if is_spec_enabled_in_config(&spec, root_obj, None, None) {
            skipped_isolated.extend(spec.isolated_edge_kinds);
        }
    }
    Ok((kept, skipped_isolated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::{Func, Output};

    #[test]
    fn before_event_meta_and_payload_honor_caller_privilege_ceiling() {
        let make_recorded = |fixed_auth: Option<CommitPrivilege>| {
            let s = crate::in_memory_store();
            let events = Arc::new(Mutex::new(Vec::<(Value, Option<Value>)>::new()));
            let ev_cb = Arc::clone(&events);
            s.mutate_hook_context(move |ctx| {
                if let Some(privilege) = fixed_auth {
                    ctx.extensions.insert(CommitAuthResolver::new(move |_, _| {
                        Ok(Some(CommitCallerAuth {
                            multi_user: false,
                            privilege,
                            provenance: None,
                            initiating_principal: None,
                        }))
                    }));
                }
                ctx.func(
                    Func::on("rec_priv_ev", [EVENT_STORE_COMMIT_BEFORE], move |inp, _| {
                        let ev_cb = Arc::clone(&ev_cb);
                        async move {
                            ev_cb.lock().unwrap().push((
                                inp.event.meta.clone(),
                                inp.event.payload.get("meta").cloned(),
                            ));
                            Ok(Output::default())
                        }
                    })
                    .with_priority(-200),
                );
                Ok(())
            })
            .unwrap();
            (s, events)
        };
        let note = |id: &str| {
            [CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }]
        };
        let req = Some(CommitProvenance::Request);
        let untrusted = Some(CommitProvenance::UntrustedData);

        let (s, events) = make_recorded(None);
        for (idx, (prov, raw_cp, want_ev, want_payload)) in [
            (req, None, None, true),
            (req, Some(CommitPrivilege::Owner), Some("none"), true),
            (req, Some(CommitPrivilege::Admin), Some("admin"), true),
            (req, Some(CommitPrivilege::None), Some("none"), true),
            (None, Some(CommitPrivilege::None), Some("none"), true),
            (None, None, None, false),
        ]
        .into_iter()
        .enumerate()
        {
            events.lock().unwrap().clear();
            s.commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &note(&format!("n:noauth-{idx}")),
                CommitMeta { provenance: prov, caller_privilege: raw_cp, ..Default::default() },
            )
            .unwrap();
            let seen = events.lock().unwrap();
            assert_eq!(seen.len(), 1, "noauth {idx}");
            let (ref ev_meta, ref payload_meta) = seen[0];
            assert_eq!(
                ev_meta.get("caller_privilege").and_then(Value::as_str),
                want_ev,
                "noauth {idx} ev_meta: {ev_meta}"
            );
            if want_payload {
                assert_eq!(payload_meta.as_ref(), Some(ev_meta), "noauth {idx} payload.meta");
            } else {
                assert!(payload_meta.is_none(), "noauth {idx} payload.meta must be omitted");
            }
        }

        for base_priv in [CommitPrivilege::Owner, CommitPrivilege::Admin] {
            let (s, events) = make_recorded(Some(base_priv));
            for (idx, (prov, raw_cp, want_ev, want_payload)) in [
                (None, Some(CommitPrivilege::None), "none", true),
                (req, Some(CommitPrivilege::None), "none", true),
                (untrusted, None, "none", true),
                (req, None, base_priv.as_str(), true),
                (None, Some(CommitPrivilege::Admin), "admin", true),
                (None, None, base_priv.as_str(), false),
            ]
            .into_iter()
            .enumerate()
            {
                events.lock().unwrap().clear();
                s.commit_with_meta(
                    &Caller::new("human:alice"),
                    &[],
                    &note(&format!("n:su-{}-{idx}", base_priv.as_str())),
                    CommitMeta { provenance: prov, caller_privilege: raw_cp, ..Default::default() },
                )
                .unwrap();
                let seen = events.lock().unwrap();
                let (ref ev_meta, ref payload_meta) = seen[0];
                assert_eq!(ev_meta.get("multi_user"), Some(&json!(false)));
                assert_eq!(
                    ev_meta.get("caller_privilege").and_then(Value::as_str),
                    Some(want_ev),
                    "{base_priv:?} {idx} ev_meta: {ev_meta}"
                );
                if want_payload {
                    assert_eq!(payload_meta.as_ref(), Some(ev_meta), "{base_priv:?} {idx} payload.meta");
                } else {
                    assert!(payload_meta.is_none(), "{base_priv:?} {idx} payload.meta omitted");
                }
            }
        }
    }
}
