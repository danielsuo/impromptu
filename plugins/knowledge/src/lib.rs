//! Self-contained, Store-backed versioned `Knowledge` store and hybrid fuzzy search engine
//! (`BM25 + Damerau-Levenshtein + character trigrams`) for Impromptu.

pub mod index;
pub mod memory;
pub mod tools;

pub use index::{
    is_node_owner_only, KnowledgeIndex, KnowledgeSearchHit, SearchFilter, SearchResultPage,
    ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT,
    MAX_SNIPPET_CHARS, VISIBILITY_BOARD_TAG, VISIBILITY_OWNER_ONLY_TAG,
};
pub use memory::{
    kb_budget_for_role, ProvenanceMode, StartupMemoryState, DECISIONS_DELTA_CLOSE,
    DECISIONS_DELTA_OPEN, KB_BUDGET_DEFAULT_BYTES, KB_BUDGET_LEAD_BYTES, KB_FENCE_CLOSE,
    KB_FENCE_OPEN, KB_PAGE_TAGS, KB_PROVENANCE_BANNER, MAX_DECISIONS_BUDGET_BYTES,
    MAX_DECISIONS_INJECTED, MAX_DECISION_CHARS_INJECTED, MAX_NOTES_BUDGET_BYTES,
    MAX_NOTES_INJECTED, MAX_NOTE_CHARS_INJECTED, OWNER_APPROVED_PROVENANCE_PREFIX,
    STATE_INJECTED_DECISIONS, STATE_STARTUP_MEMORY,
};
pub use tools::{
    CreateKnowledgeReq, DeleteKnowledgeReq, KnowledgeConfig, KnowledgeEngine, KnowledgeFormat,
    KnowledgeHeader, KnowledgeId, KnowledgeKind, KnowledgeLinks, KnowledgeReadResult,
    KnowledgeRecord, KnowledgeRevisionMeta, KnowledgeScope, ReadKnowledgeReq, SearchKnowledgeReq,
    UpdateKnowledgeReq, DEFAULT_READ_MAX_CHARS, MAX_BODY_BYTES, MAX_READ_MAX_CHARS, MAX_REVISIONS,
    MAX_SUMMARY_CHARS, MAX_TITLE_CHARS,
};

use impromptu_core::{lock_or_recover, Context, Func, Input, Output, Plugin};
use impromptu_core::plugin::{
    find_builtin_plugin_bin,
    CallbackDecl,
    CallbackMode,
    EventParams,
    HelloParams,
    HostContext,
    OnTimeout,
    StateView,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{
    contract_method_spec,
    parse_agent_state,
    EventHandleResult,
    PluginBuilder,
};
use impromptu_core::rpc::{
    MethodSpec,
    RpcError,
    RpcErrorCode,
    RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use impromptu_turn::{
    ContextToolExt,
    ContextTurnExt,
    DoorClass,
    FuncToolExt,
    InputTurnExt,
    JsonSchema,
    OutputTurnExt,
    StatePatch,
};
use impromptu_store::{Caller, RpcStoreOpener, Store, StoreOpener, StoreTarget};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tools::{load_trusted_tenancy, validate_trusted_role};

pub const PLUGIN_NAME: &str = "knowledge";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const KNOWLEDGE_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const KNOWLEDGE_BIN_NAME: &str = "impromptu-knowledge";

pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_COMPACTION_DONE: &str = "compaction.done";
pub const KNOWLEDGE_CONSUMED_EVENTS: &[&str] = &[EVENT_TURN_START, EVENT_COMPACTION_DONE];
pub const CALLBACK_TIMEOUT_TURN_START_MS: u64 = 10_000;
pub const CALLBACK_TIMEOUT_COMPACTION_DONE_MS: u64 = 10_000;

pub const METHOD_KNOWLEDGE_CREATE: &str = "knowledge/create";
pub const METHOD_KNOWLEDGE_UPDATE: &str = "knowledge/update";
pub const METHOD_KNOWLEDGE_READ: &str = "knowledge/read";
pub const METHOD_KNOWLEDGE_SEARCH: &str = "knowledge/search";
pub const METHOD_KNOWLEDGE_DELETE: &str = "knowledge/delete";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeleteKnowledgeResp {
    pub ok: bool,
    pub id: String,
}

#[derive(Debug, Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    target: Option<StoreTarget>,
    store_alias: Option<String>,
    cfg_path: Option<PathBuf>,
    host_author: Option<String>,
    host_role: Option<String>,
    config: KnowledgeConfig,
    caller: Caller,
}

fn parse_store_alias(raw_target: Option<&str>) -> Option<String> {
    let t = raw_target?.trim();
    if t.is_empty()
        || t.contains('/')
        || t.contains('\\')
        || t.contains(':')
        || t.ends_with(".db")
        || t.ends_with(".sqlite")
        || t.eq_ignore_ascii_case("memory")
    {
        return None;
    }
    Some(t.to_string())
}

fn apply_host_fallbacks(
    mut cfg: KnowledgeConfig,
    host_author: Option<&str>,
    host_role: Option<&str>,
    cfg_path: Option<&Path>,
    store_alias: Option<&str>,
) -> Result<KnowledgeConfig, String> {
    if cfg.default_author.is_none() {
        cfg.default_author = host_author.map(str::to_string);
    }
    if let Some(role) = host_role {
        cfg.role = Some(role.to_string());
    }
    if cfg.provenance_mode.is_none() || cfg.owners.is_empty() {
        if let Some(path) = cfg_path {
            if let Some((mode, tenancy_owners)) = load_trusted_tenancy(path, store_alias)? {
                if cfg.provenance_mode.is_none() {
                    cfg.provenance_mode = Some(mode);
                }
                if cfg.owners.is_empty() {
                    cfg.owners = tenancy_owners;
                }
            }
        }
    }
    cfg.validated()
}

#[derive(Clone, Default)]
struct EngineSlot {
    inner: Arc<Mutex<(Option<Arc<KnowledgeEngine>>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
}

impl EngineSlot {
    fn with_engine(engine: Arc<KnowledgeEngine>, config: KnowledgeConfig) -> Self {
        let caller = engine.caller().clone();
        let host_author = config.default_author.clone();
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
                PendingStoreSpec {
                    preconfigured: true,
                    target: None,
                    store_alias: None,
                    cfg_path: None,
                    host_author,
                    host_role: None,
                    config,
                    caller,
                },
            ))),
            store_socket: None,
        }
    }

    fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    fn apply_preconfigured_host(&self, host: &HostContext) -> Result<(), String> {
        let host_role = host
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_trusted_role)
            .transpose()?;
        let store_alias = parse_store_alias(host.store_target.as_deref());
        let cfg_path = host.config_path.clone();
        let mut g = lock_or_recover(&self.inner);
        let base_cfg = g.1.config.clone().validated()?;
        let host_author = g.1.host_author.clone();
        let merged = apply_host_fallbacks(
            base_cfg,
            host_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )?;
        g.1.host_role = host_role;
        g.1.cfg_path = cfg_path;
        g.1.store_alias = store_alias;
        if merged != g.1.config {
            g.1.config = merged.clone();
            let caller = g.1.caller.clone();
            if let Some(ref eng) = g.0 {
                let store = Arc::new(eng.store().clone());
                g.0 = Some(Arc::new(KnowledgeEngine::with_caller(store, merged, caller)));
            }
        }
        Ok(())
    }

    fn configure_from_hello(&self, params: &HelloParams) -> Result<(), String> {
        let raw_cfg = params.group_config(PLUGIN_NAME).unwrap_or(&params.config);
        let base_cfg = KnowledgeConfig::from_plugin_value(raw_cfg)?;
        let principal_raw = params
            .host
            .principal
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_PRINCIPAL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                let id = params.agent_id.trim();
                (!id.is_empty()).then(|| id.to_string())
            });
        let caller = match principal_raw.as_deref() {
            Some(raw) => Caller::from_external(raw)?,
            None => Caller::default(),
        };
        let host_author = principal_raw.or_else(|| Some(caller.principal.clone()));
        let host_role = params
            .host
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_trusted_role)
            .transpose()?;

        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_STORE_TARGET")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                std::env::var("IMP_STORE_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let store_alias = parse_store_alias(raw_target.as_deref());
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let cfg_path = params.host.config_path.clone().or_else(|| {
            std::env::var_os("IMP_CONFIG_PATH")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
        let cfg = apply_host_fallbacks(
            base_cfg,
            host_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )?;

        let mut g = lock_or_recover(&self.inner);
        g.0 = None;
        g.1 = PendingStoreSpec {
            preconfigured: false,
            target,
            store_alias,
            cfg_path,
            host_author,
            host_role,
            config: cfg,
            caller,
        };
        Ok(())
    }

    fn reload_config(&self, raw: &Value) -> Result<(), String> {
        let next_cfg = KnowledgeConfig::from_plugin_value(raw)?;
        let mut g = lock_or_recover(&self.inner);
        if raw.is_null() && g.1.preconfigured {
            return Ok(());
        }
        let fallback_author = g
            .1
            .host_author
            .clone()
            .or_else(|| g.1.config.default_author.clone());
        let host_role = g.1.host_role.clone();
        let cfg_path = g.1.cfg_path.clone();
        let store_alias = g.1.store_alias.clone();
        let merged = apply_host_fallbacks(
            next_cfg,
            fallback_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )?;
        g.1.config = merged.clone();
        let caller = g.1.caller.clone();
        if let Some(ref eng) = g.0 {
            let store = Arc::new(eng.store().clone());
            g.0 = Some(Arc::new(KnowledgeEngine::with_caller(store, merged, caller)));
        }
        Ok(())
    }

    fn try_get_or_open(&self) -> Result<Option<Arc<KnowledgeEngine>>, String> {
        let spec = {
            let g = lock_or_recover(&self.inner);
            if let Some(ref eng) = g.0 {
                return Ok(Some(Arc::clone(eng)));
            }
            if g.1.target.is_none() {
                return Ok(None);
            }
            g.1.clone()
        };

        let Some(ref target) = spec.target else {
            return Ok(None);
        };
        let opener = RpcStoreOpener::from_config_path(spec.cfg_path.as_deref())?
            .with_optional_store_socket(self.store_socket.as_deref());
        let store = opener
            .open(target)
            .map_err(|e| format!("knowledge store open: {e}"))?;
        let eng = Arc::new(KnowledgeEngine::with_caller(
            Arc::new(store),
            spec.config,
            spec.caller,
        ));

        let mut g = lock_or_recover(&self.inner);
        if let Some(ref existing) = g.0 {
            return Ok(Some(Arc::clone(existing)));
        }
        g.0 = Some(Arc::clone(&eng));
        Ok(Some(eng))
    }

    fn require_engine(&self) -> Result<Arc<KnowledgeEngine>, String> {
        self.try_get_or_open()?
            .ok_or_else(|| "knowledge store not configured (missing store_target)".to_string())
    }
}

/// Self-contained `Knowledge` plugin supporting both `inproc` (`impl Plugin`) and `oop`
/// (`core::rpc` NDJSON stdio server via [`plugin_builder`] / [`run_stdio_plugin`]).
#[derive(Clone)]
pub struct Knowledge {
    engine: Arc<KnowledgeEngine>,
    config: KnowledgeConfig,
}

impl Knowledge {
    pub fn new(store: Arc<Store>, config: KnowledgeConfig) -> Self {
        let engine = Arc::new(KnowledgeEngine::new(store, config.clone()));
        Self { engine, config }
    }

    pub fn with_caller(store: Arc<Store>, config: KnowledgeConfig, caller: Caller) -> Self {
        let engine = Arc::new(KnowledgeEngine::with_caller(store, config.clone(), caller));
        Self { engine, config }
    }

    pub fn engine(&self) -> &Arc<KnowledgeEngine> {
        &self.engine
    }

    pub fn plugin_builder(&self) -> PluginBuilder {
        build_plugin_from_slot(
            EngineSlot::with_engine(Arc::clone(&self.engine), self.config.clone()),
        )
    }
}

impl Plugin for Knowledge {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        impromptu_turn::install_host_hooks(ctx);
        let trusted = ctx.trusted();
        let host = HostContext {
            config_path: trusted
                .get("config_path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
            role: trusted
                .get("role")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            store_target: trusted
                .get("store_target")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            ..HostContext::default()
        };
        let slot = EngineSlot::with_engine(Arc::clone(&self.engine), self.config.clone());
        slot.apply_preconfigured_host(&host)?;
        let eng = slot.require_engine()?;
        for tool in KnowledgeEngine::tools(Arc::clone(&eng)) {
            ctx.tool(tool);
        }
        let eng_ts = Arc::clone(&eng);
        ctx.func(Func::on(PLUGIN_NAME, [EVENT_TURN_START], move |inp: Input, _state| {
            let eng = Arc::clone(&eng_ts);
            async move {
                let patch = eng.turn_start_memory_patch(&inp.turn_state())?;
                Ok(if is_empty_patch(&patch) {
                    Output::default()
                } else {
                    Output::default().with_patch(patch)
                })
            }
        }));
        ctx.func(Func::on(
            PLUGIN_NAME,
            [EVENT_COMPACTION_DONE],
            move |inp: Input, _state| {
                let eng = Arc::clone(&eng);
                async move {
                    let patch = eng.compaction_done_patch(&inp.event.payload)?;
                    Ok(if is_empty_patch(&patch) {
                        Output::default()
                    } else {
                        Output::default().with_patch(patch)
                    })
                }
            },
        ));
        Ok(())
    }
}

/// Builds the standalone `impromptu-knowledge` [`PluginBuilder`] used by `run_stdio_plugin`
/// (`Store` opened lazily from `HelloParams.host.store_target` / `IMP_STORE_TARGET`).
pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(EngineSlot::default())
}

fn build_plugin_from_slot(slot: EngineSlot) -> PluginBuilder {
    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_ev = slot.clone();
    let slot_create_tool = slot.clone();
    let slot_update_tool = slot.clone();
    let slot_read_tool = slot.clone();
    let slot_search_tool = slot.clone();
    let slot_rpc_create = slot.clone();
    let slot_rpc_update = slot.clone();
    let slot_rpc_read = slot.clone();
    let slot_rpc_search = slot.clone();
    let slot_rpc_delete = slot.clone();

    let enabled_slot = Arc::new(Mutex::new(true));
    let enabled_hello = Arc::clone(&enabled_slot);
    let enabled_reload = Arc::clone(&enabled_slot);
    let enabled_ev = Arc::clone(&enabled_slot);

    let turn_start_cb = CallbackDecl {
        pattern: EVENT_TURN_START.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Own,
        include_state: true,
        timeout_ms: Some(CALLBACK_TIMEOUT_TURN_START_MS),
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let compaction_done_cb = CallbackDecl {
        pattern: EVENT_COMPACTION_DONE.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Own,
        include_state: true,
        timeout_ms: Some(CALLBACK_TIMEOUT_COMPACTION_DONE_MS),
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };

    let t_create = Func::tool_typed_with_door(
        "knowledge_create",
        "Create a versioned Knowledge artifact (doc, report, plot, dataset, snapshot, decision, runbook, note, or artifact) in Store.",
        DoorClass::TwoWay,
        move |req: CreateKnowledgeReq, _inp: Input| {
            let slot = slot_create_tool.clone();
            async move {
                let eng = slot.require_engine()?;
                let rec = eng.create(req)?;
                Ok(Output {
                    value: serde_json::to_value(&rec).map_err(|e| format!("encode record: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let t_update = Func::tool_typed_with_door(
        "knowledge_update",
        "Update an existing Knowledge item (`kn-NNNNNN` or `aux://kn-NNNNNN`) with a new revision (retains last 20) and optional CAS `expected_version`.",
        DoorClass::TwoWay,
        move |req: UpdateKnowledgeReq, _inp: Input| {
            let slot = slot_update_tool.clone();
            async move {
                let eng = slot.require_engine()?;
                let rec = eng.update(req)?;
                Ok(Output {
                    value: serde_json::to_value(&rec).map_err(|e| format!("encode record: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let t_read = Func::tool_typed_with_door(
        "knowledge_read",
        "Read a Knowledge item (`kn-NNNNNN` or `aux://kn-NNNNNN`) by ID and optional revision with char-offset pagination.",
        DoorClass::Read,
        move |req: ReadKnowledgeReq, _inp: Input| {
            let slot = slot_read_tool.clone();
            async move {
                let eng = slot.require_engine()?;
                let res = eng.read(req)?;
                Ok(Output {
                    value: serde_json::to_value(&res).map_err(|e| format!("encode read: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let t_search = Func::tool_typed_with_door(
        "knowledge_search",
        "Search and filter Knowledge items using hybrid BM25 + Damerau-Levenshtein + character-trigram ranking with highlighted <=160-char snippets.",
        DoorClass::Read,
        move |req: SearchKnowledgeReq, _inp: Input| {
            let slot = slot_search_tool.clone();
            async move {
                let eng = slot.require_engine()?;
                let page = eng.search(req)?;
                Ok(Output {
                    value: serde_json::to_value(&page).map_err(|e| format!("encode search: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<KnowledgeConfig>()
        .callbacks([turn_start_cb, compaction_done_cb])
        .tool_funcs([t_create, t_update, t_read, t_search])
        .on_hello(move |params, reply, _| {
            let enabled = params
                .group_configs
                .get(PLUGIN_NAME)
                .is_none_or(|g| g.enabled);
            *lock_or_recover(&enabled_hello) = enabled;
            if !enabled {
                reply.events.clear();
            }
            if slot_hello.is_preconfigured() {
                slot_hello
                    .apply_preconfigured_host(&params.host)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            } else {
                slot_hello
                    .configure_from_hello(&params)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            Ok(())
        })
        .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            let enabled_reload = Arc::clone(&enabled_reload);
            async move {
                let raw_cfg = params.group_config(PLUGIN_NAME).unwrap_or(&params.config);
                slot_reload
                    .reload_config(raw_cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let mut active_groups = Vec::new();
                let mut g = lock_or_recover(&enabled_reload);
                if let Some(entry) = params.group_configs.get(PLUGIN_NAME) {
                    *g = entry.enabled;
                }
                if *g {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                Ok(impromptu_core::plugin::ConfigReloadResult {
                    ok: true,
                    active_groups,
                    ..Default::default()
                })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let slot_ev = slot_ev.clone();
            let enabled_ev = Arc::clone(&enabled_ev);
            async move {
                if !*lock_or_recover(&enabled_ev)
                    || !matches!(ev.kind.as_str(), EVENT_TURN_START | EVENT_COMPACTION_DONE)
                {
                    return Ok(EventHandleResult::default());
                }
                let eng = match slot_ev.try_get_or_open() {
                    Ok(Some(e)) => e,
                    Ok(None) => return Ok(EventHandleResult::default()),
                    Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
                };
                let state = parse_agent_state(PLUGIN_NAME, &ev.kind, ev.state)?;
                let patch = match ev.kind.as_str() {
                    EVENT_TURN_START => eng.turn_start_memory_patch(&state),
                    EVENT_COMPACTION_DONE => eng.compaction_done_patch(&ev.payload),
                    _ => Ok(StatePatch::default()),
                }
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                Ok(EventHandleResult {
                    patch: (!is_empty_patch(&patch)).then_some(patch),
                    ..Default::default()
                })
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_CREATE, move |req: CreateKnowledgeReq| {
            let slot = slot_rpc_create.clone();
            async move {
                let eng = slot
                    .require_engine()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.create(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_UPDATE, move |req: UpdateKnowledgeReq| {
            let slot = slot_rpc_update.clone();
            async move {
                let eng = slot
                    .require_engine()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.update(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_READ, move |req: ReadKnowledgeReq| {
            let slot = slot_rpc_read.clone();
            async move {
                let eng = slot
                    .require_engine()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.read(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_SEARCH, move |req: SearchKnowledgeReq| {
            let slot = slot_rpc_search.clone();
            async move {
                let eng = slot
                    .require_engine()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.search(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_DELETE, move |req: DeleteKnowledgeReq| {
            let slot = slot_rpc_delete.clone();
            async move {
                let eng = slot
                    .require_engine()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let id = KnowledgeId::parse(&req.id)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
                    .as_str()
                    .to_string();
                eng.delete(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                Ok(DeleteKnowledgeResp { ok: true, id })
            }
        })
}

fn is_empty_patch(p: &StatePatch) -> bool {
    p.append_system.is_none()
        && p.prepend_system.is_none()
        && p.allow_tools.is_none()
        && p.deny_tools.is_none()
        && p.tainted.is_none()
        && p.replace_messages.is_none()
        && p.append_messages.is_empty()
        && p.plugin_state_patch.is_empty()
}

pub fn knowledge_plugin_methods() -> Vec<MethodSpec> {
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| contract_method_spec(m).unwrap_or_else(|| panic!("missing contract method spec: {m}")))
    .collect();
    specs.extend([
        MethodSpec::rpc::<CreateKnowledgeReq, KnowledgeRecord>(METHOD_KNOWLEDGE_CREATE),
        MethodSpec::rpc::<UpdateKnowledgeReq, KnowledgeRecord>(METHOD_KNOWLEDGE_UPDATE),
        MethodSpec::rpc::<ReadKnowledgeReq, KnowledgeReadResult>(METHOD_KNOWLEDGE_READ),
        MethodSpec::rpc::<SearchKnowledgeReq, SearchResultPage>(METHOD_KNOWLEDGE_SEARCH),
        MethodSpec::rpc::<DeleteKnowledgeReq, DeleteKnowledgeResp>(METHOD_KNOWLEDGE_DELETE),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn knowledge_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

pub fn methods() -> Vec<MethodSpec> {
    let mut out = knowledge_plugin_methods();
    for spec in knowledge_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}

pub fn find_knowledge_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_KNOWLEDGE_BIN",
        Some("CARGO_BIN_EXE_impromptu-knowledge"),
        KNOWLEDGE_BIN_NAME,
    )
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let store_socket = env
        .get(impromptu_store::STORE_SOCKET_ENV)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let slot = EngineSlot { store_socket, ..Default::default() };
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}
