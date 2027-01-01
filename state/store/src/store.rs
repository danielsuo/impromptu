//! Pluggable graph [`Store`] facade, [`StoreError`], steer/ID helpers, and ORM convenience methods.

use crate::backend::{
    canonical_caller_principal, epoch_now_ms, is_actor_principal, is_unregistered_table_err,
    next_node_id, normalize_tag,
    normalize_tags, opt_trimmed, resolve_put_node_owner, stamp_ops_for_caller, validate_commit_inputs,
    validate_edge_kind, validate_id, validate_put_edge_kind,
    validate_snapshot_reads, Caller,
    ClockFn, CommitError, CommitMeta, CommitOp, CommitResult, Edge, EventQuery, EventsPageQuery,
    EventsPageResult, Handle,
    IncomingTreeQuery,
    IncomingTreeResult, Node, NodePutReq, NodeQuery, NodeTagEntry, OpCompletion, OpReserveResult,
    OpStatusRecord, Precondition, StoreBackend, StoreEvent, StoreFileAction, StoreFileResult,
    StoreRead, StoreReadResult, StoreSnapshot, StoreSubscription, StoreSyncMeta, TagCount,
    TaggedPageQuery, TaggedPageResult, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::hooks::{
    current_commit_meta, store_read_state_fn, store_write_state_fn, StoreHooks,
};
use crate::orm::{
    prepare_typed_node, EdgeBackfillReport, EdgeBackfillRule, EdgeKind, EdgeSchema, Filter,
    GraphSchemaProvider, GraphSchemaRegistry, GraphValidationIssue, GraphValidationReport,
    NodeSchema, RowData, SqlVal, StoreRecord, TableQuery,
    TableSchema, TableSpec, TypedEdge, TypedEdgeRecord, TypedNode, VersionedNode, VersionedRow,
};
use crate::pipeline::{CommitNormalizer, CommitValidator};
use crate::policy::{
    closed_subscription, execute_scoped_active_nodes_page, execute_scoped_read,
    execute_scoped_try_read_table_spec, lookup_scoped_commit_dedupe, mint_child_scope_token,
    mint_scope_token, parse_scope_descriptor, prepare_scoped_commit,
    read_scope_descriptor_with, resolve_deleted_node_scope, scope_descriptor_node_id, scope_id_tag,
    scope_policy_node_id, spawn_scoped_subscription, validate_node_with_builtin_state,
    validate_scope_attenuation, validate_scope_id, verify_commit_result_in_scope,
    verify_scope_token, verify_scope_token_live, ProtectedWrites, ScopeDescriptor, ScopeError,
    ScopeReadAuthorizer, ScopeToken, ScopeTokenClaims, INITIAL_SCOPE_EPOCH,
    PERMISSION_DENIED_PREFIX, PROTECTED_WRITES_PLUGIN,
};
use crate::pubsub::PublishHub;
use crate::scratch::{ScratchCommitRequest, ScratchCommitResponse};
use crate::tools::{StoreRouter, StoreSlot};
use crate::watcher::{StoreWatcher, StoreWatcherConfig};
use impromptu_core::{Context, Event, Func, Output, Plugin, StateFn, StatePutFn};
use crate::daemon::local_io::{resolve_path, state_dir};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

macro_rules! rd {
    ($s:expr, $r:expr, $v:ident) => {{
        let StoreReadResult::$v(x) = $s.read($r)? else { unreachable!() };
        Ok::<_, String>(x)
    }};
}
macro_rules! rd_fn {
    ($v:ident, $n:ident ($($a:ident : $t:ty),*) -> $ret:ty => $r:expr) => {
        pub fn $n(&self, $($a: $t),*) -> Result<$ret, String> { rd!(self, $r, $v) }
    };
}

#[derive(Clone, Default)]
struct StorePluginOpts {
    actor_id: Option<String>,
    enable_tools: bool,
    watcher: Option<StoreWatcherConfig>,
}

#[derive(Clone)]
pub struct Store {
    // Dropped before `backend` so `StoreHooks::drop` can upgrade its weak backend handle and
    // release any held distributed `lease:store:after_loop` in place.
    hooks: Option<Arc<StoreHooks>>,
    backend: Arc<dyn StoreBackend>,
    default_caller: Caller,
    explicit_caller: bool,
    protected_writes: ProtectedWrites,
    plugin_opts: StorePluginOpts,
    sibling_name: Option<String>,
    default_commit_meta: Option<CommitMeta>,
    scope_token: Option<ScopeToken>,
}
impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}
fn first_of<T>(v: Vec<T>, k: &str) -> Result<T, String> {
    v.into_iter().next().ok_or_else(|| format!("no {k}"))
}

/// Zeroized-on-drop Store URL/DSN wrapper whose `Debug` and `Display` implementations always
/// redact embedded passwords and secret query/fragment parameters. Intentionally omits `Serialize`
/// so raw credentials cannot be accidentally emitted into JSON, logs, or status payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedStoreUrl(zeroize::Zeroizing<String>);

impl RedactedStoreUrl {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(zeroize::Zeroizing::new(raw.into()))
    }

    /// Returns the unredacted URL/DSN strictly for passing to a backend connector or parser.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Returns the credential-scrubbed representation safe for logs, errors, and status output.
    pub fn redacted(&self) -> String {
        crate::adapter::redact_store_url_secrets(self.0.as_str())
    }
}

impl std::fmt::Debug for RedactedStoreUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RedactedStoreUrl").field(&self.redacted()).finish()
    }
}

impl std::fmt::Display for RedactedStoreUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StoreTarget {
    Sqlite(PathBuf),
    Memory,
    Uri(String),
}

impl std::fmt::Debug for StoreTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(p) => f.debug_tuple("Sqlite").field(p).finish(),
            Self::Memory => f.write_str("Memory"),
            Self::Uri(u) => f
                .debug_tuple("Uri")
                .field(&crate::adapter::redact_store_url_secrets(u))
                .finish(),
        }
    }
}

impl std::fmt::Display for StoreTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl StoreTarget {
    pub fn parse(raw: &str) -> Result<Self, String> {
        impromptu_core::state::StoreTarget::parse_with(raw, |p| {
            resolve_path(p).unwrap_or_else(|| PathBuf::from(p))
        })
        .map(Self::from)
    }

    /// Returns the URI scheme for [`StoreTarget::Uri`], or `None` for local SQLite / memory.
    pub fn scheme(&self) -> Option<&str> {
        match self {
            Self::Uri(u) => crate::adapter::parse_store_uri_scheme(u).map(|(s, _)| s),
            Self::Sqlite(_) | Self::Memory => None,
        }
    }

    /// Returns `true` when this target is an `http://` or `https://` remote Store URL.
    pub fn is_http(&self) -> bool {
        self.scheme()
            .is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
    }

    /// Returns `true` when this target is a `postgres://` or `postgresql://` Store URL.
    pub fn is_postgres(&self) -> bool {
        self.scheme().is_some_and(|s| {
            s.eq_ignore_ascii_case("postgres") || s.eq_ignore_ascii_case("postgresql")
        })
    }

    /// Resolves the canonical [`crate::StoreBackendKind`] for this target.
    pub fn backend_kind(&self) -> Result<crate::StoreBackendKind, String> {
        match self {
            Self::Sqlite(p) if crate::adapter::is_memory_target(&p.to_string_lossy()) => {
                Ok(crate::StoreBackendKind::Memory)
            }
            Self::Sqlite(_) => Ok(crate::StoreBackendKind::Sqlite),
            Self::Memory => Ok(crate::StoreBackendKind::Memory),
            Self::Uri(u) => {
                let (scheme, _) = crate::adapter::parse_store_uri_scheme(u).ok_or_else(|| {
                    format!(
                        "unsupported store URI target '{}'",
                        crate::adapter::redact_store_url_secrets(u)
                    )
                })?;
                crate::adapter::backend_kind_for_scheme(scheme)
            }
        }
    }

    /// Returns a credential-scrubbed display string safe for logs, errors, and status output.
    pub fn redacted(&self) -> String {
        match self {
            Self::Sqlite(p) => format!("sqlite://{}", p.display()),
            Self::Memory => "memory://".to_string(),
            Self::Uri(u) => crate::adapter::redact_store_url_secrets(u),
        }
    }
}

impl From<impromptu_core::state::StoreTarget> for StoreTarget {
    fn from(target: impromptu_core::state::StoreTarget) -> Self {
        match target {
            impromptu_core::state::StoreTarget::Sqlite(p) => Self::Sqlite(p),
            impromptu_core::state::StoreTarget::Memory => Self::Memory,
            impromptu_core::state::StoreTarget::Uri(u) => Self::Uri(u),
        }
    }
}

impl From<StoreTarget> for impromptu_core::state::StoreTarget {
    fn from(target: StoreTarget) -> Self {
        match target {
            StoreTarget::Sqlite(p) => Self::Sqlite(p),
            StoreTarget::Memory => Self::Memory,
            StoreTarget::Uri(u) => Self::Uri(u),
        }
    }
}

pub trait StoreOpener: Send + Sync {
    fn open(&self, target: &StoreTarget) -> Result<Store, String>;
}

impl Store {
    pub fn noop() -> Self {
        Self::from_backend_unhooked(Arc::new(NoopBackend::new()))
    }
    /// Wraps a local or distributed authoritative [`StoreBackend`] with default
    /// [`ProtectedWrites`] (priority `-100`) and the 3-step commit hook engine. Remote RPC client
    /// backends (`backend.is_remote_rpc() == true`) remain unhooked so hooks execute once on the
    /// authoritative store server.
    pub fn from_backend(backend: Arc<dyn StoreBackend>) -> Self {
        crate::scratch::ensure_scratch_simulator_registered();
        let policy = ProtectedWrites::default();
        let hooks = if backend.is_remote_rpc() {
            None
        } else {
            let store_id = backend
                .path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "local".to_string());
            let h = StoreHooks::with_default_policy(
                store_id,
                Arc::clone(&backend),
                policy.shared_clone(),
            )
            .ok();
            if let Some(ref hooks) = h {
                hooks.apply_policy_isolated_edge_kinds();
            }
            h
        };
        Self {
            backend,
            default_caller: Caller::default(),
            explicit_caller: false,
            protected_writes: policy,
            hooks,
            plugin_opts: StorePluginOpts::default(),
            sibling_name: None,
            default_commit_meta: None,
            scope_token: None,
        }
    }
    /// Wraps `backend` with zero local hook engine (sync commits hit `backend.commit` directly).
    pub fn from_backend_unhooked(backend: Arc<dyn StoreBackend>) -> Self {
        crate::scratch::ensure_scratch_simulator_registered();
        Self {
            backend,
            default_caller: Caller::default(),
            explicit_caller: false,
            protected_writes: ProtectedWrites::default(),
            hooks: None,
            plugin_opts: StorePluginOpts::default(),
            sibling_name: None,
            default_commit_meta: None,
            scope_token: None,
        }
    }
    pub fn with_hooks(mut self, hooks: Arc<StoreHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }
    pub fn without_hooks(mut self) -> Self {
        self.hooks = None;
        self
    }
    pub fn ensure_hooks(mut self, store_id: impl Into<String>) -> Result<Self, String> {
        if self.hooks.is_none() {
            self.hooks = Some(StoreHooks::with_default_policy(
                store_id,
                Arc::clone(&self.backend),
                self.protected_writes.shared_clone(),
            )?);
        }
        Ok(self)
    }
    pub fn hooks(&self) -> Option<&Arc<StoreHooks>> {
        self.hooks.as_ref()
    }
    /// Returns a snapshot of the attached `StoreHooks` `Context` when hooks are attached.
    pub fn hooks_context_snapshot(&self) -> Option<Arc<Context>> {
        self.hooks.as_ref().map(|h| h.context_snapshot())
    }
    /// Atomically enables or disables every `core::Func` belonging to `group` on this Store.
    pub fn set_plugin_group_enabled(&self, group: &str, enabled: bool) -> Result<bool, String> {
        let hooks = self
            .hooks
            .as_ref()
            .ok_or_else(|| "store hooks are not attached".to_string())?;
        hooks.set_group_enabled(group, enabled)
    }
    /// Atomically enables or disables a coupled set of `core::Plugin` groups on this Store
    /// in a single lock acquisition (validating pinned/installed invariants before mutating).
    pub fn set_plugin_groups_enabled(
        &self,
        groups: &[String],
        enabled: bool,
    ) -> Result<usize, String> {
        let hooks = self
            .hooks
            .as_ref()
            .ok_or_else(|| "store hooks are not attached".to_string())?;
        hooks.set_groups_enabled(groups, enabled)
    }
    /// Installs a store-scoped `core::Plugin` (e.g. `ReviewGate`, `PathLocks`, `ExecPlugins`)
    /// onto this store's authoritative commit-hook `Context`.
    pub fn install_hook_plugin<P: Plugin>(&self, plugin: &P) -> Result<(), String> {
        let hooks = self
            .hooks
            .as_ref()
            .ok_or_else(|| "cannot install store hook plugin on unhooked/remote Store".to_string())?;
        hooks.install_plugin(plugin)
    }
    /// Snapshots the active [`GraphSchemaRegistry`] enforced by [`ProtectedWrites`].
    pub fn graph_schema_registry(&self) -> GraphSchemaRegistry {
        match &self.hooks {
            Some(h) => h.graph_schema_registry(),
            None => self.protected_writes.schema_registry(),
        }
    }
    /// Returns `true` when `kind` is registered on this store's active [`GraphSchemaRegistry`].
    pub fn has_registered_node_kind(&self, kind: &str) -> bool {
        match &self.hooks {
            Some(h) => h.has_registered_node_kind(kind),
            None => self.protected_writes.schema_registry().node_schema(kind).is_some(),
        }
    }
    /// Namespaces `tag` as `topic:<tag>` when it collides with any registered sibling [`NodeKind`]
    /// (either on this store's active [`GraphSchemaRegistry`] or in the process-wide known-kind
    /// registry) distinct from `own_kind`.
    pub fn namespace_sibling_kind_tag(&self, tag: &str, own_kind: &str) -> String {
        if tag != own_kind
            && (self.has_registered_node_kind(tag) || crate::orm::is_known_node_kind_tag(tag))
        {
            format!("{}{tag}", crate::orm::TOPIC_TAG_PREFIX)
        } else {
            tag.to_string()
        }
    }
    /// Returns the currently active `mutable_tag_prefixes` (reflecting in-place
    /// [`Self::update_protected_writes`] extensions on hooked stores).
    pub fn mutable_tag_prefixes(&self) -> Vec<String> {
        self.hooks
            .as_deref()
            .and_then(StoreHooks::live_protected_writes_cloned)
            .map(|pw| pw.mutable_tag_prefixes)
            .unwrap_or_else(|| self.protected_writes.mutable_tag_prefixes.clone())
    }
    /// Clones the live [`ProtectedWrites`] policy (including its current [`GraphSchemaRegistry`]
    /// snapshot after [`Self::update_protected_writes`] and schema registrations) for a sibling
    /// store without aliasing future mutations back onto `self`.
    pub(crate) fn clone_live_protected_writes(&self) -> ProtectedWrites {
        self.hooks
            .as_deref()
            .and_then(StoreHooks::live_protected_writes_cloned)
            .unwrap_or_else(|| self.protected_writes.clone())
    }
    /// Registers [`NodeSchema`]s / [`EdgeSchema`]s enforced in O(1) inside [`ProtectedWrites`]
    /// without adding any extra `store.commit.before` hooks.
    pub fn register_graph_schemas(
        &self,
        f: impl FnOnce(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String> {
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot register graph schema on unhooked/remote Store".to_string()
        })?;
        hooks.register_graph_schemas(f)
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
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot toggle enforce_registered_schemas on unhooked/remote Store".to_string()
        })?;
        hooks.set_enforce_registered_schemas(enforce)
    }
    pub fn set_require_non_empty_edge_kinds(&self, require: bool) -> Result<(), String> {
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot toggle require_non_empty_edge_kinds on unhooked/remote Store".to_string()
        })?;
        hooks.set_require_non_empty_edge_kinds(require)
    }
    pub fn set_schema_warn_only(&self, warn_only: bool) -> Result<(), String> {
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot toggle schema warn_only on unhooked/remote Store".to_string()
        })?;
        hooks.set_schema_warn_only(warn_only)
    }
    /// Registers a [`CommitNormalizer`] on this store's authoritative [`StoreHooks`].
    pub fn register_commit_normalizer(
        &self,
        normalizer: Arc<dyn CommitNormalizer>,
    ) -> Result<(), String> {
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot register commit normalizer on unhooked/remote Store".to_string()
        })?;
        hooks.register_commit_normalizer(normalizer)
    }
    pub fn has_commit_normalizer(&self, name: &str) -> bool {
        self.hooks.as_ref().is_some_and(|h| h.has_commit_normalizer(name))
    }
    pub fn commit_normalizer_names(&self) -> Vec<String> {
        self.hooks.as_ref().map(|h| h.commit_normalizer_names()).unwrap_or_default()
    }
    /// Registers a read-only [`CommitValidator`] enforced inside [`ProtectedWrites`]
    /// without adding an extra `store.commit.before` hook.
    pub fn register_commit_validator(
        &self,
        validator: Arc<dyn CommitValidator>,
    ) -> Result<(), String> {
        let hooks = self.hooks.as_ref().ok_or_else(|| {
            "cannot register commit validator on unhooked/remote Store".to_string()
        })?;
        hooks.register_commit_validator(validator)
    }
    pub fn has_commit_validator(&self, name: &str) -> bool {
        match &self.hooks {
            Some(h) => h.has_commit_validator(name),
            None => self.protected_writes.has_commit_validator(name),
        }
    }
    pub fn commit_validator_names(&self) -> Vec<String> {
        match &self.hooks {
            Some(h) => h.commit_validator_names(),
            None => self.protected_writes.commit_validator_names(),
        }
    }
    pub fn policy_engine(&self) -> Option<Arc<crate::policy::DeclarativePolicyEngine>> {
        self.hooks.as_ref().map(|h| h.policy_engine())
    }
    pub fn declarative_policy_read_authorizer(
        &self,
    ) -> Option<Arc<dyn crate::pipeline::ReadAuthorizer>> {
        self.policy_engine().map(|e| e.read_authorizer())
    }
    /// Mutates this store's commit-hook `Context` (e.g. registering `store.commit.before`/`.after`
    /// `Func`s or tuning `max_event_depth`).
    pub fn mutate_hook_context<R>(
        &self,
        f: impl FnOnce(&mut Context) -> Result<R, String>,
    ) -> Result<R, String> {
        let hooks = self
            .hooks
            .as_ref()
            .ok_or_else(|| "cannot mutate hook Context on unhooked/remote Store".to_string())?;
        hooks.mutate_context(f)
    }
    pub fn set_max_event_depth(&self, max_depth: u32) {
        if let Some(ref h) = self.hooks {
            h.set_max_event_depth(max_depth);
        }
    }
    pub fn after_cursor(&self) -> Result<u64, String> {
        self.backend.after_cursor()
    }
    pub fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        self.backend.advance_after_cursor(seq)
    }
    pub fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        self.backend.advance_after_cursor_fenced(seq, lease_key, fencing_token)
    }
    pub async fn replay_after_cursor(&self) -> Result<usize, String> {
        match &self.hooks {
            Some(h) => h.replay_after_cursor(&self.backend).await,
            None => Ok(0),
        }
    }
    pub fn start_periodic_cron_tick(
        &self,
        interval: std::time::Duration,
        shutdown: Option<tokio_util::sync::CancellationToken>,
    ) {
        if let Some(h) = &self.hooks {
            h.start_periodic_cron_tick(Arc::clone(&self.backend), interval, shutdown);
        }
    }
    pub fn replay_after_cursor_sync(&self) -> Result<usize, String> {
        match &self.hooks {
            Some(h) => h.replay_after_cursor_sync(&self.backend),
            None => Ok(0),
        }
    }
    pub async fn dispatch_store_event(&self, event: Event) -> Result<Vec<Output>, CommitError> {
        match &self.hooks {
            Some(h) => h.dispatch_store_event(&self.backend, event).await,
            None => Ok(Vec::new()),
        }
    }
    pub fn scoped_state_fn(&self, actor_id: &str) -> StateFn {
        let actor = canonical_caller_principal(actor_id).unwrap_or_else(|_| actor_id.trim().to_string());
        let be = if self.scope_token.is_some() {
            self.as_hooked_backend()
        } else {
            Arc::clone(&self.backend)
        };
        store_read_state_fn(be, &actor)
    }
    pub fn scoped_state_put_fn(&self, actor_id: &str) -> StatePutFn {
        let actor = canonical_caller_principal(actor_id).unwrap_or_else(|_| actor_id.trim().to_string());
        store_write_state_fn(self.clone(), &actor)
    }
    /// Configures the bound actor principal used when installing `Store` as a `core::Plugin`.
    pub fn with_plugin_actor(mut self, actor_id: impl Into<String>) -> Self {
        let raw = actor_id.into();
        self.default_caller = Caller::new(raw.clone());
        self.explicit_caller = true;
        self.plugin_opts.actor_id = Some(self.default_caller.principal.clone());
        self
    }
    /// Enables `store_*` tool registration when installing `Store` as a `core::Plugin`.
    pub fn with_plugin_tools(mut self, enable: bool) -> Self {
        self.plugin_opts.enable_tools = enable;
        self
    }
    /// Enables push-woken `StoreWatcher` `Source` registration when installing `Store` as a
    /// `core::Plugin`.
    pub fn with_plugin_watcher(mut self, cfg: StoreWatcherConfig) -> Self {
        self.plugin_opts.watcher = Some(cfg);
        self
    }
    /// Returns the raw underlying [`StoreBackend`], bypassing [`StoreHooks`],
    /// [`ProtectedWrites`], and any bound [`ScopeToken`]. Use [`Self::as_hooked_backend`] when
    /// callers must stay subject to hooks, policy, and scope-token enforcement.
    pub fn backend(&self) -> &Arc<dyn StoreBackend> {
        &self.backend
    }
    /// Returns a [`StoreBackend`] view whose commits and opened siblings continue routing through
    /// this [`Store`]'s [`StoreHooks`] (`store.commit.before` / `store.commit.after`) and
    /// [`ProtectedWrites`] policy (unlike raw [`Self::backend`]).
    pub fn as_hooked_backend(&self) -> Arc<dyn StoreBackend> {
        Arc::new(HookedStoreBackend::new(self.clone()))
    }
    /// Cancels any in-flight or future backend reconnect backoff so graceful shutdown does not
    /// block when a remote Store daemon is already stopped. Live connections remain usable.
    pub fn cancel_reconnect(&self) {
        self.backend.cancel_reconnect();
    }
    pub fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}simulate_scratch is unavailable on a scope-bound Store"
            ));
        }
        self.backend.simulate_scratch(known_tables, req)
    }
    pub fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.backend.simulate_scratch_empty(known_tables, req)
    }
    /// Executes a bounded, cursor-paginated read-only export query (`store/export`).
    pub fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}export is unavailable on a scope-bound Store"
            ));
        }
        self.backend.export(req)
    }
    pub fn path(&self) -> Option<&Path> {
        self.backend.path()
    }
    /// Opens an independent sibling [`Store`] beside this store's primary database (same parent
    /// directory, separate connection/WAL), or `Ok(None)` when the backend shares a single
    /// distributed or noop namespace.
    pub fn open_sibling(&self, filename: &str) -> Result<Option<Store>, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}open_sibling is unavailable on a scope-bound Store"
            ));
        }
        let clean = crate::backend::validate_sibling_filename(filename, None)?;
        if self.sibling_name.as_deref() == Some(clean.as_str()) {
            return Ok(Some(self.clone()));
        }
        let Some(sib_backend) = self.backend.open_sibling(filename)? else {
            return Ok(None);
        };
        let mut sib = Store::from_backend(sib_backend)
            .with_protected_writes(self.clone_live_protected_writes());
        sib.sibling_name = Some(clean);
        sib.default_commit_meta = self.default_commit_meta.clone();
        Ok(Some(sib))
    }
    pub fn with_caller(mut self, c: Caller) -> Self {
        self.default_caller = c;
        self.explicit_caller = true;
        self
    }
    fn backend_store_uid(&self) -> Result<String, ScopeError> {
        match self.backend.read(StoreRead::SyncMeta) {
            Ok(StoreReadResult::SyncMeta(m)) => Ok(m.store_uid),
            Ok(other) => Err(ScopeError::Backend(format!(
                "unexpected SyncMeta result: {other:?}"
            ))),
            Err(e) => Err(ScopeError::Backend(e)),
        }
    }
    /// Returns the verified [`ScopeToken`] bound to this [`Store`] handle, if any.
    pub fn scope_token(&self) -> Option<&ScopeToken> {
        self.scope_token.as_ref()
    }
    /// Verifies a signed `st1.<b64url>.<hex_mac>` [`ScopeToken`] against `secret`, this Store's
    /// `store_uid`, the backend clock, and live per-scope epochs, returning a scope-bound handle.
    ///
    /// Re-binding an already scope-bound handle only accepts the identical token or a strictly
    /// attenuated child token preserving all ancestor scope epochs.
    pub fn with_signed_scope_token(
        mut self,
        secret: &[u8; 32],
        raw_token: &str,
    ) -> Result<Self, ScopeError> {
        let store_uid = self.backend_store_uid()?;
        let token = verify_scope_token(secret, &store_uid, raw_token, self.backend.now_ms())?;
        if let Some(ref existing) = self.scope_token {
            if existing != &token {
                verify_scope_token_live(self.backend.as_ref(), existing)?;
                let required_epochs =
                    validate_scope_attenuation(existing.claims(), token.claims())?;
                for (scope, min_ep) in required_epochs {
                    if token.epoch_for(&scope).is_none_or(|ep| ep < min_ep) {
                        return Err(ScopeError::AttenuationViolation(format!(
                            "re-bound token must retain ancestor epoch >= {min_ep} for '{scope}'"
                        )));
                    }
                }
            }
        }
        verify_scope_token_live(self.backend.as_ref(), &token)?;
        self.default_caller = Caller::raw(token.actor().to_string());
        self.explicit_caller = true;
        self.scope_token = Some(token);
        Ok(self)
    }
    /// Re-verifies `token` against `secret`, this Store's `store_uid`, the backend clock, and live
    /// per-scope epochs, returning a scope-bound handle.
    pub fn with_scope_token(
        self,
        secret: &[u8; 32],
        token: &ScopeToken,
    ) -> Result<Self, ScopeError> {
        let store_uid = self.backend_store_uid()?;
        if token.store_uid() != store_uid {
            return Err(ScopeError::StoreUidMismatch {
                expected: store_uid,
                got: token.store_uid().to_string(),
            });
        }
        self.with_signed_scope_token(secret, token.as_str())
    }
    /// Returns a composable [`ScopeReadAuthorizer`] for this handle's bound [`ScopeToken`], if any.
    pub fn scope_read_authorizer(&self) -> Option<ScopeReadAuthorizer> {
        self.scope_token.as_ref().map(|token| {
            let weak = Arc::downgrade(&self.backend);
            ScopeReadAuthorizer::new(token.clone()).with_clock(Arc::new(move || {
                weak.upgrade().map_or_else(epoch_now_ms, |b| b.now_ms())
            }))
        })
    }
    /// Mints a signed [`ScopeToken`] bound to this Store's `store_uid` and current live per-scope
    /// epochs. When called on an already scope-bound handle, enforces strict child attenuation
    /// against the bound token via [`mint_child_scope_token`].
    pub fn mint_scope_token(
        &self,
        secret: &[u8; 32],
        actor: &str,
        read_scopes: std::collections::BTreeSet<String>,
        write_scopes: std::collections::BTreeSet<String>,
        expires_at_ms: i64,
    ) -> Result<ScopeToken, ScopeError> {
        if let Some(ref parent) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), parent)?;
        }
        let store_uid = self.backend_store_uid()?;
        let token_id = crate::backend::generate_store_uid().map_err(ScopeError::Backend)?;
        for scope in read_scopes.iter().chain(write_scopes.iter()) {
            validate_scope_id(scope)?;
        }
        let mut claims = ScopeTokenClaims {
            store_uid,
            token_id,
            actor: actor.to_string(),
            read_scopes,
            write_scopes,
            epochs: BTreeMap::new(),
            expires_at_ms,
        };
        if let Some(ref parent) = self.scope_token {
            validate_scope_attenuation(parent.claims(), &claims)?;
        }
        let read: &crate::pipeline::StoreReadFn<'_> = &|r| self.backend.read(r);
        for scope in claims.read_scopes.iter().chain(claims.write_scopes.iter()) {
            if !claims.epochs.contains_key(scope) {
                let ep = read_scope_descriptor_with(read, scope)?
                    .map_or(INITIAL_SCOPE_EPOCH, |(d, _)| d.epoch);
                claims.epochs.insert(scope.clone(), ep);
            }
        }
        match &self.scope_token {
            Some(parent) => {
                mint_child_scope_token(secret, parent, &claims, self.backend.now_ms())
            }
            None => mint_scope_token(secret, &claims),
        }
    }
    /// Creates an owner-protected [`ScopeDescriptor`] at `policy:scope:<scope_id>` starting at
    /// [`INITIAL_SCOPE_EPOCH`] (`1`) using a create-if-absent CAS precondition.
    pub fn create_scope(
        &self,
        caller: &Caller,
        scope_id: &str,
        owner: &str,
    ) -> Result<ScopeDescriptor, CommitError> {
        let clean = validate_scope_id(scope_id)?;
        let nid = scope_descriptor_node_id(clean)?;
        let stag = scope_id_tag(clean)?;
        let desc = ScopeDescriptor {
            scope_id: clean.to_string(),
            epoch: INITIAL_SCOPE_EPOCH,
            owner: owner.to_string(),
        };
        let body = serde_json::to_value(&desc)
            .map_err(|e| CommitError::Validation(format!("encode scope descriptor: {e}")))?;
        let desc = parse_scope_descriptor(clean, &body)?;
        self.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: nid.clone(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(nid),
                tags: vec!["policy".to_string(), stag],
                owner: OMITTED_ACTOR.to_string(),
                body,
            }],
        )?;
        Ok(desc)
    }
    /// Reads the [`ScopeDescriptor`] for `scope_id` (returning `Ok(None)` when absent or outside
    /// this handle's `read_scopes`, and failing closed on expired/revoked tokens).
    pub fn get_scope(&self, scope_id: &str) -> Result<Option<ScopeDescriptor>, ScopeError> {
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token)?;
        }
        let read: &crate::pipeline::StoreReadFn<'_> = &|r| self.read(r);
        Ok(read_scope_descriptor_with(read, scope_id)?.map(|(d, _)| d))
    }
    /// Atomically increments `scope_id`'s monotonic `epoch` (owner-only), immediately invalidating
    /// every [`ScopeToken`] minted at the prior epoch.
    pub fn bump_scope_epoch(
        &self,
        caller: &Caller,
        scope_id: &str,
    ) -> Result<ScopeDescriptor, CommitError> {
        let clean = validate_scope_id(scope_id)?;
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token)?;
            if !token.can_write(clean) {
                return if token.can_read(clean) {
                    Err(ScopeError::WriteDenied {
                        scope_id: clean.to_string(),
                    }
                    .into())
                } else {
                    Err(ScopeError::Unavailable.into())
                };
            }
        }
        let read: &crate::pipeline::StoreReadFn<'_> = &|r| self.backend.read(r);
        let Some((cur, ver)) = read_scope_descriptor_with(read, clean)? else {
            return Err(CommitError::Validation(format!(
                "scope '{clean}' does not exist"
            )));
        };
        let next_epoch = cur.epoch.checked_add(1).ok_or_else(|| {
            CommitError::Validation(format!("scope '{clean}' epoch overflow"))
        })?;
        let next = ScopeDescriptor {
            scope_id: cur.scope_id,
            epoch: next_epoch,
            owner: cur.owner,
        };
        let body = serde_json::to_value(&next)
            .map_err(|e| CommitError::Validation(format!("encode scope descriptor: {e}")))?;
        let nid = scope_descriptor_node_id(clean)?;
        let stag = scope_id_tag(clean)?;
        self.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: nid.clone(),
                expected: ver,
            }],
            &[CommitOp::PutNode {
                id: Some(nid),
                tags: vec!["policy".to_string(), stag],
                owner: OMITTED_ACTOR.to_string(),
                body,
            }],
        )?;
        Ok(next)
    }
    /// Stores an opaque, owner-protected package policy JSON node at
    /// `policy:scope:<scope_id>:<key>` without parsing domain policy fields.
    pub fn put_scope_policy(
        &self,
        caller: &Caller,
        scope_id: &str,
        key: &str,
        body: Value,
    ) -> Result<Node, CommitError> {
        let nid = scope_policy_node_id(scope_id, key)?;
        let stag = scope_id_tag(scope_id)?;
        let res = self.commit_as(
            caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(nid),
                tags: vec!["policy".to_string(), stag],
                owner: OMITTED_ACTOR.to_string(),
                body,
            }],
        )?;
        first_of(res.nodes, "node").map_err(CommitError::Backend)
    }
    /// Reads an opaque package policy node at `policy:scope:<scope_id>:<key>`.
    pub fn get_scope_policy(&self, scope_id: &str, key: &str) -> Result<Option<Node>, String> {
        let nid = scope_policy_node_id(scope_id, key).map_err(|e| e.to_string())?;
        self.node_get(&nid)
    }
    /// Deletes an owner-protected package policy node at `policy:scope:<scope_id>:<key>`.
    pub fn delete_scope_policy(
        &self,
        caller: &Caller,
        scope_id: &str,
        key: &str,
    ) -> Result<bool, CommitError> {
        let nid = scope_policy_node_id(scope_id, key)?;
        let res = self.commit_as(
            caller,
            &[],
            &[CommitOp::DeleteNode {
                id: nid,
                actor: OMITTED_ACTOR.to_string(),
            }],
        )?;
        Ok(res
            .events
            .iter()
            .any(|e| e.kind == crate::backend::StoreEventKind::NodeDeleted.as_str()))
    }
    pub fn with_protected_writes(mut self, mut policy: ProtectedWrites) -> Self {
        if let Some(ref existing) = self.hooks {
            policy.set_policy_engine(existing.policy_engine());
            // Rebuild a fresh hook engine with the updated `ProtectedWrites` policy while
            // preserving any non-`protected_writes` hook functions already installed.
            let prev = existing.context_snapshot();
            let mut next = Context::new();
            next.max_event_depth = prev.max_event_depth;
            next.extensions = prev.extensions.clone();
            let _ = next.install(&policy);
            for f in &prev.funcs {
                if f.name != PROTECTED_WRITES_PLUGIN
                    && f.meta.get("plugin").and_then(Value::as_str) != Some(PROTECTED_WRITES_PLUGIN)
                {
                    next.func(f.clone());
                }
            }
            let stored_policy = policy.shared_clone();
            let schema_handle = policy.schema_handle();
            if let Ok(rebuilt) = StoreHooks::new_with_policy_and_schema(
                existing.store_id().to_string(),
                Arc::clone(&self.backend),
                next,
                Some(stored_policy),
                Some(schema_handle),
            ) {
                rebuilt.copy_normalizers_from(existing);
                self.hooks = Some(rebuilt);
            }
        }
        self.protected_writes = policy;
        self
    }
    pub fn without_protected_writes(mut self) -> Self {
        self.protected_writes = ProtectedWrites::empty();
        if let Some(ref existing) = self.hooks {
            existing.clear_schema_handle();
            let _ = existing.mutate_context(|ctx| {
                ctx.funcs.retain(|f| {
                    f.name != PROTECTED_WRITES_PLUGIN
                        && f.meta.get("plugin").and_then(Value::as_str)
                            != Some(PROTECTED_WRITES_PLUGIN)
                });
                Ok(())
            });
        }
        self
    }
    pub fn protected_writes(&self) -> &ProtectedWrites {
        &self.protected_writes
    }
    pub fn default_caller(&self) -> &Caller {
        &self.default_caller
    }
    /// Returns `true` when this handle was bound to an explicit caller principal (such as a
    /// per-agent HMAC RPC session or [`Self::with_plugin_actor`]).
    pub fn has_explicit_caller(&self) -> bool {
        self.explicit_caller
    }
    /// Returns `true` when this Store enforces strict multi-user canonical callers
    /// (rejecting omitted actors, bare `"human"`, and `DEFAULT_HUMAN_PRINCIPAL`),
    /// driven by the persisted `store:meta` node (`specs/multi-user.md` §3.1, §5.4).
    /// Propagates backend read/decode errors so callers fail closed.
    pub fn is_multi_user(&self) -> Result<bool, String> {
        crate::policy::is_multi_user_store(self)
    }
    /// Marks or clears `store:meta` multi-user tenancy (`profile = "shared"` vs `"personal"`),
    /// returning `Ok(true)` when `store:meta` was updated and `Ok(false)` when already matching.
    ///
    /// Commits `store:meta` as internal `"store"` with a `Precondition::NodeVersion` CAS (retrying
    /// up to 4 times on concurrent modification) so both unhooked and hooked Stores share a single
    /// durable source of truth across restarts, sibling handles, and wrappers without expanding
    /// the `StoreBackend` trait. Propagates read/commit errors and preserves unrelated `store:meta`
    /// object fields and tags on transition.
    pub fn set_multi_user(&self, multi_user: bool) -> Result<bool, CommitError> {
        const MAX_CAS_ATTEMPTS: usize = 4;
        let meta_id = crate::policy::STORE_META_NODE_ID;
        let mut last_conflict = None;
        for _ in 0..MAX_CAS_ATTEMPTS {
            let existing = self
                .node_get(meta_id)
                .map_err(CommitError::Backend)?
                .filter(|n| !n.deleted);
            let currently = existing
                .as_ref()
                .is_some_and(crate::policy::is_multi_user_meta_node);
            if currently == multi_user {
                return Ok(false);
            }
            let mut map = match existing.as_ref() {
                Some(n) => n.body.as_object().cloned().ok_or_else(|| {
                    CommitError::Backend(format!("invalid '{meta_id}' body: expected JSON object"))
                })?,
                None => serde_json::Map::new(),
            };
            let profile = if multi_user { "shared" } else { "personal" };
            let mode = if multi_user { "multi_user" } else { "single_user" };
            map.insert("profile".to_string(), serde_json::Value::String(profile.to_string()));
            if !multi_user {
                map.remove("multi_user");
            } else if map.contains_key("multi_user") {
                map.insert("multi_user".to_string(), serde_json::Value::Bool(true));
            }
            match map.get_mut("tenancy") {
                Some(serde_json::Value::Object(t)) => {
                    t.insert("mode".to_string(), serde_json::Value::String(mode.into()));
                }
                Some(serde_json::Value::String(s)) if multi_user => {
                    *s = mode.to_string();
                }
                Some(_) if !multi_user => {
                    map.remove("tenancy");
                }
                _ => {}
            }
            let mut tags = match existing.as_ref() {
                Some(n) if !n.tags.is_empty() => n.tags.clone(),
                _ => vec!["kind:policy".to_string()],
            };
            if !multi_user {
                tags.retain(|t| {
                    !t.trim()
                        .eq_ignore_ascii_case(crate::backend::LEGACY_MULTI_USER_META_TAG)
                });
                if tags.is_empty() {
                    tags.push("kind:policy".to_string());
                }
            }
            let expected = existing.as_ref().map_or(0, |n| n.version);
            match self.commit_as(
                &Caller::store(),
                &[Precondition::NodeVersion { id: meta_id.to_string(), expected }],
                &[CommitOp::PutNode {
                    id: Some(meta_id.to_string()),
                    tags,
                    owner: STORE_PRINCIPAL.to_string(),
                    body: serde_json::Value::Object(map),
                }],
            ) {
                Ok(_) => return Ok(true),
                Err(e @ CommitError::PreconditionFailed(_)) => last_conflict = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last_conflict.unwrap_or_else(|| {
            CommitError::PreconditionFailed(format!("{meta_id} CAS retries exhausted"))
        }))
    }
    /// Builder variant of [`Self::set_multi_user`].
    pub fn with_multi_user(self, multi_user: bool) -> Result<Self, CommitError> {
        self.set_multi_user(multi_user)?;
        Ok(self)
    }
    fn actor(&self, c: &Caller) -> Result<String, String> {
        canonical_caller_principal(&c.principal)
    }
    fn c1(&self, c: &Caller, pre: &[Precondition], op: CommitOp) -> Result<CommitResult, String> {
        self.commit_as(c, pre, &[op]).map_err(String::from)
    }
    fn c1_ev(&self, c: &Caller, pre: &[Precondition], op: CommitOp) -> Result<bool, String> {
        Ok(!self.c1(c, pre, op)?.events.is_empty())
    }
    fn act_id(&self, c: &Caller, l: &str, id: &str) -> Result<(String, String), String> {
        Ok((self.actor(c)?, validate_id(l, id)?.into()))
    }
    fn infer_default_caller(&self, ops: &[CommitOp]) -> Result<Caller, CommitError> {
        if self.explicit_caller {
            return Ok(self.default_caller.clone());
        }
        let fallback = || -> Result<Caller, CommitError> {
            if self.is_multi_user().map_err(CommitError::Backend)? {
                Ok(Caller::raw(OMITTED_ACTOR))
            } else {
                Ok(self.default_caller.clone())
            }
        };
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
            if raw == OMITTED_ACTOR {
                return fallback();
            }
            // Never auto-infer internal `"store"` or bare `"human"` — only explicit
            // `commit_as(&Caller::store())` may authenticate as `"store"`.
            let t = raw.trim();
            let canonical = if is_actor_principal(t) {
                t.to_string()
            } else if !t.is_empty()
                && t != STORE_PRINCIPAL
                && t != "human"
                && !t.contains(':')
                && validate_id("principal", t).is_ok()
            {
                format!("agent:{t}")
            } else {
                return fallback();
            };
            match &seen {
                None => seen = Some(canonical),
                Some(prev) if prev == &canonical => {}
                Some(_) => return fallback(),
            }
        }
        seen.map(|p| Ok(Caller::raw(p))).unwrap_or_else(fallback)
    }
    /// Pre-flight caller-scoped `op_dedupe` lookup using the exact canonical commit request hash
    /// (allowing HTTP/RPC policy gates to replay an already-committed idempotent retry verbatim
    /// and surface payload-hash conflicts before re-evaluating stateful one-shot policies).
    pub fn lookup_commit_dedupe(
        &self,
        caller: &Caller,
        client_op_id: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<Option<CommitResult>, CommitError> {
        let caller_canon =
            canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
        let op_id =
            crate::backend::validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let stamped = stamp_ops_for_caller(&caller_canon, ops);
        let req_hash = crate::backend::compute_commit_request_hash(pre, &stamped, None);
        if let Some(ref token) = self.scope_token {
            return lookup_scoped_commit_dedupe(
                self.backend.as_ref(),
                token,
                &caller_canon,
                &op_id,
                &req_hash,
            );
        }
        self.backend.lookup_commit_dedupe(&caller_canon, &op_id, &req_hash)
    }
    fn commit_direct(
        &self,
        caller: &Caller,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        if self.backend.is_remote_rpc() {
            if let Some(ref token) = self.scope_token {
                let (scoped_ops, extra_pre) = prepare_scoped_commit(
                    self.backend.as_ref(),
                    token,
                    &caller.principal,
                    pre,
                    ops,
                    meta.provenance,
                )?;
                let mut merged_pre = pre.to_vec();
                crate::backend::extend_unique(&mut merged_pre, extra_pre);
                return self.backend.commit_with_meta(
                    &caller.principal,
                    &merged_pre,
                    &scoped_ops,
                    meta,
                );
            }
            return self.backend.commit_with_meta(&caller.principal, pre, ops, meta);
        }
        let (caller_canon, stamped) = crate::backend::prepare_commit_caller_and_ops(
            self.backend.as_ref(),
            caller,
            ops,
            meta.client_op_id.is_some(),
        )?;
        let pre_owner_hash = if meta.client_op_id.is_some() && meta.request_hash.is_none() {
            Some(crate::backend::compute_commit_request_hash(pre, &stamped, None))
        } else {
            None
        };
        let (stamped, merged_pre_buf) = match &self.scope_token {
            Some(token) => {
                let (scoped_ops, extra_pre) = prepare_scoped_commit(
                    self.backend.as_ref(),
                    token,
                    &caller_canon,
                    pre,
                    &stamped,
                    meta.provenance,
                )?;
                let mut merged = pre.to_vec();
                crate::backend::extend_unique(&mut merged, extra_pre);
                (scoped_ops, Some(merged))
            }
            None => (stamped, None),
        };
        let eff_pre = merged_pre_buf.as_deref().unwrap_or(pre);
        let finalized: Vec<CommitOp> = stamped
            .into_iter()
            .map(|op| match op {
                CommitOp::PutNode { id, tags, owner, body } if owner == OMITTED_ACTOR => {
                    let resolved =
                        resolve_put_node_owner(&owner, &caller_canon, None).to_string();
                    CommitOp::PutNode { id, tags, owner: resolved, body }
                }
                other => other,
            })
            .collect();
        if meta.client_op_id.is_some() {
            let res = if let Some(h) = pre_owner_hash {
                let mut m = meta.clone();
                m.request_hash = Some(h);
                self.backend.commit_with_meta(&caller_canon, eff_pre, &finalized, &m)?
            } else {
                self.backend.commit_with_meta(&caller_canon, eff_pre, &finalized, meta)?
            };
            if res.deduped {
                if let Some(ref token) = self.scope_token {
                    verify_commit_result_in_scope(self.backend.as_ref(), token, &res)?;
                }
            }
            Ok(res)
        } else {
            self.backend.commit_as_caller(&caller_canon, eff_pre, &finalized, &meta.delegated_tags)
        }
    }
    /// Primary asynchronous commit entry point (executes `store.commit.before`, atomic
    /// `backend.commit`, and ordered `store.commit.after` drain).
    pub async fn commit_async_as(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.commit_async_with_meta(caller, preconditions, ops, CommitMeta::default()).await
    }
    /// Returns a cloned handle carrying default server-resolved provenance/privilege metadata
    /// applied to subsequent commits (never widening an explicit per-commit provenance).
    pub fn with_commit_meta(mut self, meta: CommitMeta) -> Self {
        self.default_commit_meta = Some(meta);
        self
    }
    fn merge_default_meta(&self, mut meta: CommitMeta) -> CommitMeta {
        if let Some(ref d) = self.default_commit_meta {
            if meta.initiating_principal.is_none() {
                meta.initiating_principal = d.initiating_principal.clone();
            }
            meta.provenance = match (meta.provenance, d.provenance) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            meta.caller_privilege = match (meta.caller_privilege, d.caller_privilege) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if meta.wake_token.is_none() {
                meta.wake_token = d.wake_token.clone();
            }
        }
        meta
    }
    fn reject_scoped_control_plane_ops(
        &self,
        caller: &Caller,
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        let Some(ref token) = self.scope_token else {
            return Ok(());
        };
        if !ops
            .iter()
            .any(crate::policy::scope_rbac::op_mutates_global_control_plane)
        {
            return Ok(());
        }
        // Reject before StoreHooks::commit_async runs validate_commit_inputs (so padded/uppercase
        // `store_members` table ops return the same opaque denial as unhooked/remote-RPC handles),
        // preserving actor-mismatch and token-liveness precedence and performing 0 reads on normal
        // scoped commits.
        if current_commit_meta().in_before {
            return Ok(());
        }
        let caller_trim = caller.principal.trim();
        if caller_trim != token.actor() {
            return Err(ScopeError::ActorMismatch {
                token_actor: token.actor().to_string(),
                caller: caller_trim.to_string(),
            }
            .into());
        }
        verify_scope_token_live(self.backend.as_ref(), token)?;
        Err(ScopeError::Unavailable.into())
    }
    /// Asynchronous commit with optional [`CommitMeta`] (`client_op_id` idempotency +
    /// host-verified initial non-privileged `role:*` `delegated_tags`).
    pub async fn commit_async_with_meta(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        commit_meta: CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let commit_meta = self.merge_default_meta(commit_meta);
        match &self.hooks {
            Some(hooks) => {
                self.reject_scoped_control_plane_ops(caller, ops)?;
                let mut meta = current_commit_meta();
                meta.apply_commit_meta(commit_meta);
                if self.scope_token.is_some() {
                    meta.scope_token = self.scope_token.clone();
                }
                hooks.commit_async(&self.backend, caller, preconditions, ops, meta).await
            }
            None => self.commit_direct(caller, preconditions, ops, &commit_meta),
        }
    }
    /// Asynchronous commit with optional host-verified initial non-privileged `role:*` tags.
    pub async fn commit_async_with_delegated_tags(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: Vec<String>,
    ) -> Result<CommitResult, CommitError> {
        self.commit_async_with_meta(
            caller,
            preconditions,
            ops,
            CommitMeta { delegated_tags, ..Default::default() },
        )
        .await
    }
    pub async fn commit_async(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let caller = self.infer_default_caller(ops)?;
        self.commit_async_as(&caller, preconditions, ops).await
    }
    /// Synchronous commit bound to `caller`. Direct zero-runtime call when unhooked (including
    /// `RpcStoreBackend`); non-panicking across plain threads, MultiThread Tokio, and
    /// CurrentThread Tokio (`#[tokio::test]`) when hooked.
    pub fn commit_as(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta(caller, preconditions, ops, CommitMeta::default())
    }
    /// Synchronous commit bound to `caller` with [`CommitMeta`] (`client_op_id` deduplication +
    /// optional `delegated_tags`).
    pub fn commit_with_meta(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let meta = self.merge_default_meta(meta);
        match &self.hooks {
            Some(hooks) => {
                self.reject_scoped_control_plane_ops(caller, ops)?;
                hooks.commit_sync(
                    &self.backend,
                    caller,
                    preconditions,
                    ops,
                    meta,
                    self.scope_token.clone(),
                )
            }
            None => self.commit_direct(caller, preconditions, ops, &meta),
        }
    }
    pub fn commit_with_delegated_tags(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: Vec<String>,
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta(
            caller,
            preconditions,
            ops,
            CommitMeta { delegated_tags, ..Default::default() },
        )
    }
    pub fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
        let caller = self.infer_default_caller(o)?;
        self.commit_as(&caller, p, o)
    }
    pub fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        match &self.scope_token {
            Some(token) => execute_scoped_read(self.backend.as_ref(), token, req),
            None => self.backend.read(req),
        }
    }
    pub fn subscribe(&self, hs: &[Handle]) -> Result<StoreSubscription, String> {
        if let Some(ref token) = self.scope_token {
            return spawn_scoped_subscription(
                &self.backend,
                token,
                Some(hs),
                None,
                self.hooks.as_ref().map(|h| h.runtime_handle()),
            );
        }
        Ok(self.backend.subscribe(hs))
    }
    pub fn subscribe_all(&self) -> Result<StoreSubscription, String> {
        if let Some(ref token) = self.scope_token {
            return spawn_scoped_subscription(
                &self.backend,
                token,
                None,
                None,
                self.hooks.as_ref().map(|h| h.runtime_handle()),
            );
        }
        Ok(self.backend.subscribe_all())
    }
    /// Subscribes with a validated server-side [`crate::pubsub::WatchFilter`] (prefix/tag
    /// include/exclude lists; fail-closed on malformed filter entries).
    pub fn subscribe_filtered(
        &self,
        hs: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> Result<StoreSubscription, String> {
        let norm = filter.normalized()?;
        if norm.is_empty() {
            return match hs {
                Some(h) => self.subscribe(h),
                None => self.subscribe_all(),
            };
        }
        if let Some(ref token) = self.scope_token {
            return spawn_scoped_subscription(
                &self.backend,
                token,
                hs,
                Some(norm),
                self.hooks.as_ref().map(|h| h.runtime_handle()),
            );
        }
        Ok(self.backend.subscribe_filtered(hs, &norm))
    }
    rd_fn!(Node, node_get(id: &str) -> Option<Node> => StoreRead::Node { id: id.into() });
    rd_fn!(Nodes, node_query(q: NodeQuery) -> Vec<Node> => StoreRead::Nodes {
        owner: q.owner,
        tags: q.tags,
        any_tags: q.any_tags,
        exclude_tags: q.exclude_tags,
        order_by: None,
        limit: q.limit,
    });
    rd_fn!(TagCounts, tag_counts(prefix: Option<&str>) -> Vec<TagCount> => StoreRead::TagCounts {
        prefix: prefix.map(str::to_string),
    });
    rd_fn!(NodeTagEntries, tag_entries(id: Option<&str>, tag: Option<&str>, limit: Option<usize>) -> Vec<NodeTagEntry> => StoreRead::NodeTagEntries {
        id: id.map(str::to_string),
        tag: tag.map(str::to_string),
        before_ts: None,
        before_id: None,
        limit,
    });
    rd_fn!(NodeTagEntries, tag_entries_page(tag: &str, before_ts: Option<i64>, before_id: Option<&str>, limit: Option<usize>) -> Vec<NodeTagEntry> => StoreRead::NodeTagEntries {
        id: None,
        tag: Some(tag.to_string()),
        before_ts,
        before_id: before_id.map(str::to_string),
        limit,
    });
    rd_fn!(Edges, edge_list(s: Option<&str>, d: Option<&str>) -> Vec<Edge> => StoreRead::Edges { src: s.map(str::to_string), dst: d.map(str::to_string), kind: None });
    rd_fn!(Edges, edge_list_kind(s: Option<&str>, d: Option<&str>, k: Option<&str>) -> Vec<Edge> => StoreRead::Edges { src: s.map(str::to_string), dst: d.map(str::to_string), kind: k.map(str::to_string) });
    pub fn edge_list_by_kind(
        &self,
        s: Option<&str>,
        d: Option<&str>,
        k: Option<&str>,
    ) -> Result<Vec<Edge>, String> {
        self.edge_list_kind(s, d, k)
    }
    rd_fn!(Events, events_since(since_seq: u64, limit: Option<usize>) -> Vec<StoreEvent> => StoreRead::EventsSince { since_seq, limit });
    rd_fn!(Events, events_query(query: EventQuery) -> Vec<StoreEvent> => StoreRead::EventsQuery { query });
    pub fn events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token).map_err(|e| e.to_string())?;
            return crate::backend::default_query_events_page(self, req);
        }
        self.backend.query_events_page(req)
    }
    rd_fn!(HeadSeq, head_seq() -> u64 => StoreRead::HeadSeq);
    rd_fn!(SyncMeta, sync_meta() -> StoreSyncMeta => StoreRead::SyncMeta);
    rd_fn!(Snapshot, read_snapshot(reads: Vec<StoreRead>) -> StoreSnapshot => StoreRead::Snapshot { reads });
    /// Updates the live [`ProtectedWrites`] policy on this store while preserving its shared
    /// [`GraphSchemaRegistry`] handle.
    pub fn update_protected_writes(
        &self,
        f: impl FnOnce(&mut ProtectedWrites),
    ) -> Result<bool, String> {
        match &self.hooks {
            Some(h) => h.update_protected_writes(f),
            None => Err(
                "update_protected_writes requires an authoritative hooked Store (not a remote RPC client)"
                    .into(),
            ),
        }
    }

    /// Keyset-paginated active (`deleted == false`) nodes ordered by `id ASC` (`id > after_id`).
    pub fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        if let Some(ref token) = self.scope_token {
            return execute_scoped_active_nodes_page(
                self.backend.as_ref(),
                token,
                after_id,
                limit,
            );
        }
        self.backend.active_nodes_page(after_id, limit)
    }

    /// Audits every active node and every edge in this store under strict enforcement of its
    /// currently registered [`GraphSchemaRegistry`] (forcing `enforce_registered_schemas = true`
    /// and `require_non_empty_edge_kinds = true`).
    pub fn validate_graph_strict(&self) -> Result<GraphValidationReport, String> {
        let mut reg = self.graph_schema_registry();
        reg.enforce_registered_schemas = true;
        reg.require_non_empty_edge_kinds = true;
        self.validate_graph_against(&reg)
    }

    /// Audits every active node and every edge in this store against `registry` (forcing
    /// `enforce_registered_schemas = true` and `require_non_empty_edge_kinds = true`), using
    /// the exact same rules enforced at pre-commit time by [`ProtectedWrites`].
    pub fn validate_graph_against(
        &self,
        registry: &GraphSchemaRegistry,
    ) -> Result<GraphValidationReport, String> {
        const PAGE_SIZE: usize = 500;
        let mut reg = registry.clone();
        reg.enforce_registered_schemas = true;
        reg.require_non_empty_edge_kinds = true;

        let mut report = GraphValidationReport::default();
        let mut node_tags: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self.active_nodes_page(cursor.as_deref(), PAGE_SIZE)?;
            if page.is_empty() {
                break;
            }
            let done = page.len() < PAGE_SIZE;
            cursor = page.last().map(|n| n.id.clone());
            for node in page {
                report.nodes_scanned += 1;
                if let Err(err) = validate_node_with_builtin_state(
                    &reg,
                    Some(&node.id),
                    None,
                    &node.tags,
                    &node.body,
                ) {
                    report.node_errors.push(GraphValidationIssue {
                        subject: node.id.clone(),
                        message: err.to_string(),
                    });
                }
                node_tags.insert(node.id, node.tags);
            }
            if done {
                break;
            }
        }

        for edge in self.edge_list(None, None)? {
            report.edges_scanned += 1;
            let subject = format!("{} --{}--> {}", edge.src, edge.kind, edge.dst);
            let raw_kind = (!edge.kind.is_empty()).then_some(edge.kind.as_str());
            let edge_schema = match reg.validate_put_edge_schema(raw_kind, &edge.kind) {
                Ok(s) => s,
                Err(message) => {
                    report.edge_errors.push(GraphValidationIssue { subject, message });
                    continue;
                }
            };
            let dst_handle = match Handle::parse(&edge.dst) {
                Ok(h) => h,
                Err(message) => {
                    report.edge_errors.push(GraphValidationIssue { subject, message });
                    continue;
                }
            };
            if let Some(schema) = edge_schema {
                if schema.constrains_source() || schema.constrains_target() {
                    let src_tags = node_tags.get(&edge.src).map(Vec::as_slice);
                    let dst_tags = match &dst_handle {
                        Handle::Node(nid) => node_tags.get(nid).map(Vec::as_slice),
                        Handle::Human(_) | Handle::Agent(_) => {
                            node_tags.get(&edge.dst).map(Vec::as_slice)
                        }
                        Handle::Role(_) => None,
                    };
                    if let Err(message) =
                        schema.validate_endpoints(&edge.src, src_tags, &dst_handle, dst_tags)
                    {
                        report.edge_errors.push(GraphValidationIssue { subject, message });
                    }
                }
            }
        }
        Ok(report)
    }

    pub fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token).map_err(|e| e.to_string())?;
            return crate::backend::default_query_tagged_page(self, req);
        }
        self.backend.query_tagged_page(req)
    }
    pub fn query_incoming_tree(
        &self,
        req: &IncomingTreeQuery,
    ) -> Result<IncomingTreeResult, String> {
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token).map_err(|e| e.to_string())?;
            return crate::backend::default_query_incoming_tree(self, req);
        }
        self.backend.query_incoming_tree(req)
    }
    /// Applies an RFC 7396 JSON Merge Patch to `id`'s body with optional `NodeVersion` CAS
    /// (`Some(0)` for create-if-absent, `Some(v)` for optimistic CAS, `None` for existing node).
    pub fn node_patch(
        &self,
        c: &Caller,
        id: &str,
        patch: Value,
        expected_version: Option<u64>,
    ) -> Result<Node, CommitError> {
        let actor = self.actor(c).map_err(CommitError::Validation)?;
        let id = validate_id("node id", id).map_err(CommitError::Validation)?.to_string();
        let pre =
            expected_version.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let caller = Caller::raw(actor.clone());
        let res = self.commit_as(
            &caller,
            pre.as_slice(),
            &[CommitOp::PatchNode { id, patch, actor }],
        )?;
        first_of(res.nodes, "node").map_err(CommitError::Backend)
    }
    /// Reserves a 2-phase server-clock-leased operation for `caller` (`at-most-once` `one-way`).
    pub fn reserve_op(
        &self,
        c: &Caller,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let caller = self.actor(c).map_err(CommitError::Validation)?;
        self.backend.reserve_op(&caller, client_op_id, boot_id, request_hash)
    }
    /// Renews the server-clock lease of an active 2-phase `pending` operation owned by
    /// `(caller, boot_id)`.
    pub fn renew_op(
        &self,
        c: &Caller,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = self.actor(c).map_err(CommitError::Validation)?;
        self.backend.renew_op(&caller, client_op_id, boot_id)
    }
    /// Finalizes a 2-phase leased operation for its reserving `(caller, boot_id)` (`pending -> committed | rejected`).
    pub fn complete_op(
        &self,
        c: &Caller,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = self.actor(c).map_err(CommitError::Validation)?;
        self.backend.complete_op(&caller, client_op_id, boot_id, completion)
    }
    /// Marks a same-boot `pending` reservation `unknown` when execution ended indeterminately.
    pub fn fail_op_unknown(
        &self,
        c: &Caller,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let caller = self.actor(c).map_err(CommitError::Validation)?;
        self.backend.fail_op_unknown(&caller, client_op_id, boot_id)
    }
    /// Queries caller-scoped operation status, resolving expired `pending` leases to `unknown`.
    pub fn op_status(
        &self,
        c: &Caller,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let caller = self.actor(c)?;
        self.backend.op_status(&caller, client_op_id, current_boot_id)
    }
    /// Atomically prunes `events` with `seq <= min(through_seq, head_seq)` and advances
    /// `events_floor_seq` in the same transaction.
    pub fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}prune_events_through is unavailable on a scope-bound Store"
            ));
        }
        self.backend.prune_events_through(through_seq)
    }
    pub fn node_put(&self, c: &Caller, r: NodePutReq) -> Result<Node, String> {
        let (actor, now) = (self.actor(c)?, self.backend.now_ms());
        let (id, pre, is_explicit_id) = match (&r.id, r.expected_version) {
            (Some(i), Some(e)) => {
                let id = validate_id("node id", i)?.to_string();
                (id.clone(), Some(Precondition::NodeVersion { id, expected: e }), true)
            }
            (Some(i), None) => (validate_id("node id", i)?.into(), None, true),
            (None, Some(0) | None) => (next_node_id(now), None, false),
            (None, Some(_)) => return Err("expected_version requires node id".into()),
        };
        let tags = normalize_tags(&r.tags)?;
        // Preserve `existing.owner` on collaborative updates (omitted owner), stamp `actor` on
        // fresh inserts.
        let owner = if is_explicit_id { OMITTED_ACTOR.to_string() } else { actor.clone() };
        let op = CommitOp::PutNode { id: Some(id), tags, owner, body: r.body };
        let caller = Caller::raw(actor);
        first_of(self.c1(&caller, pre.as_slice(), op)?.nodes, "node")
    }
    pub fn node_add_tags(
        &self,
        c: &Caller,
        id: &str,
        tags: Vec<String>,
        expected_version: Option<u64>,
    ) -> Result<Node, String> {
        let (actor, id) = self.act_id(c, "node id", id)?;
        let tags = normalize_tags(&tags)?;
        let pre = expected_version.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let caller = Caller::raw(actor.clone());
        first_of(self.c1(&caller, pre.as_slice(), CommitOp::AddTags { id, tags, actor })?.nodes, "node")
    }
    pub fn node_remove_tags(
        &self,
        c: &Caller,
        id: &str,
        tags: Vec<String>,
        expected_version: Option<u64>,
    ) -> Result<Node, String> {
        let (actor, id) = self.act_id(c, "node id", id)?;
        let tags = normalize_tags(&tags)?;
        let pre = expected_version.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let caller = Caller::raw(actor.clone());
        first_of(
            self.c1(&caller, pre.as_slice(), CommitOp::RemoveTags { id, tags, actor })?.nodes,
            "node",
        )
    }
    pub fn node_delete(&self, c: &Caller, id: &str, v: Option<u64>) -> Result<bool, String> {
        let (actor, id) = self.act_id(c, "node id", id)?;
        let pre = v.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let caller = Caller::raw(actor.clone());
        self.c1_ev(&caller, pre.as_slice(), CommitOp::DeleteNode { id, actor })
    }
    pub fn edge_put(&self, c: &Caller, src: &str, dst: &Handle) -> Result<Edge, String> {
        let (actor, src) = self.act_id(c, "edge src", src)?;
        let caller = Caller::raw(actor.clone());
        first_of(
            self.c1(&caller, &[], CommitOp::PutEdge { actor, src, dst: dst.clone(), kind: None })?
                .edges,
            "edge",
        )
    }
    pub fn edge_put_kind(
        &self,
        c: &Caller,
        src: &str,
        dst: &Handle,
        kind: &str,
    ) -> Result<Edge, String> {
        let (actor, src) = self.act_id(c, "edge src", src)?;
        let kind = validate_put_edge_kind(Some(kind))?;
        let caller = Caller::raw(actor.clone());
        first_of(
            self.c1(
                &caller,
                &[],
                CommitOp::PutEdge { actor, src, dst: dst.clone(), kind: Some(kind) },
            )?
            .edges,
            "edge",
        )
    }
    pub fn edge_put_typed(
        &self,
        c: &Caller,
        src: &str,
        dst: &Handle,
        kind: &EdgeKind,
    ) -> Result<Edge, String> {
        self.edge_put_kind(c, src, dst, kind.as_str())
    }
    /// Writes a strongly typed [`TypedNode`], automatically attaching its canonical `T::KIND`
    /// tag alongside `T::extra_tags(&self)`.
    pub fn put_typed<T: TypedNode>(
        &self,
        c: &Caller,
        id: Option<&str>,
        value: &T,
    ) -> Result<VersionedNode<T>, String> {
        self.put_typed_cas(c, id, value, &[], None)
    }
    /// Optimistic-concurrency and extra-tag variant of [`Store::put_typed`].
    pub fn put_typed_cas<T: TypedNode>(
        &self,
        c: &Caller,
        id: Option<&str>,
        value: &T,
        extra_tags: &[String],
        expected_version: Option<u64>,
    ) -> Result<VersionedNode<T>, String> {
        let (tags, body) = prepare_typed_node(value, extra_tags)?;
        let node = self.node_put(
            c,
            NodePutReq {
                id: id.map(str::to_string),
                tags,
                body,
                expected_version,
            },
        )?;
        VersionedNode::from_node(node)
    }
    /// Fetches node `id` and decodes it as `T`, returning `Ok(None)` when absent and `Err` when
    /// the stored node lacks `T::KIND` or fails to deserialize into `T`.
    pub fn get_typed<T: TypedNode>(&self, id: &str) -> Result<Option<VersionedNode<T>>, String> {
        match self.node_get(id)? {
            Some(node) => VersionedNode::from_node(node).map(Some),
            None => Ok(None),
        }
    }
    /// Queries active nodes carrying `T::KIND` (merged with any additional filters in `query`)
    /// decoded as `T`.
    pub fn query_typed<T: TypedNode>(
        &self,
        mut query: NodeQuery,
    ) -> Result<Vec<VersionedNode<T>>, String> {
        let kind = String::from(T::kind()?);
        if !query.tags.iter().any(|t| t == &kind) {
            query.tags.push(kind);
        }
        self.node_query(query)?
            .into_iter()
            .map(VersionedNode::from_node)
            .collect()
    }
    /// Writes a strongly typed [`TypedEdge`] between `src` and `dst`.
    pub fn link_typed<E: TypedEdge>(
        &self,
        c: &Caller,
        src: &str,
        dst: &Handle,
    ) -> Result<TypedEdgeRecord<E>, String> {
        let kind = crate::orm::validated_typed_edge_kind::<E>()?;
        let edge = self.edge_put_kind(c, src, dst, kind.as_str())?;
        TypedEdgeRecord::try_from_edge(edge)
    }
    /// Deletes the [`TypedEdge`] `(src, dst, E::KIND)` if present.
    pub fn unlink_typed<E: TypedEdge>(
        &self,
        c: &Caller,
        src: &str,
        dst: &Handle,
    ) -> Result<bool, String> {
        let kind = E::kind()?;
        self.edge_delete_kind(c, src, dst, kind.as_str())
    }
    /// Queries edges of kind `E::KIND`, optionally filtered by `src` and/or `dst`.
    pub fn edges_typed<E: TypedEdge>(
        &self,
        src: Option<&str>,
        dst: Option<&Handle>,
    ) -> Result<Vec<TypedEdgeRecord<E>>, String> {
        let kind = E::kind()?;
        let dst_s = dst.map(Handle::as_str);
        self.edge_list_kind(src, dst_s.as_deref(), Some(kind.as_str()))?
            .into_iter()
            .map(TypedEdgeRecord::try_from_edge)
            .collect()
    }
    /// Idempotently migrates legacy edges (including `kind == ""` and deprecated alias kinds) to
    /// canonical [`EdgeKind`]s according to caller-supplied, domain-agnostic `rules`.
    ///
    /// Each edge rewrite executes `DeleteEdge(old)` + `PutEdge(new)` inside a single atomic
    /// commit guarded by `Precondition::EdgeExists`; if `(src, dst, to_kind)` already exists, the
    /// legacy duplicate is deleted without re-inserting and counted under `deduplicated`.
    pub fn backfill_typed_edges(
        &self,
        c: &Caller,
        rules: &[EdgeBackfillRule],
    ) -> Result<EdgeBackfillReport, String> {
        const CHUNK_EDGES: usize = 128;
        let actor = self.actor(c)?;
        let caller = Caller::raw(actor.clone());
        if rules.is_empty() {
            return Ok(EdgeBackfillReport::default());
        }

        let mut from_kinds = std::collections::BTreeSet::new();
        let mut to_kinds = std::collections::BTreeSet::new();
        for r in rules {
            let fk = validate_edge_kind(Some(&r.from_kind))?;
            if fk != r.from_kind {
                return Err(format!("invalid backfill from_kind '{}'", r.from_kind));
            }
            from_kinds.insert(fk);
            to_kinds.insert(r.to_kind.as_str().to_string());
        }
        if let Some(overlap) = from_kinds.intersection(&to_kinds).next() {
            return Err(format!(
                "chained backfill edge kind '{overlap}' appears as both from_kind and to_kind; collapse rules into single-hop mappings"
            ));
        }

        let mut candidates = Vec::new();
        for fk in &from_kinds {
            candidates.extend(self.edge_list_kind(None, None, Some(fk.as_str()))?);
        }
        let mut report = EdgeBackfillReport {
            scanned: candidates.len(),
            ..EdgeBackfillReport::default()
        };
        if candidates.is_empty() {
            return Ok(report);
        }

        let mut existing_targets: std::collections::HashSet<(String, String, String)> =
            std::collections::HashSet::new();
        for tk in &to_kinds {
            for e in self.edge_list_kind(None, None, Some(tk.as_str()))? {
                existing_targets.insert((e.src, e.dst, e.kind));
            }
        }

        let mut tag_cache: std::collections::HashMap<String, Option<Vec<String>>> =
            std::collections::HashMap::new();
        let mut load_tags = |id: &str| -> Result<Option<Vec<String>>, String> {
            if let Some(cached) = tag_cache.get(id) {
                return Ok(cached.clone());
            }
            let fetched = self.node_get(id)?.map(|n| n.tags);
            tag_cache.insert(id.to_string(), fetched.clone());
            Ok(fetched)
        };

        let mut pre_batch: Vec<Precondition> = Vec::new();
        let mut op_batch: Vec<CommitOp> = Vec::new();
        let mut batched_edges = 0usize;

        for edge in candidates {
            let dst_handle = Handle::parse(&edge.dst)?;
            let needs_src = rules
                .iter()
                .any(|r| r.from_kind == edge.kind && !r.from_node_kinds.is_empty());
            let needs_dst = rules
                .iter()
                .any(|r| r.from_kind == edge.kind && !r.to_node_kinds.is_empty());
            let src_tags = if needs_src { load_tags(&edge.src)? } else { None };
            let dst_tags = if needs_dst {
                match &dst_handle {
                    Handle::Node(nid) => load_tags(nid)?,
                    Handle::Human(_) | Handle::Agent(_) => load_tags(&edge.dst)?,
                    Handle::Role(_) => None,
                }
            } else {
                None
            };

            let matched = rules.iter().find(|r| {
                r.matches(&edge.kind, src_tags.as_deref(), &dst_handle, dst_tags.as_deref())
            });
            let Some(rule) = matched else {
                report.unmatched += 1;
                continue;
            };
            let target_kind = rule.to_kind.as_str();
            if edge.kind == target_kind {
                report.unmatched += 1;
                continue;
            }

            let old_kind = (!edge.kind.is_empty()).then(|| edge.kind.clone());
            pre_batch.push(Precondition::EdgeExists {
                src: edge.src.clone(),
                dst: dst_handle.clone(),
                kind: old_kind.clone(),
                exists: true,
            });
            op_batch.push(CommitOp::DeleteEdge {
                actor: actor.clone(),
                src: edge.src.clone(),
                dst: dst_handle.clone(),
                kind: old_kind,
            });

            let dst_str = dst_handle.as_str();
            existing_targets.remove(&(edge.src.clone(), dst_str.clone(), edge.kind.clone()));
            let key = (edge.src.clone(), dst_str, target_kind.to_string());
            if existing_targets.insert(key) {
                op_batch.push(CommitOp::PutEdge {
                    actor: actor.clone(),
                    src: edge.src,
                    dst: dst_handle,
                    kind: Some(target_kind.to_string()),
                });
                report.migrated += 1;
                *report.per_kind.entry(rule.to_kind.clone()).or_insert(0) += 1;
            } else {
                report.deduplicated += 1;
            }

            batched_edges += 1;
            if batched_edges >= CHUNK_EDGES {
                self.commit_as(&caller, &pre_batch, &op_batch).map_err(|e| e.to_string())?;
                pre_batch.clear();
                op_batch.clear();
                batched_edges = 0;
            }
        }

        if !op_batch.is_empty() {
            self.commit_as(&caller, &pre_batch, &op_batch).map_err(|e| e.to_string())?;
        }
        Ok(report)
    }
    pub fn edge_delete(&self, c: &Caller, src: &str, dst: &Handle) -> Result<bool, String> {
        let (actor, src) = self.act_id(c, "edge src", src)?;
        let caller = Caller::raw(actor.clone());
        self.c1_ev(&caller, &[], CommitOp::DeleteEdge { actor, src, dst: dst.clone(), kind: None })
    }
    pub fn edge_delete_kind(
        &self,
        c: &Caller,
        src: &str,
        dst: &Handle,
        kind: &str,
    ) -> Result<bool, String> {
        let (actor, src) = self.act_id(c, "edge src", src)?;
        let kind = validate_edge_kind(Some(kind))?;
        let kind = (!kind.is_empty()).then_some(kind);
        let caller = Caller::raw(actor.clone());
        self.c1_ev(&caller, &[], CommitOp::DeleteEdge { actor, src, dst: dst.clone(), kind })
    }
    pub fn isolate_edge_kind(&self, kind: &str) {
        self.backend.isolate_edge_kind(kind);
    }
    pub fn isolated_edge_kinds(&self) -> Vec<String> {
        self.backend.isolated_edge_kinds()
    }
    pub fn event_matches_handles(&self, ev: &StoreEvent, handles: &[Handle]) -> bool {
        let isolated = self.backend.isolated_edge_kinds();
        crate::pubsub::event_matches_handles_isolated(ev, handles, &isolated)
    }
    pub fn emit_event(
        &self,
        c: &Caller,
        kind: &str,
        tgt: &str,
        pl: Option<Value>,
    ) -> Result<StoreEvent, String> {
        let actor = self.actor(c)?;
        let caller = Caller::raw(actor.clone());
        let op = CommitOp::EmitEvent {
            kind: kind.into(),
            actor,
            target: tgt.into(),
            payload: pl.unwrap_or_else(|| json!({})),
        };
        first_of(self.c1(&caller, &[], op)?.events, "event")
    }
    fn check_scoped_ensure_table(&self, table: &str) -> Result<(), String> {
        if self.scope_token.is_some()
            && crate::policy::model::is_store_members_table_name(table)
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}ensure_table for '{}' is unavailable on a scope-bound Store",
                crate::backend::STORE_MEMBERS_TABLE
            ));
        }
        Ok(())
    }
    pub fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.check_scoped_ensure_table(schema.name)?;
        self.backend.ensure_table(schema)
    }
    pub fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.check_scoped_ensure_table(&spec.name)?;
        self.backend.ensure_table_spec(spec)
    }
    pub fn ensure_record_table<R: StoreRecord>(&self) -> Result<(), String> {
        self.ensure_table(&R::SCHEMA)
    }
    /// Drops a non-core table (if it exists) without emitting store events.
    pub fn drop_table(&self, table: &str) -> Result<bool, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}drop_table is unavailable on a scope-bound Store"
            ));
        }
        self.backend.drop_table(table)
    }
    pub fn table_get<R: StoreRecord>(&self, pk: impl Into<SqlVal>) -> Result<Option<R>, String> {
        Ok(self.table_get_versioned::<R>(pk)?.map(|v| v.record))
    }
    pub fn table_get_versioned<R: StoreRecord>(
        &self,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<VersionedRow<R>>, String> {
        self.ensure_record_table::<R>()?;
        let row: Option<RowData> = rd!(
            self,
            StoreRead::TableGet { table: R::SCHEMA.name.into(), pk: pk.into() },
            TableRow
        )?;
        row.map(|r| decode_versioned::<R>(&r)).transpose()
    }
    pub fn table_query<R: StoreRecord>(&self, query: TableQuery) -> Result<Vec<R>, String> {
        Ok(self.table_query_versioned::<R>(query)?.into_iter().map(|v| v.record).collect())
    }
    pub fn table_query_versioned<R: StoreRecord>(
        &self,
        query: TableQuery,
    ) -> Result<Vec<VersionedRow<R>>, String> {
        self.ensure_record_table::<R>()?;
        let rows: Vec<RowData> =
            rd!(self, StoreRead::TableQuery { table: R::SCHEMA.name.into(), query }, TableRows)?;
        rows.iter().map(decode_versioned::<R>).collect()
    }
    fn try_read_table_scoped(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let Some(ref token) = self.scope_token else {
            return self.backend.try_read_table(schema, req);
        };
        let spec = TableSpec::from(schema);
        execute_scoped_try_read_table_spec(self.backend.as_ref(), token, &spec, req)
    }

    /// Non-DDL read against an owned [`TableSpec`] (returns `Ok(None)` if the table does not
    /// exist on the backend yet, without creating or registering it).
    pub fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let Some(ref token) = self.scope_token else {
            return self.backend.try_read_table_spec(spec, req);
        };
        execute_scoped_try_read_table_spec(self.backend.as_ref(), token, spec, req)
    }

    /// Non-DDL, zero-row-scan read of monotonic mutation revisions for up to
    /// [`crate::MAX_SNAPSHOT_READS`] dynamic ORM tables (`Ok(None)` when unsupported).
    pub fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        if let Some(ref token) = self.scope_token {
            verify_scope_token_live(self.backend.as_ref(), token).map_err(|e| e.to_string())?;
        }
        self.backend.table_revs(tables)
    }

    pub fn try_table_get<R: StoreRecord>(
        &self,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<R>, String> {
        Ok(self.try_table_get_versioned::<R>(pk)?.map(|v| v.record))
    }
    pub fn try_table_get_versioned<R: StoreRecord>(
        &self,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<VersionedRow<R>>, String> {
        let req = StoreRead::TableGet { table: R::SCHEMA.name.into(), pk: pk.into() };
        match self.try_read_table_scoped(&R::SCHEMA, req)? {
            Some(StoreReadResult::TableRow(row)) => {
                row.map(|r| decode_versioned::<R>(&r)).transpose()
            }
            Some(_) => Err("unexpected result".into()),
            None => Ok(None),
        }
    }
    pub fn try_table_query<R: StoreRecord>(&self, query: TableQuery) -> Result<Vec<R>, String> {
        Ok(self.try_table_query_versioned::<R>(query)?.into_iter().map(|v| v.record).collect())
    }
    pub fn try_table_query_versioned<R: StoreRecord>(
        &self,
        query: TableQuery,
    ) -> Result<Vec<VersionedRow<R>>, String> {
        let req = StoreRead::TableQuery { table: R::SCHEMA.name.into(), query };
        match self.try_read_table_scoped(&R::SCHEMA, req)? {
            Some(StoreReadResult::TableRows(rows)) => {
                rows.iter().map(decode_versioned::<R>).collect()
            }
            Some(_) => Err("unexpected result".into()),
            None => Ok(Vec::new()),
        }
    }
    pub fn try_table_list<R: StoreRecord>(&self) -> Result<Vec<R>, String> {
        self.try_table_query(TableQuery::new())
    }
    pub fn try_table_list_versioned<R: StoreRecord>(&self) -> Result<Vec<VersionedRow<R>>, String> {
        self.try_table_query_versioned(TableQuery::new())
    }
    pub fn try_table_filter<R: StoreRecord>(&self, filter: Filter) -> Result<Vec<R>, String> {
        self.try_table_query(TableQuery::new().filter(filter))
    }
    pub fn now_ms(&self) -> i64 {
        self.backend.now_ms()
    }
    /// Executes a domain-free file action (`Write`/`Read`/`Delete`/`Exists`) on a validated
    /// store-relative path inside the backend's state directory.
    pub fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        if self.scope_token.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}file_action is unavailable on a scope-bound Store"
            ));
        }
        impromptu_core::state::StoreBackendExt::checked_file_action(
            self.backend.as_ref(),
            path,
            action,
        )
    }
    pub fn file_write(&self, path: &str, data: &[u8], overwrite: bool) -> Result<(bool, u64), String> {
        match self.file_action(path, StoreFileAction::Write { data: data.to_vec(), overwrite })? {
            StoreFileResult::Written { wrote, size_bytes } => Ok((wrote, size_bytes)),
            other => Err(format!("unexpected file_write result: {other:?}")),
        }
    }
    pub fn file_read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self.file_action(path, StoreFileAction::Read)? {
            StoreFileResult::Bytes { data } => Ok(data),
            other => Err(format!("unexpected file_read result: {other:?}")),
        }
    }
    pub fn file_delete(&self, path: &str) -> Result<bool, String> {
        match self.file_action(path, StoreFileAction::Delete)? {
            StoreFileResult::Deleted { deleted } => Ok(deleted),
            other => Err(format!("unexpected file_delete result: {other:?}")),
        }
    }
    pub fn file_exists(&self, path: &str) -> Result<bool, String> {
        match self.file_action(path, StoreFileAction::Exists)? {
            StoreFileResult::Exists { exists } => Ok(exists),
            other => Err(format!("unexpected file_exists result: {other:?}")),
        }
    }
    /// Deletes legacy pre-ORM nodes whose ID starts with `id_prefix` (with a non-empty suffix) and
    /// whose tags are a subset of `{tag}` (either untagged `[]` or solely `[tag]`).
    ///
    /// Requiring both prevents bare topic-tag collisions and multi-tagged nodes from being deleted
    /// during startup cleanup.
    pub fn delete_legacy_nodes(&self, tag: &str, id_prefix: &str) -> Result<(), String> {
        let norm_tag = normalize_tag(tag)?;
        let prefix = validate_id("id_prefix", id_prefix)?;
        let is_legacy_node = |n: &Node| {
            !n.deleted
                && n.id.strip_prefix(prefix).is_some_and(|rest| !rest.trim().is_empty())
                && n.tags.iter().all(|t| t == &norm_tag)
        };
        let mut by_owner: std::collections::BTreeMap<String, Vec<CommitOp>> =
            std::collections::BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut multi_user: Option<bool> = None;
        for n in self
            .node_query(NodeQuery {
                tags: vec![norm_tag.clone()],
                limit: Some(500),
                ..Default::default()
            })?
            .into_iter()
            .chain(self.node_query(NodeQuery { limit: Some(500), ..Default::default() })?)
            .filter(is_legacy_node)
        {
            if seen.insert(n.id.clone()) {
                let actor =
                    if n.owner.trim().is_empty() || crate::backend::is_store_principal(&n.owner) {
                        let is_mu = match multi_user {
                            Some(v) => v,
                            None => *multi_user.insert(self.is_multi_user()?),
                        };
                        if is_mu {
                            if self.explicit_caller {
                                self.default_caller.principal.clone()
                            } else {
                                STORE_PRINCIPAL.to_string()
                            }
                        } else {
                            DEFAULT_HUMAN_PRINCIPAL.to_string()
                        }
                    } else {
                        Caller::new(&n.owner).principal
                    };
                by_owner
                    .entry(actor.clone())
                    .or_default()
                    .push(CommitOp::DeleteNode { id: n.id, actor });
            }
        }
        for (actor, ops) in by_owner {
            self.commit_as(&Caller::raw(actor), &[], &ops).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn table_list<R: StoreRecord>(&self) -> Result<Vec<R>, String> {
        self.table_query(TableQuery::new())
    }
    pub fn table_list_versioned<R: StoreRecord>(&self) -> Result<Vec<VersionedRow<R>>, String> {
        self.table_query_versioned(TableQuery::new())
    }
    pub fn table_filter<R: StoreRecord>(&self, filter: Filter) -> Result<Vec<R>, String> {
        self.table_query(TableQuery::new().filter(filter))
    }
    pub fn table_put<R: StoreRecord>(
        &self,
        c: &Caller,
        record: &R,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let actor = self.actor(c)?;
        let caller = Caller::raw(actor.clone());
        let pre = table_pre::<R>(record.primary_key_val(), expected_version)?;
        let op = CommitOp::table_put(&actor, record, silent)?;
        let row = first_of(self.c1(&caller, pre.as_slice(), op)?.table_rows, "table row")?.row;
        decode_versioned::<R>(&row)
    }
    pub fn table_patch<R: StoreRecord>(
        &self,
        c: &Caller,
        pk: impl Into<SqlVal>,
        fields: BTreeMap<String, SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let (actor, pk) = (self.actor(c)?, pk.into());
        let caller = Caller::raw(actor.clone());
        let pre = table_pre::<R>(pk.clone(), expected_version)?;
        let op = CommitOp::table_patch::<R>(&actor, pk, fields, silent);
        let row = first_of(self.c1(&caller, pre.as_slice(), op)?.table_rows, "table row")?.row;
        decode_versioned::<R>(&row)
    }
    pub fn table_touch<R: StoreRecord>(
        &self,
        c: &Caller,
        pk: impl Into<SqlVal>,
        col: &str,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.table_patch(
            c,
            pk,
            BTreeMap::from([(col.to_owned(), self.now_ms().into())]),
            expected_version,
            silent,
        )
    }
    pub fn table_merge_json<R: StoreRecord>(
        &self,
        c: &Caller,
        pk: impl Into<SqlVal>,
        col: &str,
        patch: impl IntoIterator<Item = (String, Option<Value>)>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let pk = pk.into();
        let cur = self.table_get_versioned::<R>(pk.clone())?.ok_or_else(|| {
            format!("row '{}' in table '{}' does not exist", pk.display_key(), R::SCHEMA.name)
        })?;
        let expected = Some(cur.version);
        let cols = cur.record.to_columns()?;
        let cur_json = match cols.get(col) {
            Some(SqlVal::Json(v)) => v.clone(),
            Some(SqlVal::Null) | None => Value::Object(Default::default()),
            other => return Err(format!("column '{col}' is not Json: {other:?}")),
        };
        let merged = merge_json_object(cur_json, patch);
        self.table_patch::<R>(
            c,
            pk,
            BTreeMap::from([(col.to_owned(), merged.into())]),
            expected,
            silent,
        )
    }
    pub fn table_upsert_cas<R: StoreRecord>(
        &self,
        c: &Caller,
        pk: impl Into<SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
        f: impl FnOnce(Option<R>) -> Result<R, String>,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let pk = pk.into();
        let cur = self.table_get_versioned::<R>(pk.clone())?;
        let ver = expected_version.or_else(|| cur.as_ref().map(|v| v.version));
        let next = f(cur.map(|v| v.record))?;
        self.table_put(c, &next, ver, silent)
    }
    pub fn table_delete<R: StoreRecord>(
        &self,
        c: &Caller,
        pk: impl Into<SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<bool, String> {
        self.ensure_record_table::<R>()?;
        let (actor, pk) = (self.actor(c)?, pk.into());
        let caller = Caller::raw(actor.clone());
        let pre = table_pre::<R>(pk.clone(), expected_version)?;
        let op = CommitOp::table_delete::<R>(&actor, pk, silent);
        Ok(!self.c1(&caller, pre.as_slice(), op)?.deleted_rows.is_empty())
    }
    pub fn raw_table_get(
        &self,
        table: &str,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<RowData>, String> {
        match self.read(StoreRead::TableGet { table: table.into(), pk: pk.into() }) {
            Ok(StoreReadResult::TableRow(r)) => Ok(r),
            Ok(_) => Err("unexpected result".into()),
            Err(e) if is_unregistered_table_err(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn raw_table_query(&self, table: &str, query: TableQuery) -> Result<Vec<RowData>, String> {
        match self.read(StoreRead::TableQuery { table: table.into(), query }) {
            Ok(StoreReadResult::TableRows(rs)) => Ok(rs),
            Ok(_) => Err("unexpected result".into()),
            Err(e) if is_unregistered_table_err(&e) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
    pub fn raw_table_merge_json(
        &self,
        c: &Caller,
        table: &str,
        pk: impl Into<SqlVal>,
        col: &str,
        patch: impl IntoIterator<Item = (String, Option<Value>)>,
        silent: bool,
    ) -> Result<RowData, String> {
        let (actor, pk) = (self.actor(c)?.to_string(), pk.into());
        let row = self.raw_table_get(table, pk.clone())?.ok_or_else(|| {
            format!("row '{}' in table '{table}' does not exist", pk.display_key())
        })?;
        let is_text = matches!(row.columns.get(col), Some(SqlVal::Text(_)));
        let merged = merge_json_object(row.get_json(col)?, patch);
        let val = if is_text { SqlVal::Text(merged.to_string()) } else { SqlVal::Json(merged) };
        let pre: Vec<Precondition> = row
            .version
            .map(|expected| Precondition::TableVersion {
                table: table.into(),
                pk: pk.clone(),
                expected,
            })
            .into_iter()
            .collect();
        let caller = Caller::raw(actor.clone());
        let op = CommitOp::TablePatch {
            table: table.into(),
            pk,
            fields: BTreeMap::from([(col.to_owned(), val)]),
            actor,
            silent,
        };
        Ok(first_of(self.c1(&caller, &pre, op)?.table_rows, "table row")?.row)
    }
    pub fn raw_table_delete(
        &self,
        c: &Caller,
        table: &str,
        pk: impl Into<SqlVal>,
        silent: bool,
    ) -> Result<bool, String> {
        let pk = pk.into();
        if self.raw_table_get(table, pk.clone())?.is_none() {
            return Ok(false);
        }
        let actor = self.actor(c)?;
        let caller = Caller::raw(actor.clone());
        let op = CommitOp::TableDelete { table: table.into(), pk, actor, silent };
        Ok(!self.commit_as(&caller, &[], &[op])?.deleted_rows.is_empty())
    }
}

/// Builds the `store://` emit route [`Func`] forwarding agent/rule emissions into `store`.
///
/// - `store://<target>` emits a `StoreEvent` with `target = <target>` (defaulting to
///   `event.payload["target"]` or `"*"` when `<target>` is empty).
/// - When `event.kind == "store.commit"` and `event.payload["ops"]` is an array of [`CommitOp`],
///   commits those ops (plus optional `event.payload["preconditions"]`) atomically as `caller`.
pub fn store_emit_func(store: Store, caller: Caller) -> Func {
    Func::on("emit.store", std::iter::empty::<&str>(), move |input, _state| {
        let store = store.clone();
        let caller = caller.clone();
        async move {
            let route = input.name.trim().to_string();
            let Some((scheme, raw_rest)) = route.split_once("://") else {
                return Err(format!("invalid store:// target '{route}': missing '://'"));
            };
            if !scheme.eq_ignore_ascii_case("store") {
                return Err(format!(
                    "invalid store:// target '{route}': expected scheme 'store'"
                ));
            }
            let ev = input.event;
            let actor = canonical_caller_principal(&caller.principal)?;
            let eff_caller = Caller::raw(actor.clone());
            if ev.kind == "store.commit" {
                if let Some(ops_val) = ev.payload.get("ops") {
                    let ops: Vec<CommitOp> = serde_json::from_value(ops_val.clone())
                        .map_err(|e| format!("invalid store.commit ops: {e}"))?;
                    let pre: Vec<Precondition> = match ev.payload.get("preconditions") {
                        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                            .map_err(|e| format!("invalid store.commit preconditions: {e}"))?,
                        _ => Vec::new(),
                    };
                    store
                        .commit_async_as(&eff_caller, &pre, &ops)
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(Output::default());
                }
            }
            let suffix = opt_trimmed(Some(raw_rest))
                .or_else(|| {
                    ev.payload.get("target").and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s)))
                })
                .ok_or_else(|| format!("invalid store:// target '{route}': target must not be empty"))?;
            let op = CommitOp::EmitEvent {
                kind: ev.kind,
                actor,
                target: suffix,
                payload: ev.payload,
            };
            store.commit_async_as(&eff_caller, &[], &[op]).await.map_err(|e| e.to_string())?;
            Ok(Output::default())
        }
    })
}

/// First-class `core::Plugin` registration for [`Store`]: installs actor-scoped `StateFn` +
/// `StatePutFn`, registers the `store://` emit sink, optionally registers `store_*` tools, and
/// installs the push-woken [`StoreWatcher`] `Source` when configured.
impl Plugin for Store {
    fn name(&self) -> &str {
        "store"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_core::tool::ContextToolExt;
        let actor_id = self
            .plugin_opts
            .actor_id
            .clone()
            .or_else(|| opt_trimmed(ctx.trusted().get("principal").and_then(Value::as_str)))
            .unwrap_or_else(|| self.default_caller.principal.clone());
        let actor_id = canonical_caller_principal(&actor_id)?;
        let caller = Caller::raw(actor_id.clone());
        if ctx.trusted().get("principal").is_none() {
            ctx.set_trusted("principal", json!(actor_id));
        }
        ctx.set_state_io(self.scoped_state_fn(&actor_id), self.scoped_state_put_fn(&actor_id));
        ctx.emit_handler("store", store_emit_func(self.clone(), caller.clone()));
        {
            use impromptu_core::{EntityScope, PluginContractMeta};
            use impromptu_core::contracts::ContextContractExt;
            ctx.declare_plugin_contract(
                PluginContractMeta::new("store_client", EntityScope::Agent)
                    .kind(impromptu_core::contracts::PluginGroupKind::Adapter)
                    .pinned(true)
                    .binary("impromptu-store")
                    .description("Agent-side Store client bridge registering the store:// emit router, Store tools, and store.event delivery.")
                    .emit_schemes(&["store"])
                    .lifecycle_emits(&["store.event"]),
            );
        }
        if self.plugin_opts.enable_tools {
            let slot = StoreSlot {
                alias: crate::adapter::DEFAULT_STORE_ALIAS.to_string(),
                store: self.clone(),
                default_caller: caller,
                primary: true,
            };
            StoreRouter::from_stores(vec![slot])?.register(ctx);
        }
        if let Some(ref wcfg) = self.plugin_opts.watcher {
            StoreWatcher::new(self.clone(), wcfg.clone()).register_source(ctx);
        }
        Ok(())
    }
}
fn merge_json_object(
    cur: Value,
    patch: impl IntoIterator<Item = (String, Option<Value>)>,
) -> Value {
    let mut obj = match cur {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    for (k, v) in patch {
        match v {
            Some(val) => {
                obj.insert(k, val);
            }
            None => {
                obj.remove(&k);
            }
        }
    }
    Value::Object(obj)
}
fn decode_versioned<R: StoreRecord>(row: &RowData) -> Result<VersionedRow<R>, String> {
    Ok(VersionedRow {
        record: R::from_row(row)?,
        version: row.version.unwrap_or(0),
        updated_at: row.updated_at.unwrap_or(0),
    })
}
fn table_pre<R: StoreRecord>(
    pk: SqlVal,
    expected_version: Option<u64>,
) -> Result<Option<Precondition>, String> {
    let Some(expected) = expected_version else { return Ok(None) };
    if !R::SCHEMA.versioned {
        return Err(format!("table '{}' is not versioned", R::SCHEMA.name));
    }
    Ok(Some(Precondition::TableVersion { table: R::SCHEMA.name.into(), pk, expected }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}
impl StoreError {
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m) | Self::NotFound(m) | Self::Internal(m) => m,
        }
    }
}
impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for StoreError {}
impl From<StoreError> for String {
    fn from(e: StoreError) -> Self {
        e.to_string()
    }
}

pub use impromptu_core::state::{
    commit_fresh_numbered_backend, human_caller, is_ephemeral_temp_target, next_numbered_id,
    store_caller, DEFAULT_STORE_DB_NAME,
};

/// Idempotently migrates legacy edges on `store` using caller-supplied, domain-free `rules`.
pub fn backfill_typed_edges(
    store: &Store,
    caller: &Caller,
    rules: &[EdgeBackfillRule],
) -> Result<EdgeBackfillReport, String> {
    store.backfill_typed_edges(caller, rules)
}

pub fn validate_identifier(field: &str, raw: &str) -> Result<String, StoreError> {
    impromptu_core::state::validate_store_identifier(field, raw).map_err(StoreError::BadRequest)
}

/// RAII handle for a collision-free, owner-only (`0700` on Unix) temporary directory housing an
/// auto-temp `store.db` and its sidecars (`-wal`, `-shm`, `.sock`, `.lock`, `.pid`, `.sock.token`),
/// backed by [`tempfile::TempDir`] so dropping the last clone removes the entire directory.
#[derive(Clone, Debug)]
pub struct EphemeralStoreDir {
    dir: Arc<tempfile::TempDir>,
    db_path: PathBuf,
}

impl EphemeralStoreDir {
    /// Allocates a unique temporary directory for an ephemeral `store.db`.
    pub fn allocate() -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("impromptu-ephemeral-")
            .tempdir()
            .map_err(|e| format!("failed to create ephemeral store dir: {e}"))?;
        let db_path = dir.path().join(DEFAULT_STORE_DB_NAME);
        Ok(Self { dir: Arc::new(dir), db_path })
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }
}

/// Fallback mode when opening a zero-setup [`Store`] without an explicit configured path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EphemeralStoreMode {
    /// Zero-setup isolated in-process `:memory:` Store (default; zero filesystem or socket state).
    #[default]
    Memory,
    /// Collision-free `0700` auto-temp `store.db` SQLite Store with RAII cleanup on drop.
    TempSqlite,
}

/// Zero-setup ephemeral [`Store`] (in-process `:memory:` or RAII-cleaned auto-temp `store.db`).
#[derive(Clone)]
pub struct EphemeralStore {
    store: Store,
    temp_dir: Option<EphemeralStoreDir>,
}

impl EphemeralStore {
    /// Opens an isolated zero-setup in-process `:memory:` [`Store`] (zero filesystem artifacts).
    pub fn memory() -> Self {
        Self {
            store: crate::memory::in_memory_store(),
            temp_dir: None,
        }
    }

    /// Opens an isolated auto-temp `store.db` SQLite [`Store`] inside a unique `0700` directory
    /// that cleans up all database, WAL, lock, and socket sidecars when dropped.
    #[cfg(feature = "sqlite")]
    pub fn temp_sqlite() -> Result<Self, String> {
        let dir = EphemeralStoreDir::allocate()?;
        let store = crate::sqlite::open_sqlite_store(dir.db_path())?;
        Ok(Self { store, temp_dir: Some(dir) })
    }

    /// Opens a zero-setup ephemeral [`Store`] for an unconfigured run using `mode`.
    pub fn open_mode(mode: EphemeralStoreMode) -> Result<Self, String> {
        match mode {
            EphemeralStoreMode::Memory => Ok(Self::memory()),
            EphemeralStoreMode::TempSqlite => {
                #[cfg(feature = "sqlite")]
                {
                    Self::temp_sqlite()
                }
                #[cfg(not(feature = "sqlite"))]
                {
                    Err("ephemeral temp SQLite store requires the `sqlite` feature".into())
                }
            }
        }
    }

    /// Wraps an already-opened [`Store`] paired with an [`EphemeralStoreDir`] cleanup guard.
    pub fn from_temp_dir(store: Store, dir: EphemeralStoreDir) -> Self {
        Self { store, temp_dir: Some(dir) }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn is_memory(&self) -> bool {
        self.temp_dir.is_none()
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.temp_dir.as_ref().map(EphemeralStoreDir::db_path)
    }

    pub fn temp_dir(&self) -> Option<&EphemeralStoreDir> {
        self.temp_dir.as_ref()
    }

    pub fn target(&self) -> String {
        match self.db_path() {
            Some(p) => p.to_string_lossy().into_owned(),
            None => ":memory:".to_string(),
        }
    }
}

pub fn resolve_store_db_path(raw: Option<&str>) -> PathBuf {
    raw.and_then(resolve_path).unwrap_or_else(|| state_dir().join(DEFAULT_STORE_DB_NAME))
}
pub fn query_recent_nodes(s: &Store) -> Result<Vec<Node>, String> {
    s.node_query(NodeQuery { limit: Some(500), ..Default::default() })
}
pub fn commit_fresh_numbered_result(
    store: &Store,
    actor: Option<&str>,
    prefix: &str,
    nodes: &[Node],
    mut build: impl FnMut(&str) -> Vec<CommitOp>,
) -> Result<(String, CommitResult), String> {
    let next = next_numbered_id(prefix, nodes.iter().map(|n| n.id.as_str()));
    let mut seq = next.strip_prefix(prefix).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
    loop {
        let id = format!("{prefix}{seq}");
        let pre = [Precondition::NodeVersion { id: id.clone(), expected: 0 }];
        let ops = build(&id);
        let outcome = match actor {
            Some(a) => store.commit_as(&Caller::new(a), &pre, &ops),
            None => store.commit(&pre, &ops),
        };
        match outcome {
            Ok(res) => return Ok((id, res)),
            Err(CommitError::PreconditionFailed(_)) if seq < 10_000 => seq += 1,
            Err(err) => return Err(err.to_string()),
        }
    }
}

pub fn commit_fresh_numbered(
    store: &Store,
    prefix: &str,
    nodes: &[Node],
    build: impl FnMut(&str) -> Vec<CommitOp>,
) -> Result<(String, u64), String> {
    let (id, res) = commit_fresh_numbered_result(store, None, prefix, nodes, build)?;
    Ok((id, res.events.last().map_or(0, |e| e.seq)))
}

/// Stateless null-sink [`StoreBackend`] for `--store noop` and schema-only tool inspection.
#[derive(Clone)]
pub struct NoopBackend {
    hub: Arc<PublishHub>,
    clock: ClockFn,
}

impl Default for NoopBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NoopBackend {
    pub fn new() -> Self {
        Self {
            hub: Arc::new(PublishHub::default()),
            clock: Arc::new(epoch_now_ms),
        }
    }
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }
}

impl StoreBackend for NoopBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        schema.validate()
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        spec.validate()
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        validate_commit_inputs(pre, ops)?;
        Ok(CommitResult::default())
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        use StoreReadResult as R;
        Ok(match req {
            StoreRead::Node { id } => {
                validate_id("node id", &id)?;
                R::Node(None)
            }
            StoreRead::Nodes { .. } => R::Nodes(Vec::new()),
            StoreRead::TagCounts { .. } => R::TagCounts(Vec::new()),
            StoreRead::NodeTagEntries { .. } => R::NodeTagEntries(Vec::new()),
            StoreRead::Edges { .. } => R::Edges(Vec::new()),
            StoreRead::EventsSince { .. } | StoreRead::EventsQuery { .. } => R::Events(Vec::new()),
            StoreRead::HeadSeq => R::HeadSeq(0),
            StoreRead::TableGet { .. } => R::TableRow(None),
            StoreRead::TableQuery { .. } => R::TableRows(Vec::new()),
            StoreRead::AfterCursor => R::AfterCursor(0),
            StoreRead::SyncMeta => R::SyncMeta(StoreSyncMeta {
                store_uid: "00000000000000000000000000000000".into(),
                schema_version: 1,
                head_seq: 0,
                events_floor_seq: 0,
            }),
            StoreRead::Snapshot { reads } => {
                validate_snapshot_reads(&reads)?;
                let mut results = Vec::with_capacity(reads.len());
                for sub in reads {
                    results.push(self.read(sub)?);
                }
                R::Snapshot(StoreSnapshot {
                    store_uid: "00000000000000000000000000000000".into(),
                    schema_version: 1,
                    seq: 0,
                    events_floor_seq: 0,
                    results,
                })
            }
        })
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        spec.validate()?;
        let req_table = match &req {
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => table,
            _ => return Err("try_read_table only supports TableGet and TableQuery".into()),
        };
        if req_table != &spec.name {
            return Err(format!(
                "table mismatch: expected '{}', got '{req_table}'",
                spec.name
            ));
        }
        Ok(None)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.hub.subscribe(handles, false)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.hub.subscribe(&[], true)
    }

    fn now_ms(&self) -> i64 {
        (self.clock)()
    }
}

/// [`StoreBackend`] wrapper over [`Store`] that routes every commit and opened sibling through
/// [`Store`]'s [`StoreHooks`] (`store.commit.before` / `store.commit.after`) and
/// [`ProtectedWrites`] policy, while forwarding all remaining operations to the inner backend.
#[derive(Clone, Debug)]
pub struct HookedStoreBackend(Store);

impl HookedStoreBackend {
    pub fn new(store: Store) -> Self {
        Self(store)
    }
}

impl From<Store> for HookedStoreBackend {
    fn from(store: Store) -> Self {
        Self::new(store)
    }
}

impl From<Store> for Arc<dyn StoreBackend> {
    fn from(store: Store) -> Self {
        store.as_hooked_backend()
    }
}

impl From<&Store> for Arc<dyn StoreBackend> {
    fn from(store: &Store) -> Self {
        store.as_hooked_backend()
    }
}

impl StoreBackend for Store {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        Store::ensure_table(self, schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        Store::ensure_table_spec(self, spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        Store::commit(self, preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        Store::commit_with_meta(self, &Caller::raw(caller), preconditions, ops, meta.clone())
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_delegated_tags(
            &Caller::raw(caller),
            preconditions,
            ops,
            delegated_tags.to_vec(),
        )
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        if let Some(ref token) = self.scope_token {
            return lookup_scoped_commit_dedupe(
                self.backend.as_ref(),
                token,
                caller,
                client_op_id,
                request_hash,
            );
        }
        self.backend.lookup_commit_dedupe(caller, client_op_id, request_hash)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.backend.reserve_op(caller, client_op_id, boot_id, request_hash)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        self.backend.renew_op(caller, client_op_id, boot_id)
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.backend.complete_op(caller, client_op_id, boot_id, completion)
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        self.backend.fail_op_unknown(caller, client_op_id, boot_id)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        self.backend.op_status(caller, client_op_id, current_boot_id)
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        Store::prune_events_through(self, through_seq)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        Store::read(self, req)
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        Store::active_nodes_page(self, after_id, limit)
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        Store::query_tagged_page(self, req)
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        Store::query_incoming_tree(self, req)
    }

    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        Store::events_page(self, req)
    }

    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.try_read_table_scoped(schema, req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        Store::try_read_table_spec(self, spec, req)
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        Store::table_revs(self, tables)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        Store::subscribe(self, handles).unwrap_or_else(|_| closed_subscription())
    }

    fn subscribe_all(&self) -> StoreSubscription {
        Store::subscribe_all(self).unwrap_or_else(|_| closed_subscription())
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        if self.scope_token.is_none() {
            return self.backend.subscribe_filtered(handles, filter);
        }
        Store::subscribe_filtered(self, handles, filter).unwrap_or_else(|_| closed_subscription())
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        let Some(ref token) = self.scope_token else {
            return self.backend.deleted_node_tags(id);
        };
        verify_scope_token_live(self.backend.as_ref(), token).ok()?;
        if let Some(parsed) = crate::policy::parse_scope_policy_node_id(id) {
            let r = parsed.ok()?;
            if !token.can_read(r.scope_id()) {
                return None;
            }
        }
        let tags = self.backend.deleted_node_tags(id)?;
        let eff = resolve_deleted_node_scope(id, &tags).ok()?;
        token.can_read(&eff).then_some(tags)
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.backend.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.backend.isolated_edge_kinds()
    }

    fn path(&self) -> Option<&Path> {
        Store::path(self)
    }

    fn now_ms(&self) -> i64 {
        Store::now_ms(self)
    }

    fn after_cursor(&self) -> Result<u64, String> {
        self.backend.after_cursor()
    }

    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        self.backend.advance_after_cursor(seq)
    }

    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        self.backend.advance_after_cursor_fenced(seq, lease_key, fencing_token)
    }

    fn is_distributed(&self) -> bool {
        self.backend.is_distributed()
    }

    fn is_remote_rpc(&self) -> bool {
        self.backend.is_remote_rpc()
    }

    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        Store::simulate_scratch(self, known_tables, req)
    }

    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.backend.simulate_scratch_empty(known_tables, req)
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        Store::file_action(self, path, action)
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        Store::open_sibling(self, filename).map(|opt| opt.map(|sib| sib.as_hooked_backend()))
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        Store::drop_table(self, table)
    }

    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        Store::export(self, req)
    }

    fn cancel_reconnect(&self) {
        Store::cancel_reconnect(self);
    }

    fn mutable_tag_prefixes(&self) -> Vec<String> {
        Store::mutable_tag_prefixes(self)
    }

    fn explicit_caller(&self) -> Option<Caller> {
        if self.has_explicit_caller() {
            Some(self.default_caller().clone())
        } else {
            None
        }
    }
}

impl StoreBackend for HookedStoreBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        <Store as StoreBackend>::ensure_table(&self.0, schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        <Store as StoreBackend>::ensure_table_spec(&self.0, spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        <Store as StoreBackend>::commit(&self.0, preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        <Store as StoreBackend>::commit_with_meta(&self.0, caller, preconditions, ops, meta)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        <Store as StoreBackend>::commit_as_caller(
            &self.0,
            caller,
            preconditions,
            ops,
            delegated_tags,
        )
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        <Store as StoreBackend>::lookup_commit_dedupe(&self.0, caller, client_op_id, request_hash)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        <Store as StoreBackend>::reserve_op(&self.0, caller, client_op_id, boot_id, request_hash)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        <Store as StoreBackend>::renew_op(&self.0, caller, client_op_id, boot_id)
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        <Store as StoreBackend>::complete_op(&self.0, caller, client_op_id, boot_id, completion)
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        <Store as StoreBackend>::fail_op_unknown(&self.0, caller, client_op_id, boot_id)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        <Store as StoreBackend>::op_status(&self.0, caller, client_op_id, current_boot_id)
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        <Store as StoreBackend>::prune_events_through(&self.0, through_seq)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        <Store as StoreBackend>::read(&self.0, req)
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        <Store as StoreBackend>::active_nodes_page(&self.0, after_id, limit)
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        <Store as StoreBackend>::query_tagged_page(&self.0, req)
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        <Store as StoreBackend>::query_incoming_tree(&self.0, req)
    }

    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        <Store as StoreBackend>::query_events_page(&self.0, req)
    }

    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        <Store as StoreBackend>::try_read_table(&self.0, schema, req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        <Store as StoreBackend>::try_read_table_spec(&self.0, spec, req)
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        <Store as StoreBackend>::table_revs(&self.0, tables)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        <Store as StoreBackend>::subscribe(&self.0, handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        <Store as StoreBackend>::subscribe_all(&self.0)
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        <Store as StoreBackend>::subscribe_filtered(&self.0, handles, filter)
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        <Store as StoreBackend>::deleted_node_tags(&self.0, id)
    }

    fn isolate_edge_kind(&self, kind: &str) {
        <Store as StoreBackend>::isolate_edge_kind(&self.0, kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        <Store as StoreBackend>::isolated_edge_kinds(&self.0)
    }

    fn path(&self) -> Option<&Path> {
        <Store as StoreBackend>::path(&self.0)
    }

    fn now_ms(&self) -> i64 {
        <Store as StoreBackend>::now_ms(&self.0)
    }

    fn after_cursor(&self) -> Result<u64, String> {
        <Store as StoreBackend>::after_cursor(&self.0)
    }

    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        <Store as StoreBackend>::advance_after_cursor(&self.0, seq)
    }

    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        <Store as StoreBackend>::advance_after_cursor_fenced(
            &self.0,
            seq,
            lease_key,
            fencing_token,
        )
    }

    fn is_distributed(&self) -> bool {
        <Store as StoreBackend>::is_distributed(&self.0)
    }

    fn is_remote_rpc(&self) -> bool {
        <Store as StoreBackend>::is_remote_rpc(&self.0)
    }

    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        <Store as StoreBackend>::simulate_scratch(&self.0, known_tables, req)
    }

    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        <Store as StoreBackend>::simulate_scratch_empty(&self.0, known_tables, req)
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        <Store as StoreBackend>::file_action(&self.0, path, action)
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        <Store as StoreBackend>::open_sibling(&self.0, filename)
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        <Store as StoreBackend>::drop_table(&self.0, table)
    }

    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        <Store as StoreBackend>::export(&self.0, req)
    }

    fn cancel_reconnect(&self) {
        <Store as StoreBackend>::cancel_reconnect(&self.0);
    }

    fn mutable_tag_prefixes(&self) -> Vec<String> {
        <Store as StoreBackend>::mutable_tag_prefixes(&self.0)
    }

    fn explicit_caller(&self) -> Option<Caller> {
        <Store as StoreBackend>::explicit_caller(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::EVENT_STORE_COMMIT_BEFORE;
    use impromptu_core::{Func, Output};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn install_before_counter(store: &Store) -> Arc<AtomicUsize> {
        struct CountBefore(Arc<AtomicUsize>);
        impl Plugin for CountBefore {
            fn name(&self) -> &'static str {
                "test_store_backend_before_counter"
            }
            fn register(&self, ctx: &mut Context) -> Result<(), String> {
                let hits = Arc::clone(&self.0);
                ctx.func(Func::on(
                    "test_store_backend_before_counter",
                    [EVENT_STORE_COMMIT_BEFORE],
                    move |_, _| {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            Ok(Output::default())
                        }
                    },
                ));
                Ok(())
            }
        }
        let hits = Arc::new(AtomicUsize::new(0));
        store.install_hook_plugin(&CountBefore(Arc::clone(&hits))).expect("install before hook");
        hits
    }

    fn agent_protected_write_op(id: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: vec!["pinned".into()],
            owner: "agent:w1".into(),
            body: json!({"v": 1}),
        }
    }

    fn normal_write_op(id: &str, owner: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: vec!["item".into()],
            owner: owner.to_string(),
            body: json!({"ok": true}),
        }
    }

    fn commit_via_dyn(
        b: &dyn StoreBackend,
        caller: &str,
        op: CommitOp,
    ) -> Result<CommitResult, CommitError> {
        b.commit_with_meta(caller, &[], &[op], &CommitMeta::default())
    }

    #[test]
    fn store_ref_coerces_to_dyn_store_backend_and_enforces_hooks_and_siblings() {
        let store = crate::in_memory_store();
        let before_hits = install_before_counter(&store);

        // ProtectedWrites blocks agent write to protected `pinned` tag via `&store` -> `&dyn StoreBackend`.
        let err = commit_via_dyn(&store, "agent:w1", agent_protected_write_op("pin:blocked"))
            .expect_err("ProtectedWrites must reject agent protected write on &store");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "unexpected error: {err:?}");
        assert!(store.node_get("pin:blocked").unwrap().is_none());

        // Allowed commit fires custom `store.commit.before` hook (never raw unhooked backend).
        let hits_before = before_hits.load(Ordering::SeqCst);
        let res = commit_via_dyn(&store, "agent:w1", normal_write_op("item:1", "agent:w1"))
            .expect("allowed commit through &dyn StoreBackend");
        assert_eq!(res.nodes.len(), 1);
        assert_eq!(before_hits.load(Ordering::SeqCst), hits_before + 1);

        // Plain `commit`, `commit_as_caller`, and `file_action` also route through Store hooks/guards.
        let as_dyn: &dyn StoreBackend = &store;
        assert!(matches!(
            as_dyn.commit(&[], &[agent_protected_write_op("pin:plain")]),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            as_dyn.commit_as_caller("agent:w1", &[], &[agent_protected_write_op("pin:as")], &[]),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(as_dyn.file_action("../escape", StoreFileAction::Exists).is_err());

        // Sibling opened through `&store as &dyn StoreBackend` remains hooked.
        let sib = as_dyn.open_sibling("aux.db").unwrap().expect("memory sibling");
        let sib_err =
            commit_via_dyn(sib.as_ref(), "agent:w1", agent_protected_write_op("pin:sib"))
                .expect_err("sibling opened from &store must enforce ProtectedWrites");
        assert!(
            matches!(sib_err, CommitError::PermissionDenied(_)),
            "unexpected error: {sib_err:?}"
        );
    }

    #[test]
    fn arc_dyn_store_backend_from_store_and_ref_enforces_hooks() {
        let store = crate::in_memory_store();
        let before_hits = install_before_counter(&store);

        let from_ref: Arc<dyn StoreBackend> = Arc::<dyn StoreBackend>::from(&store);
        assert!(matches!(
            commit_via_dyn(from_ref.as_ref(), "agent:w1", agent_protected_write_op("pin:ref")),
            Err(CommitError::PermissionDenied(_))
        ));
        commit_via_dyn(from_ref.as_ref(), "agent:w1", normal_write_op("item:ref", "agent:w1"))
            .expect("allowed commit via From<&Store>");
        assert_eq!(before_hits.load(Ordering::SeqCst), 1);

        let from_owned: Arc<dyn StoreBackend> = Arc::<dyn StoreBackend>::from(store);
        assert!(matches!(
            commit_via_dyn(
                from_owned.as_ref(),
                "agent:w1",
                agent_protected_write_op("pin:owned"),
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        commit_via_dyn(from_owned.as_ref(), "agent:w1", normal_write_op("item:owned", "agent:w1"))
            .expect("allowed commit via From<Store>");
        assert_eq!(before_hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn mutable_tag_prefixes_reflects_live_updates_on_store_and_hooked_backend() {
        fn read_prefixes(b: &dyn StoreBackend) -> Vec<String> {
            b.mutable_tag_prefixes()
        }

        let store = crate::in_memory_store();
        let hooked = store.as_hooked_backend();
        let host_defaults = impromptu_core::state::host_protected_writes_rules().mutable_tag_prefixes;

        // Raw unhooked backend returns host defaults; Store and HookedStoreBackend match initially.
        assert_eq!(store.backend().mutable_tag_prefixes(), host_defaults);
        assert_eq!(read_prefixes(&store), host_defaults);
        assert_eq!(hooked.mutable_tag_prefixes(), host_defaults);

        // Live in-place policy extension surfaces immediately through both `&store` and hooked Arc.
        store
            .update_protected_writes(|pw| pw.mutable_tag_prefixes.push("lane:".into()))
            .expect("update_protected_writes");
        assert!(read_prefixes(&store).iter().any(|p| p == "lane:"));
        assert!(hooked.mutable_tag_prefixes().iter().any(|p| p == "lane:"));
        assert!(!store.backend().mutable_tag_prefixes().iter().any(|p| p == "lane:"));

        // Opened sibling inherits the live extended mutable_tag_prefixes.
        let sib = (&store as &dyn StoreBackend)
            .open_sibling("prefixes.db")
            .unwrap()
            .expect("memory sibling");
        assert!(sib.mutable_tag_prefixes().iter().any(|p| p == "lane:"));
    }

    #[test]
    fn explicit_caller_preserves_scoped_store_caller_across_dyn_and_from() {
        fn read_caller(b: &dyn StoreBackend) -> Option<Caller> {
            b.explicit_caller()
        }

        let store = crate::in_memory_store();
        assert_eq!(store.backend().explicit_caller(), None);
        assert_eq!(read_caller(&store), None);
        assert_eq!(store.as_hooked_backend().explicit_caller(), None);

        let caller = Caller::agent("worker-42").expect("valid agent caller");
        let scoped = store.with_caller(caller.clone());
        assert_eq!(read_caller(&scoped), Some(caller.clone()));
        assert_eq!(scoped.as_hooked_backend().explicit_caller(), Some(caller.clone()));
        let from_ref: Arc<dyn StoreBackend> = (&scoped).into();
        assert_eq!(from_ref.explicit_caller(), Some(caller.clone()));
        let from_owned: Arc<dyn StoreBackend> = scoped.into();
        assert_eq!(from_owned.explicit_caller(), Some(caller));
    }
}
