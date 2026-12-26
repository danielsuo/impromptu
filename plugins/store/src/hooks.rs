//! `Store` commit-hook pipeline (`store.commit.before` / `store.commit.after`), read-recording +
//! write-overlay `StateFn`, monotonic non-recursive `after_cursor` replay, non-panicking sync/async
//! commit bridge, and `scoped_state_fn` / `scoped_state_put_fn` adapters.

use crate::backend::{
    extend_unique, normalize_filter_tags, normalize_tag, opt_trimmed,
    stamp_ops_for_caller, validate_commit_inputs, validate_edge_kind, Caller, CommitError,
    CommitOp, CommitResult, Edge, Handle, Node, Precondition, StoreBackend, StoreEvent, StoreRead,
    StoreReadResult, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::orm::{
    EdgeSchema, GraphSchemaHandle, GraphSchemaProvider, GraphSchemaRegistry, NodeSchema, TypedEdge,
    TypedNode,
};
use crate::policy::{
    format_state_node_id, ProtectedWrites, PERMISSION_DENIED_PREFIX, PROTECTED_WRITES_PLUGIN,
};
use impromptu_core::{
    matches_event, BoxFut, Context, Event, Input, Output, Plugin, StateFn, StatePutFn,
};
use impromptu_turn::plugin::ExecPlugins;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};
use tokio::runtime::RuntimeFlavor;
use tokio::sync::{mpsc, Notify, OnceCell};

pub const EVENT_STORE_COMMIT_BEFORE: &str = "store.commit.before";
pub const EVENT_STORE_COMMIT_AFTER: &str = "store.commit.after";
pub const EVENT_STORE_COMMIT_APPLY: &str = "store.commit.apply";
pub const DEFAULT_MAX_COMMIT_DEPTH: u32 = 16;
pub const MAX_DISTRIBUTED_BEFORE_RETRIES: usize = 3;

/// Follow-up atomic `Store` commit requested by a post-commit / `cron.tick` store-scope `Func`
/// via [`EVENT_STORE_COMMIT_APPLY`] (rejected inside `store.commit.before` and non-store plugins).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct StoreAfterCommit {
    #[serde(default)]
    pub preconditions: Vec<Precondition>,
    #[serde(default)]
    pub ops: Vec<CommitOp>,
    #[serde(default)]
    pub on_ok_emit: Vec<Event>,
}

impl StoreAfterCommit {
    pub fn into_event(self) -> Event {
        Event::new(
            EVENT_STORE_COMMIT_APPLY,
            serde_json::to_value(self).unwrap_or(Value::Null),
        )
    }
}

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
}

tokio::task_local! {
    static TASK_COMMIT_META: CommitCallMeta;
}

pub(crate) fn current_commit_meta() -> CommitCallMeta {
    TASK_COMMIT_META.try_with(Clone::clone).unwrap_or_default()
}

struct AfterBatch {
    events: Vec<StoreEvent>,
    head_seq: u64,
    before_emits: Vec<Event>,
    depth: u32,
    replay: bool,
    root: RootCascade,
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
    commit_gate: tokio::sync::Mutex<()>,
    after_tx: mpsc::UnboundedSender<AfterBatch>,
    after_errors: Mutex<Vec<String>>,
    oop_plugins: Mutex<Option<ExecPlugins>>,
    oop_load_once: OnceCell<usize>,
    init_done: std::sync::atomic::AtomicBool,
    init_lock: Mutex<()>,
    cron_started: std::sync::atomic::AtomicBool,
    cron_cancel: tokio_util::sync::CancellationToken,
    runtime: OwnedHookRuntime,
}

impl Drop for StoreHooks {
    fn drop(&mut self) {
        self.cron_cancel.cancel();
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
        let hooks = Arc::new(Self {
            store_id: store_id.into(),
            backend: Arc::downgrade(&backend),
            ctx: RwLock::new(Arc::new(ctx)),
            policy: RwLock::new(policy),
            schema_registry: RwLock::new(schema_registry),
            commit_gate: tokio::sync::Mutex::new(()),
            after_tx,
            after_errors: Mutex::new(Vec::new()),
            oop_plugins: Mutex::new(None),
            oop_load_once: OnceCell::new(),
            init_done: std::sync::atomic::AtomicBool::new(false),
            init_lock: Mutex::new(()),
            cron_started: std::sync::atomic::AtomicBool::new(false),
            cron_cancel: tokio_util::sync::CancellationToken::new(),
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
    }

    /// Atomically updates the active [`ProtectedWrites`] policy installed on this hook engine
    /// while preserving its shared [`GraphSchemaHandle`] (zero split-brain between
    /// `register_graph_schemas`/`set_enforce_registered_schemas` and pre-commit enforcement).
    /// Returns `Ok(false)` when `ProtectedWrites` is not active or no fields changed.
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
        let mut pguard = self.policy.write().unwrap_or_else(|e| e.into_inner());
        let Some(current) = pguard.as_ref() else {
            return Ok(false);
        };
        let mut next = current.shared_clone();
        f(&mut next);
        next.set_schema_handle(shared_handle);
        if &next == current {
            return Ok(false);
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

    pub fn store_id(&self) -> &str {
        &self.store_id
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
        *guard = Arc::new(next);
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
                let resolved_cfg = impromptu_core::config::resolve_config_path(cfg_path);
                let (spawnable_roots, skipped_isolated) =
                    filter_ungranted_missing_store_roots(resolved_cfg.as_deref(), roots)?;
                let mut exec =
                    ExecPlugins::from_store_config_with_roots(cfg_path, &spawnable_roots)?;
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
        let weak_backend = Arc::downgrade(&backend);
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
                    break;
                }
                if !hooks.has_subscribers("cron.tick") {
                    continue;
                }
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
        });
    }

    pub async fn shutdown_oop_plugins(&self) {
        self.cron_cancel.cancel();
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

        let dedupe_caller = if meta.client_op_id.is_some() {
            crate::backend::canonical_caller_principal(&caller.principal)
                .map_err(CommitError::Validation)?
        } else {
            caller.principal.clone()
        };
        let stamped = stamp_ops_for_caller(&dedupe_caller, ops);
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
                    delegated_tags: Vec::new(),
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

            if let Some(ref dm) = dedupe_meta {
                if let (Some(op_id), Some(req_hash)) =
                    (dm.client_op_id.as_deref(), dm.request_hash.as_deref())
                {
                    if let Some(cached) =
                        backend.lookup_commit_dedupe(&dedupe_caller, op_id, req_hash)?
                    {
                        return Ok(cached);
                    }
                }
            }

            let mut attempt = 0usize;
            let committed = loop {
                attempt += 1;
                let step1 = self
                    .run_before_hooks(
                        backend,
                        &ctx,
                        caller,
                        preconditions,
                        &stamped,
                        &meta,
                    )
                    .await?;
                let merged_ops = finalize_merged_ops(
                    &caller.principal,
                    &stamped,
                    &step1.known_nodes,
                    &step1.recorded_state_versions,
                    step1.state_overlay,
                )?;
                let non_create_patch_ids =
                    collect_non_create_patch_ids(preconditions, &merged_ops, &step1.known_nodes)?;
                let merged_pre =
                    merge_preconditions(preconditions, step1.recorded_pre, &non_create_patch_ids);
                let commit_res = match &dedupe_meta {
                    Some(dm) => {
                        backend.commit_with_meta(&dedupe_caller, &merged_pre, &merged_ops, dm)
                    }
                    None => backend.commit(&merged_pre, &merged_ops),
                };
                match commit_res {
                    Ok(res) => break (res, step1.emits),
                    Err(CommitError::PreconditionFailed(msg))
                        if distributed
                            && attempt < max_attempts
                            && explicit_preconditions_hold(backend.as_ref(), preconditions) =>
                    {
                        let _ = msg;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };

            // Enqueue `.after` while still ordered by `commit_gate` (preserving strict `head_seq`
            // order), then IMMEDIATELY drop `gate_guard` before any `.after` execution or await.
            // Deduplicated replays never re-fire `.after` subscribers.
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
                    root: root.clone(),
                };
                if self.after_tx.send(batch).is_err() {
                    root.dec();
                }
            }
            drop(gate_guard);
            committed
        };
        // `commit_gate` is guaranteed released here.
        let _ = before_emits;
        if is_top_level {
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
    ) -> Result<CommitResult, CommitError> {
        let mut meta = current_commit_meta();
        if !commit_meta.delegated_tags.is_empty() {
            meta.delegated_tags.extend(commit_meta.delegated_tags);
        }
        meta.client_op_id = commit_meta.client_op_id;
        meta.request_hash = commit_meta.request_hash;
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
                root: root.clone(),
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
            match backend.commit(&snap.preconditions, &ops) {
                Ok(res) => break (outputs, emits, Some(res)),
                Err(CommitError::PreconditionFailed(_)) if distributed && attempt < max_attempts => {
                    continue;
                }
                Err(e) => return Err(e),
            }
        };
        let root = RootCascade::new();
        if committed.is_some() || !emits.is_empty() {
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
                    root: root.clone(),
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
        caller: &Caller,
        preconditions: &[Precondition],
        stamped_ops: &[CommitOp],
        meta: &CommitCallMeta,
    ) -> Result<BeforeHookOutcome, CommitError> {
        let mut ordered: Vec<(usize, &impromptu_core::Func)> = ctx
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| matches_event(&f.on, EVENT_STORE_COMMIT_BEFORE))
            .collect();
        if ordered.is_empty() {
            return Ok(BeforeHookOutcome::default());
        }
        ordered.sort_by_key(|(idx, f)| (f.priority, *idx));

        let recorder = Arc::new(BeforeStateRecorder::new(Arc::clone(backend)));
        let state_fn = recorder.as_state_fn();
        let seq = read_head_seq(backend.as_ref());
        let payload = json!({
            "store_id": self.store_id,
            "caller": caller.principal,
            "preconditions": preconditions,
            "ops": stamped_ops,
        });
        let ev_meta = if meta.delegated_tags.is_empty() {
            json!({ "commit_depth": meta.depth })
        } else {
            json!({
                "commit_depth": meta.depth,
                "delegated_tags": meta.delegated_tags,
            })
        };
        let event = Event::new(EVENT_STORE_COMMIT_BEFORE, payload).with_meta(ev_meta);
        let call_meta = CommitCallMeta {
            depth: meta.depth,
            in_before: true,
            root: meta.root.clone(),
            delegated_tags: meta.delegated_tags.clone(),
            client_op_id: None,
            request_hash: None,
        };

        let mut emits = Vec::new();
        for (_, func) in ordered {
            let inp = Input::new(&func.name, event.clone(), seq).with_ctx(Arc::clone(ctx));
            let res = TASK_COMMIT_META
                .scope(call_meta.clone(), func.invoke(inp, Some(state_fn.clone())))
                .await;
            match res {
                Ok(out) => {
                    if !out.state_patch.is_empty() {
                        recorder.apply_patch(&out.state_patch);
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
                        emits.extend(out.emit);
                    }
                }
                Err(reason) => {
                    return Err(map_before_error(&func.name, reason));
                }
            }
        }
        let snap = recorder.finish();
        Ok(BeforeHookOutcome {
            recorded_pre: snap.preconditions,
            known_nodes: snap.known_nodes,
            recorded_state_versions: snap.state_versions,
            state_overlay: snap.overlay,
            emits,
        })
    }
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
}

#[derive(Default)]
struct RecorderState {
    node_versions: BTreeMap<String, u64>,
    known_nodes: BTreeMap<String, Option<Node>>,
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
            return exec_table_state_query(self.backend.as_ref(), tbl);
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
        let mut preconditions = Vec::with_capacity(g.node_versions.len() + g.edge_checks.len());
        for (id, expected) in &g.node_versions {
            preconditions.push(Precondition::NodeVersion { id: id.clone(), expected: *expected });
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

fn merge_preconditions(
    explicit: &[Precondition],
    recorded: Vec<Precondition>,
    non_create_patch_ids: &BTreeSet<String>,
) -> Vec<Precondition> {
    let explicit_node_ids: BTreeSet<&str> = explicit
        .iter()
        .filter_map(|p| match p {
            Precondition::NodeVersion { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let mut out = explicit.to_vec();
    for p in recorded {
        match &p {
            Precondition::NodeVersion { id, .. } if explicit_node_ids.contains(id.as_str()) => {
                continue;
            }
            Precondition::NodeVersion { id, expected: 0 }
                if non_create_patch_ids.contains(id.trim()) =>
            {
                continue;
            }
            _ => extend_unique(&mut out, [p]),
        }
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
                let got = match backend.read(StoreRead::Node { id: id.clone() }) {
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
                    src: Some(src.clone()),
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

async fn process_after_batch(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    batch: &AfterBatch,
) {
    let ctx = hooks.context_snapshot();
    let call_meta = CommitCallMeta {
        depth: batch.depth,
        in_before: false,
        root: Some(batch.root.clone()),
        delegated_tags: Vec::new(),
        client_op_id: None,
        request_hash: None,
    };

    // 1. Dispatch any buffered `.before` emits now that the commit is durable.
    for ev in &batch.before_emits {
        dispatch_after_event(hooks, backend, &ctx, &call_meta, batch.head_seq, ev).await;
    }

    // 2. Dispatch each committed `StoreEvent` to `store.commit.after` subscribers in `seq` order,
    //    advancing `after_cursor` monotonically out-of-band after each event.
    let has_after = has_after_subscribers(&ctx);
    for ev in &batch.events {
        if has_after {
            let payload = serde_json::to_value(ev).unwrap_or(Value::Null);
            let after_ev = Event::new(EVENT_STORE_COMMIT_AFTER, payload).with_meta(json!({
                "store_id": hooks.store_id,
                "seq": ev.seq,
                "head_seq": batch.head_seq,
                "commit_depth": batch.depth,
                "replay": batch.replay,
            }));
            dispatch_after_event(hooks, backend, &ctx, &call_meta, ev.seq, &after_ev).await;
        }
        if ev.seq > 0 {
            if let Err(e) = backend.advance_after_cursor(ev.seq) {
                hooks.record_after_error(format!("advance_after_cursor({}): {e}", ev.seq));
            }
        }
    }
    if batch.head_seq > 0 {
        if let Err(e) = backend.advance_after_cursor(batch.head_seq) {
            hooks.record_after_error(format!("advance_after_cursor({}): {e}", batch.head_seq));
        }
    }
}

async fn dispatch_after_event(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    ctx: &Arc<Context>,
    call_meta: &CommitCallMeta,
    seq: u64,
    event: &Event,
) {
    let mut pending = std::collections::VecDeque::from([(event.clone(), call_meta.depth)]);
    let max_depth = ctx.max_event_depth.max(1);
    while let Some((cur_ev, depth)) = pending.pop_front() {
        if cur_ev.kind == EVENT_STORE_COMMIT_APPLY {
            match serde_json::from_value::<StoreAfterCommit>(cur_ev.payload) {
                Ok(req) if !req.ops.is_empty() => {
                    let apply_meta = CommitCallMeta { depth, ..call_meta.clone() };
                    match hooks
                        .commit_async(
                            backend,
                            &Caller::store(),
                            &req.preconditions,
                            &req.ops,
                            apply_meta,
                        )
                        .await
                    {
                        Ok(res) => {
                            let stamp_seq = res.head_seq.max(seq);
                            for mut follow in req.on_ok_emit {
                                if follow.payload.is_object()
                                    && follow.payload.get("source_seq").is_none()
                                    && stamp_seq > 0
                                {
                                    follow.payload["source_seq"] = json!(stamp_seq);
                                }
                                pending.push_back((follow, depth));
                            }
                        }
                        // Benign CAS race (e.g. a concurrent unblocker/liveness sweep already won):
                        // skip `on_ok_emit` so duplicate downstream notifications never fire.
                        Err(CommitError::PreconditionFailed(_)) => {}
                        Err(e) => {
                            hooks.record_after_error(format!(
                                "{EVENT_STORE_COMMIT_APPLY} failed: {e}"
                            ));
                        }
                    }
                }
                Ok(req) => {
                    for follow in req.on_ok_emit {
                        pending.push_back((follow, depth));
                    }
                }
                Err(e) => {
                    hooks.record_after_error(format!("invalid {EVENT_STORE_COMMIT_APPLY}: {e}"));
                }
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
                            )
                            .await
                            {
                                Ok(()) => {}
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
}

async fn persist_after_state_patch(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    patch: BTreeMap<String, Option<Value>>,
    recorded_versions: &BTreeMap<String, u64>,
    meta: &CommitCallMeta,
) -> Result<(), CommitError> {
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
        return Ok(());
    }
    let preconditions: Vec<Precondition> = expected_versions
        .into_iter()
        .map(|(id, expected)| Precondition::NodeVersion { id, expected })
        .collect();
    hooks
        .commit_async(backend, &Caller::store(), &preconditions, &ops, meta.clone())
        .await
        .map(|_| ())
}

// ---------------------------------------------------------------------------
// Public `StateFn` / `StatePutFn` Store adapters (graph queries + scoped `state:<actor>:<key>`)
// ---------------------------------------------------------------------------

fn recording_after_state_fn(
    backend: Arc<dyn StoreBackend>,
    actor_namespace: &str,
    read_versions: Arc<Mutex<BTreeMap<String, u64>>>,
) -> StateFn {
    let ns = actor_namespace.trim().to_string();
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let res = read_state_key_inner(backend.as_ref(), &ns, &key, Some(&read_versions));
        Box::pin(async move { res })
    })
}

pub fn store_read_state_fn(backend: Arc<dyn StoreBackend>, actor_namespace: &str) -> StateFn {
    let ns = actor_namespace.trim().to_string();
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let res = read_state_key_inner(backend.as_ref(), &ns, &key, None);
        Box::pin(async move { res })
    })
}

pub fn store_write_state_fn(store: crate::store::Store, actor: &str) -> StatePutFn {
    let caller = Caller::raw(actor.trim().to_string());
    Arc::new(move |patch: BTreeMap<String, Option<Value>>| -> BoxFut<Result<(), String>> {
        let store = store.clone();
        let caller = caller.clone();
        Box::pin(async move {
            if patch.is_empty() {
                return Ok(());
            }
            let mut ops = Vec::with_capacity(patch.len());
            for (key, val) in patch {
                let sid = format_state_node_id(&caller.principal, &key)?;
                match val {
                    Some(body) => ops.push(CommitOp::PutNode {
                        id: Some(sid),
                        tags: vec!["state".to_string()],
                        owner: caller.principal.clone(),
                        body,
                    }),
                    None => {
                        if store.node_get(&sid)?.is_some_and(|n| !n.deleted) {
                            ops.push(CommitOp::DeleteNode {
                                id: sid,
                                actor: caller.principal.clone(),
                            });
                        }
                    }
                }
            }
            if ops.is_empty() {
                return Ok(());
            }
            store.commit_async_as(&caller, &[], &ops).await.map(|_| ()).map_err(String::from)
        })
    })
}

fn read_state_key_inner(
    backend: &dyn StoreBackend,
    actor_namespace: &str,
    key: &str,
    read_versions: Option<&Mutex<BTreeMap<String, u64>>>,
) -> Result<Option<Value>, String> {
    if let Some(id) = key.strip_prefix("node:") {
        let node = match backend.read(StoreRead::Node { id: id.trim().to_string() })? {
            StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
            other => return Err(format!("unexpected Node result: {other:?}")),
        };
        return node.map(|n| serde_json::to_value(n).map_err(|e| e.to_string())).transpose();
    }
    if let Some(id) = key.strip_prefix("tag_entries:") {
        let entries = match backend.read(StoreRead::NodeTagEntries {
            id: Some(id.trim().to_string()),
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
    if key == "nodes" || key.starts_with("nodes?") {
        let nodes = exec_nodes_state_query(backend, key)?;
        return serde_json::to_value(nodes).map(Some).map_err(|e| e.to_string());
    }
    if key == "edges" || key.starts_with("edges?") {
        let (_, _, _, edges) = exec_edges_state_query(backend, key)?;
        return serde_json::to_value(edges).map(Some).map_err(|e| e.to_string());
    }
    if key == "events" || key.starts_with("events?") {
        let events = exec_events_state_query(backend, key)?;
        return serde_json::to_value(events).map(Some).map_err(|e| e.to_string());
    }
    if key == "head_seq" {
        return Ok(Some(json!(read_head_seq(backend))));
    }
    if let Some(tbl) = key.strip_prefix("table:") {
        return exec_table_state_query(backend, tbl);
    }
    let sid = format_state_node_id(actor_namespace, key)?;
    match backend.read(StoreRead::Node { id: sid.clone() })? {
        StoreReadResult::Node(Some(n)) if !n.deleted => {
            if let Some(rv) = read_versions {
                rv.lock().unwrap_or_else(|e| e.into_inner()).entry(sid).or_insert(n.version);
            }
            Ok(Some(n.body))
        }
        StoreReadResult::Node(_) => {
            if let Some(rv) = read_versions {
                rv.lock().unwrap_or_else(|e| e.into_inner()).entry(sid).or_insert(0);
            }
            Ok(None)
        }
        other => Err(format!("unexpected Node result: {other:?}")),
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let nib = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (nib(bytes[i + 1]), nib(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_pairs(key: &str) -> Vec<(String, String)> {
    let Some((_, qs)) = key.split_once('?') else {
        return Vec::new();
    };
    qs.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(p), String::new()),
        })
        .collect()
}

fn push_csv_tags(dst: &mut Vec<String>, raw: &str) -> Result<(), String> {
    for item in raw.split(',') {
        let t = item.trim();
        if !t.is_empty() {
            dst.push(normalize_tag(t)?);
        }
    }
    Ok(())
}

fn exec_nodes_state_query(backend: &dyn StoreBackend, key: &str) -> Result<Vec<Node>, String> {
    let mut owner = None;
    let mut tags = Vec::new();
    let mut any_tags = Vec::new();
    let mut exclude_tags = Vec::new();
    let mut limit = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "owner" => owner = opt_trimmed(Some(&v)),
            "tag" | "tags" => push_csv_tags(&mut tags, &v)?,
            "any_tag" | "any_tags" => push_csv_tags(&mut any_tags, &v)?,
            "exclude_tag" | "exclude_tags" => push_csv_tags(&mut exclude_tags, &v)?,
            "limit" => {
                limit = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|e| format!("invalid nodes?limit '{v}': {e}"))?,
                );
            }
            other => return Err(format!("unknown nodes query parameter '{other}'")),
        }
    }
    match backend.read(StoreRead::Nodes {
        owner,
        tags: normalize_filter_tags(&tags)?,
        any_tags: normalize_filter_tags(&any_tags)?,
        exclude_tags: normalize_filter_tags(&exclude_tags)?,
        order_by: None,
        limit,
    })? {
        StoreReadResult::Nodes(ns) => Ok(ns),
        other => Err(format!("unexpected Nodes result: {other:?}")),
    }
}

type EdgeQueryOutcome = (Option<String>, Option<String>, Option<String>, Vec<Edge>);

fn exec_edges_state_query(
    backend: &dyn StoreBackend,
    key: &str,
) -> Result<EdgeQueryOutcome, String> {
    let mut src = None;
    let mut dst = None;
    let mut kind = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "src" => src = opt_trimmed(Some(&v)),
            "dst" => dst = opt_trimmed(Some(&v)),
            "kind" => {
                let k = validate_edge_kind(Some(&v))?;
                kind = if k.is_empty() { None } else { Some(k) };
            }
            other => return Err(format!("unknown edges query parameter '{other}'")),
        }
    }
    let edges = match backend.read(StoreRead::Edges {
        src: src.clone(),
        dst: dst.clone(),
        kind: kind.clone(),
    })? {
        StoreReadResult::Edges(es) => es,
        other => return Err(format!("unexpected Edges result: {other:?}")),
    };
    Ok((src, dst, kind, edges))
}

fn exec_events_state_query(
    backend: &dyn StoreBackend,
    key: &str,
) -> Result<Vec<StoreEvent>, String> {
    let mut since_seq = 0u64;
    let mut limit = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "since" | "since_seq" => {
                since_seq = v
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| format!("invalid events?since '{v}': {e}"))?;
            }
            "limit" => {
                limit = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|e| format!("invalid events?limit '{v}': {e}"))?,
                );
            }
            other => return Err(format!("unknown events query parameter '{other}'")),
        }
    }
    match backend.read(StoreRead::EventsSince { since_seq, limit })? {
        StoreReadResult::Events(es) => Ok(es),
        other => Err(format!("unexpected Events result: {other:?}")),
    }
}

fn exec_table_state_query(
    backend: &dyn StoreBackend,
    raw: &str,
) -> Result<Option<Value>, String> {
    const DEFAULT_LIMIT: usize = 1_000;
    const MAX_LIMIT: usize = 10_000;
    let name_part = raw.split('?').next().unwrap_or(raw).trim();
    let table = crate::backend::validate_sql_ident("table", name_part)?.to_string();
    let mut limit = DEFAULT_LIMIT;
    let mut file: Option<String> = None;
    for (k, v) in parse_query_pairs(raw) {
        match k.as_str() {
            "limit" => {
                limit = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("invalid table:{table}?limit '{v}': {e}"))?
                    .min(MAX_LIMIT);
            }
            "file" => {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    file = Some(trimmed.to_string());
                }
            }
            other => return Err(format!("unknown table query parameter '{other}'")),
        }
    }
    let sib = match file.as_deref() {
        Some(f) => {
            let primary_base =
                backend.path().and_then(|p| p.file_name()).and_then(|n| n.to_str());
            let clean = crate::backend::validate_sibling_filename(f, primary_base)?;
            if let Some(pp) = backend.path() {
                let base_dir = pp
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let sib_path = base_dir.join(&clean);
                match std::fs::symlink_metadata(&sib_path) {
                    Ok(m) if !m.file_type().is_symlink() && m.is_file() => {}
                    Ok(_) => {
                        return Err(format!(
                            "sibling store target '{}' is not a regular file",
                            sib_path.display()
                        ));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(Some(Value::Array(Vec::new())));
                    }
                    Err(e) => {
                        return Err(format!(
                            "failed to stat sibling store '{}': {e}",
                            sib_path.display()
                        ));
                    }
                }
            }
            backend.open_sibling(&clean)?
        }
        None => None,
    };
    let target: &dyn StoreBackend = sib.as_deref().unwrap_or(backend);
    let query = crate::backend::TableQuery::new().limit(limit);
    match target.read(StoreRead::TableQuery { table, query }) {
        Ok(StoreReadResult::TableRows(rows)) => Ok(Some(Value::Array(
            rows.iter()
                .map(|r| crate::plugin_bridge::row_to_json(r, crate::plugin_bridge::RowFormat::Flat))
                .collect(),
        ))),
        Ok(other) => Err(format!("unexpected TableRows result: {other:?}")),
        Err(e) if e.contains("is not registered") || e.contains("no such table") => Ok(None),
        Err(e) => Err(e),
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
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, is_store_backend_plugin, load_spec_from_path,
        lookup_builtin_for_spec, policy_for_plugin, resolve_command_program,
    };

    if roots.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let root_val = cfg_path
        .filter(|p| p.exists())
        .map(impromptu_core::config::load_config_json)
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
