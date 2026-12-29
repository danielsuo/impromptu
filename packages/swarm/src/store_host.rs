//! Fail-closed runtime Store seams (`SwarmStoreHost`, `SwarmHookRegistrar`, `SwarmBackendRouter`,
//! `IntoTurnStoreResolver`, and A2 `BridgeStoreBackend` helpers) with zero `impromptu_store` dep.

use crate::store_config::{SwarmWatcherConfig, SwarmWatcherHooks};
use crate::store_rules::{pure_is_node_visible_for_principal, pure_query_visible_events_page};
use impromptu_core::plugin::PluginPeerSlot;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    caller_for_store_ctx, check_turn_store_access, format_state_node_id, normalize_store_arg,
    redact_uri_passwords_in_text, try_resolve_store_profile_backend, turn_store_scope_from_trusted, validate_store_identifier, validate_trusted_caller_fields,
    AttachedBackend, AttachedBackendWatch, BridgeStoreBackend, Caller,
    CommitNormalizer, CommitOp, CommitResult, CommitValidator, ControlEventPredicate,
    EventsPageQuery, EventsPageResult, GraphSchemaRegistry, Node,
    ReadAuthorizerHandle, ResolvedTurnStore, StoreAccessKind,
    StoreSyncMeta,
    StoreAccessMode, StoreBackend, StoreBackendExt, StoreProfile, StoreRead, StoreReadResult,
    StoreTarget, TurnStoreResolver, UrgentEventPredicate,
    DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
};
use impromptu_core::tool::{ContextToolExt, FuncToolExt};
use impromptu_core::{Context, EventQueue, Func, Input, Output, StateFn, StatePutFn};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Bounded reverse-RPC timeout for standalone OOP `BridgeStoreBackend` calls.
pub const SWARM_STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Explicit, fail-closed hook registration target for authoritative in-process Stores.
///
/// Kept off [`StoreBackend`] so unhooked/remote/`BridgeStoreBackend` callers never silently no-op
/// `ProtectedWrites` mutable-tag, `GraphSchemaRegistry`, or `CommitValidator` installation.
pub trait SwarmHookRegistrar {
    fn has_hooks(&self) -> bool;
    fn has_schema_registry(&self) -> bool;
    fn register_graph_schemas(
        &self,
        f: &mut dyn FnMut(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String>;
    fn add_mutable_tag_prefixes(
        &self,
        mutable_prefixes: &[&str],
        store_mutable_prefixes: &[&str],
    ) -> Result<bool, String>;
    fn has_commit_normalizer(&self, name: &str) -> bool;
    fn register_commit_normalizer(
        &self,
        normalizer: Arc<dyn CommitNormalizer>,
    ) -> Result<(), String>;
    fn has_commit_validator(&self, name: &str) -> bool;
    fn register_commit_validator(&self, validator: Arc<dyn CommitValidator>) -> Result<(), String>;
}

/// Combined hooked Store + [`SwarmHookRegistrar`] target accepted by [`crate::configure_swarm_store`].
pub trait SwarmHookTarget: SwarmHookRegistrar {
    fn store_backend(&self) -> &dyn StoreBackend;
}

// ── Zero-I/O noop `BridgeStoreBackend` (probe schemas & `:noop:` targets; zero new `StoreBackend`) ─

pub(crate) fn noop_store_backend() -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(|method: &str, params: Value| {
        match method {
            "store/ensure_table" | "store/ensure_table_spec" | "store/isolate_edge_kind"
            | "store/clear_isolated_edge_kinds" | "store/cancel_reconnect" => Ok(json!({})),
            "store/isolated_edge_kinds" => Ok(json!({ "kinds": [] })),
            "store/commit" | "store/commit_with_meta" | "store/commit_as_caller" => {
                Ok(serde_json::to_value(CommitResult::default()).unwrap_or_else(|_| json!({})))
            }
            "store/read" => {
                let req: StoreRead = params
                    .get("req")
                    .cloned()
                    .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing req"))
                    .and_then(|v| {
                        serde_json::from_value(v)
                            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))
                    })?;
                let empty = noop_read_result(req);
                serde_json::to_value(empty)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
            "store/try_read_table" | "store/try_read_table_spec" => Ok(Value::Null),
            other => Err(RpcError::new(
                RpcErrorCode::MethodNotFound,
                format!("noop store backend does not support '{other}'"),
            )),
        }
    })))
}

fn noop_read_result(req: StoreRead) -> StoreReadResult {
    use StoreReadResult as R;
    match req {
        StoreRead::Node { .. } => R::Node(None),
        StoreRead::Nodes { .. } => R::Nodes(Vec::new()),
        StoreRead::TagCounts { .. } => R::TagCounts(Vec::new()),
        StoreRead::NodeTagEntries { .. } => R::NodeTagEntries(Vec::new()),
        StoreRead::Edges { .. } => R::Edges(Vec::new()),
        StoreRead::TableGet { .. } => R::TableRow(None),
        StoreRead::TableQuery { .. } => R::TableRows(Vec::new()),
        StoreRead::EventsSince { .. } | StoreRead::EventsQuery { .. } => R::Events(Vec::new()),
        StoreRead::HeadSeq => R::HeadSeq(0),
        StoreRead::AfterCursor => R::AfterCursor(0),
        StoreRead::SyncMeta => R::SyncMeta(StoreSyncMeta {
            store_uid: "00000000000000000000000000000000".into(),
            schema_version: 1,
            head_seq: 0,
            events_floor_seq: 0,
        }),
        StoreRead::Snapshot { reads } => R::Snapshot(impromptu_core::state::StoreSnapshot {
            store_uid: "00000000000000000000000000000000".into(),
            schema_version: 1,
            seq: 0,
            events_floor_seq: 0,
            results: reads.into_iter().map(noop_read_result).collect(),
        }),
    }
}

/// Builds a standalone A2 OOP [`BridgeStoreBackend`] forwarding `core::state::StoreBackend`
/// calls over the live reverse-RPC [`PluginPeerSlot`] with [`SWARM_STORE_BRIDGE_TIMEOUT`].
pub(crate) fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
    alias: Option<String>,
) -> Arc<dyn StoreBackend> {
    let mut bridge = BridgeStoreBackend::new(Arc::new(move |method: &str, params: Value| {
        let slot = slot.clone();
        let method = method.to_string();
        let cancel = slot.stop.clone();
        handle.block_on(async move {
            let peer = tokio::time::timeout(SWARM_STORE_BRIDGE_TIMEOUT, slot.wait())
                .await
                .map_err(|_| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        "swarm store bridge: timed out waiting for host peer",
                    )
                })?
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        "swarm store bridge: host peer disconnected",
                    )
                })?;
            peer.call(method, params, Some(SWARM_STORE_BRIDGE_TIMEOUT), Some(cancel)).await
        })
    }));
    if let Some(a) = alias {
        bridge = bridge.with_store_alias(a);
    }
    Arc::new(bridge)
}

// ── Backend-typed `SwarmBackendRouter` + `IntoTurnStoreResolver` + routed tool registration ─────

/// Single named [`StoreBackend`] slot inside [`SwarmBackendRouter`].
#[derive(Clone)]
pub struct SwarmBackendSlot {
    pub alias: String,
    pub backend: Arc<dyn StoreBackend>,
    pub default_caller: Caller,
    pub primary: bool,
}

/// Multi-store [`TurnStoreResolver`] backed strictly by `Arc<dyn StoreBackend>`.
#[derive(Clone)]
pub struct SwarmBackendRouter {
    slots: Vec<SwarmBackendSlot>,
    modes: BTreeMap<String, StoreAccessMode>,
    bridge_only: bool,
}

impl SwarmBackendRouter {
    pub fn single(backend: Arc<dyn StoreBackend>, caller: Caller) -> Self {
        Self {
            slots: vec![SwarmBackendSlot {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                backend,
                default_caller: caller,
                primary: true,
            }],
            modes: BTreeMap::new(),
            bridge_only: false,
        }
    }

    #[must_use]
    pub fn with_bridge_only(mut self, bridge_only: bool) -> Self {
        self.bridge_only = bridge_only;
        self
    }

    pub fn from_slots(mut slots: Vec<SwarmBackendSlot>) -> Result<Self, String> {
        if slots.is_empty() {
            return Err("SwarmBackendRouter requires at least one store".into());
        }
        let mut seen = HashSet::with_capacity(slots.len());
        let mut primaries = 0usize;
        for s in &mut slots {
            s.alias = validate_store_identifier("store alias", &s.alias)?;
            if !seen.insert(s.alias.clone()) {
                return Err(format!("duplicate store alias '{}'", s.alias));
            }
            if s.primary {
                primaries += 1;
            }
        }
        if primaries == 0 {
            slots[0].primary = true;
        } else if primaries > 1 {
            return Err("SwarmBackendRouter requires at most one primary store".into());
        }
        Ok(Self { slots, modes: BTreeMap::new(), bridge_only: false })
    }

    pub fn from_single(alias: impl Into<String>, backend: Arc<dyn StoreBackend>, caller: Caller) -> Result<Self, String> {
        Self::from_slots(vec![SwarmBackendSlot {
            alias: alias.into(),
            backend,
            default_caller: caller,
            primary: true,
        }])
    }

    #[must_use]
    pub fn with_modes(mut self, modes: BTreeMap<String, StoreAccessMode>) -> Self {
        self.modes = modes;
        self
    }

    pub fn slots(&self) -> &[SwarmBackendSlot] {
        &self.slots
    }

    pub fn mode_for(&self, alias: &str) -> StoreAccessMode {
        self.modes.get(alias.trim()).copied().unwrap_or(StoreAccessMode::Rw)
    }

    pub fn resolve(&self, alias: Option<&str>) -> Result<&SwarmBackendSlot, String> {
        self.find_slot(alias)
    }

    fn find_slot(&self, alias: Option<&str>) -> Result<&SwarmBackendSlot, String> {
        match alias.map(normalize_store_arg).transpose()? {
            None => self
                .slots
                .iter()
                .find(|s| s.primary)
                .or_else(|| self.slots.first())
                .ok_or_else(|| "no primary store configured".to_string()),
            Some(name) => self
                .slots
                .iter()
                .find(|s| s.alias == name)
                .ok_or_else(|| format!("unknown store '{name}'")),
        }
    }
}

impl TurnStoreResolver for SwarmBackendRouter {
    fn resolve_turn_store(
        &self,
        alias: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Result<ResolvedTurnStore, String> {
        let requested = alias.map(normalize_store_arg).transpose()?;
        if self.bridge_only {
            if let Some(req) = requested {
                if req != DEFAULT_STORE_ALIAS {
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}: unknown store '{req}' on host bridge"
                    ));
                }
            }
        }
        let scope = match trusted {
            Some(t) => turn_store_scope_from_trusted(t)?,
            None => None,
        };
        let target_alias = requested.or_else(|| scope.as_ref().map(|sc| sc.origin_alias.as_str()));
        let slot = self.find_slot(target_alias)?;
        let mode = self.mode_for(&slot.alias);
        check_turn_store_access(&slot.alias, scope.as_ref(), trusted, mode.is_read_only(), access)?;
        Ok(ResolvedTurnStore {
            alias: slot.alias.clone(),
            backend: Arc::clone(&slot.backend),
            default_caller: slot.default_caller.clone(),
            primary: slot.primary,
        })
    }
}

/// Converts any concrete [`TurnStoreResolver`] (including `StoreRouter`, [`SwarmBackendRouter`],
/// and [`SharedTurnStoreResolver`]) into a shared handle.
pub trait IntoTurnStoreResolver {
    fn to_turn_store_resolver(&self) -> Arc<dyn TurnStoreResolver>;
}

impl<T: TurnStoreResolver + Clone + 'static> IntoTurnStoreResolver for T {
    fn to_turn_store_resolver(&self) -> Arc<dyn TurnStoreResolver> {
        Arc::new(self.clone())
    }
}

#[derive(Clone)]
pub struct SharedTurnStoreResolver(pub Arc<dyn TurnStoreResolver>);

impl TurnStoreResolver for SharedTurnStoreResolver {
    fn resolve_turn_store(
        &self,
        alias: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Result<ResolvedTurnStore, String> {
        self.0.resolve_turn_store(alias, trusted, access)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RoutedToolMeta {
    pub name: &'static str,
    pub description: &'static str,
    pub plugin_group: &'static str,
    pub access: StoreAccessKind,
}

async fn execute_swarm_routed<A, T>(
    reg: &Arc<dyn TurnStoreResolver>,
    (name, access): (&str, StoreAccessKind),
    args: A,
    pick_store: fn(&A) -> Option<&str>,
    trusted: Option<&BTreeMap<String, Value>>,
    op: fn(Arc<dyn StoreBackend>, Caller, A) -> Result<T, String>,
) -> Result<Output, String>
where
    A: Send + 'static,
    T: Serialize + Send + 'static,
{
    let sel = pick_store(&args).map(str::to_string);
    let slot = reg
        .resolve_turn_store(sel.as_deref(), trusted, access)
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let caller = match trusted {
        Some(t) => {
            validate_trusted_caller_fields(t, Some(&slot.alias))?;
            caller_for_store_ctx(t, Some(&slot.alias), None, &slot.default_caller)
        }
        None => slot.default_caller.clone(),
    };
    let name_owned = name.to_string();
    let backend = slot.backend;
    let val = tokio::task::spawn_blocking(move || op(backend, caller, args))
        .await
        .map_err(|e| format!("{name_owned} join error: {e}"))?
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    serde_json::to_string(&val).map(Output::text).map_err(|e| e.to_string())
}

pub(crate) fn swarm_tool_routed_with_access<
    A: DeserializeOwned + JsonSchema + Send + 'static,
    T: Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &Arc<dyn TurnStoreResolver>,
    meta: RoutedToolMeta,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Arc<dyn StoreBackend>, Caller, A) -> Result<T, String>,
) {
    let reg = Arc::clone(tools);
    let mut func = Func::tool_typed(meta.name, meta.description, move |args: A, inp: Input| {
        let reg = Arc::clone(&reg);
        let trusted = inp.ctx().map(|c| c.trusted().clone());
        async move {
            execute_swarm_routed(
                &reg,
                (meta.name, meta.access),
                args,
                pick_store,
                trusted.as_deref(),
                op,
            )
            .await
        }
    });
    if let Some(fmeta) = func.meta.as_object_mut() {
        fmeta.insert("plugin".to_string(), json!(meta.plugin_group));
    }
    ctx.tool(func);
}

// ── Pure `StoreBackend` helpers ─────────────────────────────────────────────────────────────────

pub(crate) fn resolve_backend_profile(
    backend: &dyn StoreBackend,
    primary: bool,
    origin_remote: bool,
    raw_target: Option<&str>,
    configured: Option<StoreProfile>,
) -> StoreProfile {
    if let Ok(p) =
        try_resolve_store_profile_backend(backend, primary, origin_remote, raw_target, configured)
    {
        return p;
    }
    if let Some(p) = configured {
        return p;
    }
    let remote =
        origin_remote || raw_target.is_some_and(impromptu_core::state::is_remote_origin_target);
    if !primary || remote {
        StoreProfile::Shared
    } else {
        StoreProfile::Personal
    }
}

pub(crate) fn default_caller_or_agent(
    backend: &dyn StoreBackend,
    host: Option<&dyn SwarmStoreHost>,
) -> Caller {
    backend.explicit_caller().or_else(|| host.and_then(|h| h.explicit_caller(backend))).unwrap_or_else(|| Caller::new("agent"))
}

pub(crate) fn scoped_backend_state_fn(
    backend: Arc<dyn StoreBackend>,
    canonical_principal: &str,
) -> StateFn {
    let actor = canonical_principal.trim().to_string();
    Arc::new(move |key: String| {
        let backend = Arc::clone(&backend);
        let actor = actor.clone();
        Box::pin(async move {
            let nid = format_state_node_id(&actor, &key)?;
            tokio::task::spawn_blocking(move || {
                Ok(backend.node_get(&nid)?.filter(|n| !n.deleted).map(|n| n.body))
            })
            .await
            .map_err(|e| format!("state read join failed: {e}"))?
        })
    })
}

pub(crate) fn scoped_backend_state_put_fn(
    backend: Arc<dyn StoreBackend>,
    canonical_principal: &str,
) -> StatePutFn {
    let actor = canonical_principal.trim().to_string();
    Arc::new(move |patches: BTreeMap<String, Option<Value>>| {
        let backend = Arc::clone(&backend);
        let actor = actor.clone();
        Box::pin(async move {
            if patches.is_empty() {
                return Ok(());
            }
            tokio::task::spawn_blocking(move || {
                let mut ops = Vec::with_capacity(patches.len());
                for (key, value) in patches {
                    let nid = format_state_node_id(&actor, &key)?;
                    match value {
                        Some(body) => ops.push(CommitOp::PutNode {
                            id: Some(nid),
                            tags: vec!["state".to_string()],
                            owner: actor.clone(),
                            body,
                        }),
                        None => {
                            if backend.node_get(&nid)?.is_some_and(|n| !n.deleted) {
                                ops.push(CommitOp::DeleteNode { id: nid, actor: actor.clone() });
                            }
                        }
                    }
                }
                if ops.is_empty() {
                    return Ok(());
                }
                let caller = Caller::raw(actor);
                backend.commit_as(&caller, &[], &ops).map(|_| ()).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| format!("state write join failed: {e}"))?
        })
    })
}

#[derive(Deserialize)]
struct EmitPayload {
    kind: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    payload: Value,
}

pub(crate) fn backend_emit_func(backend: Arc<dyn StoreBackend>, default_caller: Caller) -> Func {
    Func::on("store.emit", std::iter::empty::<&str>(), move |inp, _| {
        let backend = Arc::clone(&backend);
        let def = default_caller.clone();
        async move {
            let target_ev = inp.event;
            let caller = target_ev
                .meta
                .get("caller")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != STORE_PRINCIPAL)
                .map_or_else(|| def.clone(), Caller::new);
            let (kind, target, payload) =
                if let Ok(p) = serde_json::from_value::<EmitPayload>(target_ev.payload.clone()) {
                    let tgt = if p.target.is_empty() { target_ev.kind } else { p.target };
                    (p.kind, tgt, p.payload)
                } else {
                    (target_ev.kind.clone(), target_ev.kind, target_ev.payload)
                };
            let ev = tokio::task::spawn_blocking(move || {
                backend.emit_event(&caller, &kind, &target, Some(payload))
            })
            .await
            .map_err(|e| format!("store.emit join failed: {e}"))??;
            serde_json::to_string(&ev).map(Output::text).map_err(|e| e.to_string())
        }
    })
}

pub(crate) fn backends_share_storage(
    a: &dyn StoreBackend,
    b: &dyn StoreBackend,
    host: Option<&dyn SwarmStoreHost>,
) -> bool {
    if std::ptr::eq(a as *const dyn StoreBackend as *const (), b as *const dyn StoreBackend as *const ()) {
        return true;
    }
    if let Some(h) = host {
        if let Some(same) = h.stores_share_backend(a, b) {
            return same;
        }
    }
    if let (Some(pa), Some(pb)) = (a.path(), b.path()) {
        return pa == pb;
    }
    false
}

// ── Fail-closed `SwarmStoreHost` runtime seam ───────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct WireAttachmentOpenReq<'a> {
    pub alias: &'a str,
    pub target: &'a StoreTarget,
    pub caller: &'a Caller,
    pub primary: bool,
    pub read_only: bool,
    pub ephemeral_inproc_memory: bool,
    pub local_sqlite_ro_path: Option<&'a Path>,
    pub cfg_path: Option<&'a Path>,
    pub store_socket: Option<&'a Path>,
    pub sqlite_socket: Option<&'a Path>,
}

#[derive(Clone)]
pub struct WiredAttachmentSpec {
    pub alias: String,
    pub backend: Arc<dyn StoreBackend>,
    pub default_caller: Caller,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub primary: bool,
    pub mode: StoreAccessMode,
    pub profile: StoreProfile,
    pub client_only: Option<bool>,
    pub store_uid: Option<String>,
    pub remote: bool,
    pub watcher: Option<SwarmWatcherConfig>,
}

pub struct SpawnSwarmWatcherReq {
    pub store: Arc<dyn StoreBackend>,
    pub cfg: SwarmWatcherConfig,
    pub alias: String,
    pub primary: bool,
    pub remote: bool,
    pub profile: StoreProfile,
    pub store_uid: Option<String>,
    pub turn_active: Arc<dyn Fn() -> bool + Send + Sync>,
    pub control_predicate: ControlEventPredicate,
    pub urgent_predicate: UrgentEventPredicate,
    pub queue: EventQueue,
    pub stop: CancellationToken,
}

pub struct InprocChildStoreReq<'a> {
    pub target_store: &'a Arc<dyn StoreBackend>,
    pub secret: [u8; 32],
    pub scope: &'a str,
    pub child_token: &'a str,
    pub canonical_principal: &'a str,
    pub read_only: bool,
    pub configure_swarm: bool,
    pub parent_stop: Option<CancellationToken>,
}

pub struct BindInprocChildStoreReq {
    pub alias: String,
    pub child_store: Arc<dyn StoreBackend>,
    pub child_caller: Caller,
    pub bare_principal: String,
    pub canonical_principal: String,
    pub role: Option<String>,
    pub mode: StoreAccessMode,
    pub primary_target: Option<String>,
    pub primary_path: Option<PathBuf>,
}

#[derive(Clone, Copy)]
pub struct NodeVisibilityReq<'a> {
    pub store: &'a dyn StoreBackend,
    pub alias: &'a str,
    pub caller: &'a str,
    pub multi_user: bool,
    pub is_human: bool,
    pub node: &'a Node,
    pub fallback_authorizer: Option<&'a ReadAuthorizerHandle>,
}

/// Host-injected runtime Store seam (`imp/src/swarm_store_host.rs`) inverting runtime I/O/daemon/
/// watcher/adapter ownership out of `packages/swarm`. Every unavailable default fails closed.
pub trait SwarmStoreHost: Send + Sync {
    fn open_wired_attachment(
        &self,
        req: &WireAttachmentOpenReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: cannot open store '{}': no SwarmStoreHost opener configured",
            req.alias
        ))
    }

    fn ensure_shared_store_daemon(
        &self,
        _cfg_path: Option<&Path>,
        _db_path: &Path,
    ) -> Result<PathBuf, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: shared store daemon spawning requires a host SwarmStoreHost"
        ))
    }

    fn configure_wired_swarm_store(&self, _store: &Arc<dyn StoreBackend>) {}

    fn register_wired_context(
        &self,
        _ctx: &mut Context,
        _attached: Vec<WiredAttachmentSpec>,
    ) -> Result<(Arc<dyn TurnStoreResolver>, String), String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: StoreAdapter wiring requires a host SwarmStoreHost"
        ))
    }

    fn spawn_watcher(&self, req: SpawnSwarmWatcherReq) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            req.stop.cancelled().await;
        })
    }

    fn open_inproc_child_store(
        &self,
        _req: &InprocChildStoreReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: in-process RPC child store requires a host SwarmStoreHost"
        ))
    }

    fn bind_inproc_child_store(
        &self,
        _child_ctx: &mut Context,
        _fresh_tools_ctx: &mut Context,
        _req: BindInprocChildStoreReq,
    ) -> Result<Arc<dyn TurnStoreResolver>, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: in-process child store binding requires a host SwarmStoreHost"
        ))
    }

    fn bind_ephemeral_fork_memory_store(
        &self,
        _fork_ctx: &mut Context,
        _fresh_tools_ctx: &mut Context,
        _alias: &str,
        _caller: &Caller,
        _role: Option<&str>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: ephemeral fork memory store requires a host SwarmStoreHost"
        ))
    }

    fn open_memory_store_for_test(&self) -> Result<Arc<dyn StoreBackend>, String> {
        Err(format!(
            "{PERMISSION_DENIED_PREFIX}: in-memory store requires a host SwarmStoreHost"
        ))
    }

    fn explicit_caller(&self, _store: &dyn StoreBackend) -> Option<Caller> {
        None
    }

    fn rebind_store_caller(
        &self,
        store: &Arc<dyn StoreBackend>,
        _caller: Caller,
    ) -> Arc<dyn StoreBackend> {
        Arc::clone(store)
    }

    fn stores_share_backend(
        &self,
        _a: &dyn StoreBackend,
        _b: &dyn StoreBackend,
    ) -> Option<bool> {
        None
    }

    fn ctx_turn_store_resolver(&self, _ctx: &Context) -> Option<Arc<dyn TurnStoreResolver>> {
        None
    }

    fn ctx_attached_backend(&self, _ctx: &Context) -> Option<AttachedBackend> {
        None
    }

    fn ctx_attached_watch(&self, _ctx: &Context) -> Option<AttachedBackendWatch> {
        None
    }

    fn ctx_attached_hooks(&self, _ctx: &Context) -> Option<Arc<dyn SwarmWatcherHooks>> {
        None
    }

    fn store_read_authorizer(&self, _store: &Arc<dyn StoreBackend>) -> Option<ReadAuthorizerHandle> {
        None
    }

    fn store_commit_auth_resolver(
        &self,
        _store: &dyn StoreBackend,
    ) -> Option<impromptu_core::state::CommitAuthResolver> {
        None
    }

    fn store_is_remote_origin(&self, store: &Arc<dyn StoreBackend>) -> bool {
        impromptu_core::state::is_remote_backend_origin(store.as_ref())
    }

    fn query_visible_events_page(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        query: &EventsPageQuery,
        authorizer: Option<&ReadAuthorizerHandle>,
    ) -> Result<EventsPageResult, String> {
        pure_query_visible_events_page(store, store, caller, authorizer, query)
    }

    fn is_node_visible_for_principal(&self, req: NodeVisibilityReq<'_>) -> Result<bool, String> {
        pure_is_node_visible_for_principal(req.store, req.caller, req.multi_user, req.node, req.fallback_authorizer)
    }

    fn mint_socket_principal_token(
        &self,
        _sock: Option<&Path>,
        _auth_scope: Option<&str>,
        _canonical_principal: &str,
    ) -> Option<String> {
        None
    }

    fn project_router_slots(
        &self,
        _ctx: &Context,
    ) -> Option<Vec<(SwarmBackendSlot, StoreAccessMode)>> {
        None
    }

    fn attach_backend_extension(&self, ctx: &mut Context, att: AttachedBackend) {
        ctx.extensions.insert(att);
    }

    fn store_has_registered_node_kind(
        &self,
        _store: &dyn StoreBackend,
        _kind: &str,
    ) -> Option<bool> {
        None
    }

    fn store_graph_schema_registry(&self, _store: &dyn StoreBackend) -> Option<GraphSchemaRegistry> {
        None
    }
}

pub fn ctx_swarm_store_host(ctx: &Context) -> Option<Arc<dyn SwarmStoreHost>> {
    ctx.extensions.get::<Arc<dyn SwarmStoreHost>>().map(|h| Arc::clone(&*h))
}

pub(crate) fn resolve_ctx_turn_resolver(
    ctx: &Context,
    host: Option<&dyn SwarmStoreHost>,
) -> Option<Arc<dyn TurnStoreResolver>> {
    if let Some(r) = ctx.extensions.get::<Arc<dyn TurnStoreResolver>>() {
        return Some(Arc::clone(&r));
    }
    if let Some(r) = ctx.extensions.get::<SwarmBackendRouter>() {
        return Some(Arc::new((*r).clone()));
    }
    if let Some(h) = host {
        if let Some(r) = h.ctx_turn_store_resolver(ctx) {
            return Some(r);
        }
    } else if let Some(h) = ctx_swarm_store_host(ctx) {
        if let Some(r) = h.ctx_turn_store_resolver(ctx) {
            return Some(r);
        }
    }
    #[cfg(test)]
    if let Some(r) = crate::test_store_host::TestSwarmStoreHost.ctx_turn_store_resolver(ctx) {
        return Some(r);
    }
    None
}

pub(crate) fn ctx_has_turn_resolver(ctx: &Context) -> bool {
    resolve_ctx_turn_resolver(ctx, None).is_some()
}

pub(crate) fn resolve_ctx_attached_backend(
    ctx: &Context,
    host: Option<&dyn SwarmStoreHost>,
) -> Option<AttachedBackend> {
    if let Some(att) = ctx.extensions.get::<AttachedBackend>() {
        return Some((*att).clone());
    }
    if let Some(h) = host {
        if let Some(att) = h.ctx_attached_backend(ctx) {
            return Some(att);
        }
    } else if let Some(h) = ctx_swarm_store_host(ctx) {
        if let Some(att) = h.ctx_attached_backend(ctx) {
            return Some(att);
        }
    }
    #[cfg(test)]
    if let Some(att) = crate::test_store_host::TestSwarmStoreHost.ctx_attached_backend(ctx) {
        return Some(att);
    }
    None
}

/// Structured Swarm domain operation error (`BadRequest` / `NotFound` / `Internal`).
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
