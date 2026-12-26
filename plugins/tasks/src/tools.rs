//! `TasksTools` (`tasks` agent capability) and OOP `impromptu-tasks` JSON-RPC plugin server
//! (`specs/tasks.md`, `plugins/tasks/plugin.toml`).

use crate::config::{
    resolve_group_flags, TaskFreshnessConfig, TasksConfig, TasksGroupFlags,
};
use crate::dag::TaskDag;
use crate::engine::{now_unix_ms, TaskEngine, TaskFreshness};
use crate::migrate::TaskMigrator;
use crate::organize::{TaskOrganizeApplier, TaskOrganizePlanner};
use crate::pulse::{collect_tasks_for_pulse, proposal_pulse_signal};
use crate::review::TaskReviewReq;
use crate::types::{
    TaskCreateReq, TaskDecideReq, TaskGetReq, TaskLinkReq, TaskListReq, TaskMigrateReq,
    TaskMigrateResp, TaskOrganizeReq, TaskReadinessReq, TaskUpdateReq, EVENT_CRON_TICK,
    EVENT_PULSE_COLLECTED, EVENT_PULSE_SIGNAL, EVENT_TASK_GROUPED, EVENT_TASK_PROPOSAL_CREATED,
    METHOD_TASKS_MIGRATE, PULSE_COLLECT_TASKS, TASKS_BIN_NAME, TASK_DAG_NAME, TASK_FRESHNESS_NAME,
    TASK_ORGANIZE_NAME, TASK_PULSE_NAME, PLUGIN_NAME, PLUGIN_VERSION,
};
use impromptu_core::plugin::{
    find_builtin_plugin_bin, CallbackDecl, CallbackDelivery, CallbackMode, ConfigReloadParams,
    ConfigReloadResult, EmitMsg, EventParams, HelloParams, OnTimeout, PluginPeerSlot, StateView,
    ToolDecl, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_core::{lock_or_recover, BoxFut, Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{
    resolve_configured_store_target, Caller, RpcStoreOpener, Store, StoreConfig, StoreOpener,
    StoreTarget, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_turn::plugin::{
    contract_method_spec, tool_decl_from_func, EventHandleResult, PluginBuilder,
};
use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
    config: TasksConfig,
    caller: Caller,
}

fn non_store_principal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("store")).then(|| trimmed.to_string())
}

fn resolve_hello_caller(
    params: &HelloParams,
    env_principal: Option<&str>,
) -> Result<Caller, String> {
    let principal_raw = params
        .host
        .principal
        .as_deref()
        .and_then(non_store_principal)
        .or_else(|| env_principal.and_then(non_store_principal))
        .or_else(|| non_store_principal(&params.agent_id));
    match principal_raw.as_deref() {
        Some(raw) => Caller::from_external(raw),
        None => Caller::agent(PLUGIN_NAME),
    }
}

#[derive(Clone, Default)]
pub struct TaskStoreSlot {
    inner: Arc<Mutex<(Option<Arc<TaskEngine>>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl TaskStoreSlot {
    pub fn with_store(store: Arc<Store>, caller: Caller, config: TasksConfig) -> Self {
        let eng = Arc::new(TaskEngine::new(store));
        Self {
            inner: Arc::new(Mutex::new((
                Some(eng),
                PendingStoreSpec {
                    preconfigured: true,
                    target: None,
                    cfg_path: None,
                    config,
                    caller,
                },
            ))),
            store_socket: None,
            env: BTreeMap::new(),
        }
    }

    pub fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(impromptu_store::STORE_SOCKET_ENV)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self {
            inner: Arc::new(Mutex::new((None, PendingStoreSpec::default()))),
            store_socket,
            env: env.clone(),
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        self.env
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var(key)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
    }

    pub fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    pub fn override_roles(&self) -> Vec<String> {
        lock_or_recover(&self.inner).1.config.override_roles.clone()
    }

    pub fn configure_from_hello(
        &self,
        params: &HelloParams,
        tasks_enabled: bool,
    ) -> Result<(), String> {
        let cfg = if tasks_enabled {
            let raw_cfg = params
                .group_configs
                .get(PLUGIN_NAME)
                .map(|g| &g.config)
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
                .unwrap_or(&params.config);
            TasksConfig::from_value(raw_cfg)?
        } else {
            TasksConfig::default()
        };
        let env_principal = self.env_var("IMP_PRINCIPAL");
        let caller = resolve_hello_caller(params, env_principal.as_deref())?;
        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let mut g = lock_or_recover(&self.inner);
        g.1.target = target;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        Ok(())
    }

    pub fn reload_config(
        &self,
        config: &Value,
        group_cfg: Option<&Value>,
        tasks_enabled: bool,
    ) -> Result<(), String> {
        if !tasks_enabled {
            return Ok(());
        }
        let raw = group_cfg
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(config);
        let next_cfg = TasksConfig::from_value(raw)?;
        let mut g = lock_or_recover(&self.inner);
        g.1.config = next_cfg;
        Ok(())
    }

    pub fn current_config_and_caller(&self) -> (TasksConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        (g.1.config.clone(), g.1.caller.clone())
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<TaskEngine>>, String> {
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
            .map_err(|e| format!("tasks store open: {e}"))?;
        let eng = Arc::new(TaskEngine::new(Arc::new(store)));
        let mut g = lock_or_recover(&self.inner);
        if let Some(ref existing) = g.0 {
            return Ok(Some(Arc::clone(existing)));
        }
        g.0 = Some(Arc::clone(&eng));
        Ok(Some(eng))
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<TaskEngine>, String> {
        let (preconfigured, cfg_path, cfg_store_id) = {
            let g = lock_or_recover(&self.inner);
            (
                g.1.preconfigured,
                g.1.cfg_path.clone(),
                g.1.config.store_id.clone(),
            )
        };
        let explicit_req = requested_store.map(str::trim).filter(|s| !s.is_empty());
        let effective = explicit_req.or_else(|| {
            cfg_store_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        if let Some(raw) = effective {
            if explicit_req.is_none() && preconfigured && cfg_path.is_none() {
                return self.try_get_or_open()?.ok_or_else(|| {
                    "tasks plugin requires a Store target (IMP_STORE_TARGET / host.store_target)"
                        .to_string()
                });
            }
            let target = resolve_store_target(raw, cfg_path.as_deref())?;
            let opener = RpcStoreOpener::from_config_path(cfg_path.as_deref())?
                .with_optional_store_socket(self.store_socket.as_deref());
            let store = opener
                .open(&target)
                .map_err(|e| format!("tasks store open '{raw}': {e}"))?;
            return Ok(Arc::new(TaskEngine::new(Arc::new(store))));
        }
        self.try_get_or_open()?
            .ok_or_else(|| "tasks plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into())
    }
}

fn is_direct_store_target_syntax(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("memory")
        || raw.contains("://")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.ends_with(".db")
        || raw.ends_with(".sqlite")
}

fn resolve_store_target(
    raw: &str,
    cfg_path: Option<&std::path::Path>,
) -> Result<StoreTarget, String> {
    if let Some(cp) = cfg_path.filter(|p| p.exists()) {
        let loaded = StoreConfig::load_from_path(Some(cp))?;
        let atts = loaded.effective_attachments()?;
        if let Some(att) = atts.iter().find(|a| a.alias.eq_ignore_ascii_case(raw)) {
            let resolved = resolve_configured_store_target(att.path.as_deref(), Some(cp))?;
            return StoreTarget::parse(&resolved);
        }
    }
    if is_direct_store_target_syntax(raw) {
        let resolved = resolve_configured_store_target(Some(raw), cfg_path)?;
        return StoreTarget::parse(&resolved);
    }
    Err(format!(
        "unknown store alias '{raw}': configure [stores.{raw}] in config.toml"
    ))
}

pub fn build_task_tools(slot: &TaskStoreSlot) -> Vec<Func> {
    let s_create = slot.clone();
    let t_create = Func::tool_typed_with_door(
        "task_create",
        "Create a task node with optional parent_id (subtask_of), depends_on prerequisites, and derived_from origin message provenance.",
        DoorClass::TwoWay,
        move |req: TaskCreateReq, _inp: Input| {
            let slot = s_create.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (_cfg, caller) = slot.current_config_and_caller();
                let resp = eng.create(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_update = slot.clone();
    let t_update = Func::tool_typed_with_door(
        "task_update",
        "CAS-guarded update of a task node (claim_if_unassigned, quiet active_form/steps updates, add_origins/remove_origins, vendor-neutral pending_change/submitted_change).",
        DoorClass::TwoWay,
        move |req: TaskUpdateReq, _inp: Input| {
            let slot = s_update.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (cfg, caller) = slot.current_config_and_caller();
                let resp = eng.update(&caller, &cfg, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_get = slot.clone();
    let t_get = Func::tool_typed_with_door(
        "task_get",
        "Fetch a single task with rollup, children, readiness, derived_from provenance, and optional timeline.",
        DoorClass::Read,
        move |req: TaskGetReq, _inp: Input| {
            let slot = s_get.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let resp = eng.get(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_list = slot.clone();
    let t_list = Func::tool_typed_with_door(
        "task_list",
        "List tasks for attention or global views using NodeTagEntries pagination and configurable badge evaluation.",
        DoorClass::Read,
        move |req: TaskListReq, _inp: Input| {
            let slot = s_list.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let resp = eng.list(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_link = slot.clone();
    let t_link = Func::tool_typed_with_door(
        "task_link",
        "Atomically CAS-reparent/ungroup a task (with sticky parent_lock) or update depends_on, derived_from, and relates_to edges.",
        DoorClass::TwoWay,
        move |req: TaskLinkReq, _inp: Input| {
            let slot = s_link.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (_cfg, caller) = slot.current_config_and_caller();
                let resp = eng.link(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_decide = slot.clone();
    let t_decide = Func::tool_typed_with_door(
        "task_decide",
        "Open or resolve a blocking decision on a task, syncing discussion_thread_id and decision_history.",
        DoorClass::TwoWay,
        move |req: TaskDecideReq, _inp: Input| {
            let slot = s_decide.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (_cfg, caller) = slot.current_config_and_caller();
                let resp = eng.decide(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_organize = slot.clone();
    let t_organize = Func::tool_typed_with_door(
        "task_organize",
        "Run hybrid bottom-up clustering (with dry_run) or accept/dismiss a pending task_proposal.",
        DoorClass::TwoWay,
        move |req: TaskOrganizeReq, _inp: Input| {
            let slot = s_organize.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (cfg, caller) = slot.current_config_and_caller();
                let resp = TaskOrganizeApplier::handle_tool(&eng.store, &caller, &cfg.organize, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_readiness = slot.clone();
    let t_readiness = Func::tool_typed_with_door(
        "task_readiness",
        "Compute own and inherited ancestor depends_on readiness plus transitive unblocks_count for a task.",
        DoorClass::Read,
        move |req: TaskReadinessReq, _inp: Input| {
            let slot = s_readiness.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let resp = eng.readiness(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_migrate = slot.clone();
    let t_migrate = Func::tool_typed_with_door(
        "task_migrate",
        "Idempotently migrate legacy task/goal nodes, auto-wrappers, step_of/blocks edges, and container rollups to canonical tasks.",
        DoorClass::TwoWay,
        move |req: TaskMigrateReq, _inp: Input| {
            let slot = s_migrate.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (_cfg, caller) = slot.current_config_and_caller();
                let resp = TaskMigrator::migrate(&eng.store, &caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    let s_review = slot.clone();
    let t_review = Func::tool_typed_with_door(
        "task_review",
        "Atomically record a typed review node and approves/requests_changes edge on a task (enforcing self-approval veto, prior opposite-verdict retraction, and quorum promotion).",
        DoorClass::TwoWay,
        move |req: TaskReviewReq, _inp: Input| {
            let slot = s_review.clone();
            async move {
                let eng = slot.engine_for_store(req.store.as_deref())?;
                let (_cfg, caller) = slot.current_config_and_caller();
                let resp = eng.review(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            }
        },
    );

    vec![
        t_create,
        t_update,
        t_get,
        t_list,
        t_review,
        t_link,
        t_decide,
        t_organize,
        t_readiness,
        t_migrate,
    ]
}

fn is_legacy_overlap_crud_tool(name: &str) -> bool {
    matches!(name, "task_create" | "task_update" | "task_get" | "task_list" | "task_review")
}

/// Canonical `Tasks` `Plugin` registering `task_*` tools (gating `task_create`/`task_update`/
/// `task_get`/`task_list` via `config.expose_task_crud` to avoid overlap with legacy
/// `plugins/swarm` / board tools until M3 cutover).
#[derive(Clone)]
pub struct Tasks {
    pub config: TasksConfig,
    pub slot: TaskStoreSlot,
    pub pulse_enabled: bool,
}

pub type TasksTools = Tasks;

impl Tasks {
    pub fn with_store(store: Arc<Store>, caller: Caller, config: TasksConfig) -> Self {
        Self {
            slot: TaskStoreSlot::with_store(store, caller, config.clone()),
            config,
            pulse_enabled: false,
        }
    }

    pub fn with_pulse(mut self, enabled: bool) -> Self {
        self.pulse_enabled = enabled;
        self
    }
}

fn build_pulse_collect_func(slot: &TaskStoreSlot) -> Func {
    let slot = slot.clone();
    Func::on(PULSE_COLLECT_TASKS, [PULSE_COLLECT_TASKS], move |inp: Input, _| {
        let slot = slot.clone();
        async move {
            let store_hint = inp
                .event
                .payload
                .pointer("/config/store")
                .and_then(Value::as_str);
            let eng = slot.engine_for_store(store_hint)?;
            let val = collect_tasks_for_pulse(&eng.store, &inp.event.payload, now_unix_ms())?;
            Ok(Output {
                value: val,
                ..Output::default()
            })
        }
    })
    .with_door(DoorClass::Read)
    .with_meta_field("plugin", json!(PLUGIN_NAME))
}

impl Plugin for Tasks {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        for tool in build_task_tools(&self.slot) {
            if !self.config.expose_task_crud && is_legacy_overlap_crud_tool(&tool.name) {
                continue;
            }
            ctx.tool(tool);
        }
        if self.pulse_enabled {
            ctx.func(build_pulse_collect_func(&self.slot));
        }
        Ok(())
    }
}

fn to_emit_msgs(events: Vec<Event>) -> Vec<EmitMsg> {
    events
        .into_iter()
        .map(|em| {
            let targets = em
                .meta
                .get("targets")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            EmitMsg {
                kind: em.kind,
                payload: em.payload,
                parts: Vec::new(),
                priority: em.priority,
                targets,
            }
        })
        .collect()
}

fn state_fn_from_peer(peer: PluginPeerSlot) -> StateFn {
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let peer = peer.clone();
        Box::pin(async move { peer.state_get(&key).await.map_err(|e| e.to_string()) })
    })
}

fn parse_freshness_cfg(
    _params_cfg: &Value,
    group_configs: &BTreeMap<String, Value>,
) -> Result<TaskFreshnessConfig, String> {
    if let Some(v) = group_configs.get(TASK_FRESHNESS_NAME).filter(|v| !v.is_null()) {
        TaskFreshnessConfig::from_value(v)
    } else {
        Ok(TaskFreshnessConfig::default())
    }
}

fn filter_callbacks(all: &[CallbackDecl], flags: &TasksGroupFlags) -> Vec<CallbackDecl> {
    let need_cron = flags.organize_enabled || flags.freshness_enabled;
    all.iter()
        .filter(|cb| match cb.pattern.as_str() {
            EVENT_STORE_COMMIT_BEFORE | EVENT_STORE_COMMIT_AFTER => flags.dag_enabled,
            EVENT_CRON_TICK => need_cron,
            PULSE_COLLECT_TASKS => flags.tasks_enabled && flags.pulse_enabled,
            _ => true,
        })
        .cloned()
        .collect()
}

pub fn build_plugin_from_slot(slot: TaskStoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::default();
    let flags_state = Arc::new(Mutex::new(TasksGroupFlags::default()));
    let freshness_state = Arc::new(RwLock::new(TaskFreshness::new(
        TaskFreshnessConfig::default(),
        None,
    )));

    let before_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_BEFORE.to_string(),
        mode: CallbackMode::Blocking,
        priority: 10,
        on_timeout: OnTimeout::FailClosed,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    };
    let after_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_AFTER.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        non_lossy: true,
        delivery: CallbackDelivery::Reliable,
        ..CallbackDecl::default()
    };
    let cron_cb = CallbackDecl {
        pattern: EVENT_CRON_TICK.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let pulse_cb = CallbackDecl {
        pattern: PULSE_COLLECT_TASKS.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::None,
        include_state: false,
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let all_cbs = vec![before_cb, after_cb, cron_cb, pulse_cb];

    let tool_funcs = build_task_tools(&slot);
    let reload_tools: Vec<ToolDecl> = tool_funcs
        .iter()
        .map(|f| tool_decl_from_func(f, None))
        .collect();

    let slot_hello = slot.clone();
    let flags_hello = Arc::clone(&flags_state);
    let fresh_hello = Arc::clone(&freshness_state);
    let cbs_hello = all_cbs.clone();

    let slot_reload = slot.clone();
    let flags_reload = Arc::clone(&flags_state);
    let fresh_reload = Arc::clone(&freshness_state);
    let cbs_reload = all_cbs.clone();

    let slot_ev = slot.clone();
    let slot_rpc_migrate = slot.clone();
    let flags_ev = Arc::clone(&flags_state);
    let fresh_ev = Arc::clone(&freshness_state);
    let peer_ev = peer_slot.clone();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<TasksConfig>()
        .callbacks(all_cbs)
        .tool_funcs(tool_funcs)
        .rpc_method(METHOD_TASKS_MIGRATE, move |req: TaskMigrateReq| {
            let slot = slot_rpc_migrate.clone();
            async move {
                let eng = slot
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = slot.current_config_and_caller();
                TaskMigrator::migrate(&eng.store, &caller, req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            reply.events = filter_callbacks(&cbs_hello, &flags);
            let raw_groups: BTreeMap<String, Value> = params
                .group_configs
                .iter()
                .map(|(k, v)| (k.clone(), v.config.clone()))
                .collect();
            let mut fcfg = parse_freshness_cfg(&params.config, &raw_groups)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            fcfg.enabled = flags.freshness_enabled;
            *fresh_hello.write().unwrap_or_else(|e| e.into_inner()) = TaskFreshness::new(fcfg, None);

            if !slot_hello.is_preconfigured() {
                slot_hello
                    .configure_from_hello(&params, flags.tasks_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            let expose_crud = slot_hello.current_config_and_caller().0.expose_task_crud;
            if !flags.tasks_enabled {
                reply.tools.clear();
            } else if !expose_crud {
                reply.tools.retain(|t| !is_legacy_overlap_crud_tool(&t.name));
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_r = slot_reload.clone();
            let flags_r = Arc::clone(&flags_reload);
            let fresh_r = Arc::clone(&fresh_reload);
            let cbs_r = cbs_reload.clone();
            let reload_tools = reload_tools.clone();
            async move {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_r)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                *lock_or_recover(&flags_r) = flags;

                let tasks_cfg = params.group_configs.get(PLUGIN_NAME).map(|g| &g.config);
                slot_r
                    .reload_config(&params.config, tasks_cfg, flags.tasks_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;

                let raw_groups: BTreeMap<String, Value> = params
                    .group_configs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.config.clone()))
                    .collect();
                let mut fcfg = parse_freshness_cfg(&params.config, &raw_groups)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                fcfg.enabled = flags.freshness_enabled;
                *fresh_r.write().unwrap_or_else(|e| e.into_inner()) =
                    TaskFreshness::new(fcfg, None);

                let mut active_groups = Vec::new();
                if flags.tasks_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                if flags.dag_enabled {
                    active_groups.push(TASK_DAG_NAME.to_string());
                }
                if flags.organize_enabled {
                    active_groups.push(TASK_ORGANIZE_NAME.to_string());
                }
                if flags.freshness_enabled {
                    active_groups.push(TASK_FRESHNESS_NAME.to_string());
                }
                if flags.pulse_enabled {
                    active_groups.push(TASK_PULSE_NAME.to_string());
                }
                let expose_crud = slot_r.current_config_and_caller().0.expose_task_crud;
                let tools = if flags.tasks_enabled {
                    reload_tools
                        .into_iter()
                        .filter(|t| expose_crud || !is_legacy_overlap_crud_tool(&t.name))
                        .collect()
                } else {
                    Vec::new()
                };
                let events = filter_callbacks(&cbs_r, &flags);
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events,
                })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let slot_e = slot_ev.clone();
            let flags_e = Arc::clone(&flags_ev);
            let fresh_e = Arc::clone(&fresh_ev);
            let peer_e = peer_ev.clone();
            async move {
                let flags = *lock_or_recover(&flags_e);
                let sf = state_fn_from_peer(peer_e);

                if ev.kind == EVENT_STORE_COMMIT_BEFORE {
                    if !flags.dag_enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let mut ctx = Context::new();
                    let dag = TaskDag::with_override_roles(slot_e.override_roles());
                    ctx.install(&dag)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    let inp = Input::new(TASK_DAG_NAME, Event::new(ev.kind, ev.payload), 0);
                    let out = ctx.funcs[0]
                        .invoke(inp, Some(sf))
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    return Ok(EventHandleResult {
                        state_patch: out.state_patch,
                        emit: to_emit_msgs(out.emit),
                        ..Default::default()
                    });
                }

                if ev.kind == EVENT_STORE_COMMIT_AFTER {
                    if !flags.dag_enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let mut ctx = Context::new();
                    ctx.install(&TaskDag::default())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    let inp = Input::new(TASK_DAG_NAME, Event::new(ev.kind, ev.payload), 0);
                    let out = ctx.funcs[0]
                        .invoke(inp, Some(sf))
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    return Ok(EventHandleResult {
                        state_patch: out.state_patch,
                        emit: to_emit_msgs(out.emit),
                        ..Default::default()
                    });
                }

                if ev.kind == EVENT_CRON_TICK {
                    let mut emit = Vec::new();
                    let eng = match slot_e.try_get_or_open() {
                        Ok(Some(e)) => e,
                        Ok(None) => return Ok(EventHandleResult::default()),
                        Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
                    };
                    let (cfg, _caller) = slot_e.current_config_and_caller();
                    if flags.organize_enabled {
                        let now_ms = now_unix_ms();
                        let plan = TaskOrganizePlanner::plan(&eng.store, &cfg.organize, now_ms)
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        if !plan.clusters.is_empty() {
                            let caller = Caller::agent(TASK_ORGANIZE_NAME).map_err(|e| {
                                RpcError::new(RpcErrorCode::InternalError, e.to_string())
                            })?;
                            let resp = TaskOrganizeApplier::apply(
                                &eng.store,
                                &caller,
                                &cfg.organize,
                                &plan,
                                now_ms,
                            )
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            for cid in resp.created_containers {
                                emit.push(EmitMsg {
                                    kind: EVENT_TASK_GROUPED.to_string(),
                                    payload: json!({ "container_id": cid }),
                                    parts: Vec::new(),
                                    priority: 0,
                                    targets: Vec::new(),
                                });
                            }
                            for pid in resp.created_proposals {
                                emit.push(EmitMsg {
                                    kind: EVENT_TASK_PROPOSAL_CREATED.to_string(),
                                    payload: json!({ "proposal_id": pid }),
                                    parts: Vec::new(),
                                    priority: 0,
                                    targets: Vec::new(),
                                });
                                let (p_title, p_summary) = match eng.store.node_get(&pid).ok().flatten() {
                                    Some(pnode) => {
                                        let t = pnode
                                            .body
                                            .get("title")
                                            .and_then(Value::as_str)
                                            .unwrap_or(&pid)
                                            .to_string();
                                        let rule = pnode
                                            .body
                                            .get("rule")
                                            .and_then(Value::as_str)
                                            .unwrap_or("cluster");
                                        let count = pnode
                                            .body
                                            .get("member_ids")
                                            .and_then(Value::as_array)
                                            .map(|a| a.len())
                                            .unwrap_or(0);
                                        (t, Some(format!("rule={rule} members={count}")))
                                    }
                                    None => (pid.clone(), None),
                                };
                                let sig = proposal_pulse_signal(
                                    &pid,
                                    &p_title,
                                    p_summary.as_deref(),
                                    now_ms,
                                );
                                emit.push(EmitMsg {
                                    kind: EVENT_PULSE_SIGNAL.to_string(),
                                    payload: sig.payload,
                                    parts: Vec::new(),
                                    priority: 0,
                                    targets: Vec::new(),
                                });
                            }
                        }
                    }
                    if flags.freshness_enabled {
                        let fr = fresh_e.read().unwrap_or_else(|e| e.into_inner()).clone();
                        let evs = fr
                            .sweep_with_now(&eng.store, now_unix_ms())
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        for fev in evs {
                            emit.push(EmitMsg {
                                kind: fev.kind,
                                payload: fev.payload,
                                parts: Vec::new(),
                                priority: 0,
                                targets: Vec::new(),
                            });
                        }
                    }
                    return Ok(EventHandleResult {
                        emit,
                        ..Default::default()
                    });
                }

                if ev.kind == PULSE_COLLECT_TASKS {
                    if !(flags.tasks_enabled && flags.pulse_enabled) {
                        return Ok(EventHandleResult::default());
                    }
                    let eng = match slot_e.try_get_or_open() {
                        Ok(Some(e)) => e,
                        Ok(None) => return Ok(EventHandleResult::default()),
                        Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
                    };
                    let resp = collect_tasks_for_pulse(&eng.store, &ev.payload, now_unix_ms())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    return Ok(EventHandleResult {
                        emit: vec![EmitMsg {
                            kind: EVENT_PULSE_COLLECTED.to_string(),
                            payload: resp,
                            parts: Vec::new(),
                            priority: 0,
                            targets: Vec::new(),
                        }],
                        ..Default::default()
                    });
                }

                Ok(EventHandleResult::default())
            }
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(TaskStoreSlot::default())
}

pub fn tasks_plugin_methods() -> Vec<MethodSpec> {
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
    specs.push(MethodSpec::rpc::<TaskMigrateReq, TaskMigrateResp>(
        METHOD_TASKS_MIGRATE,
    ));
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn find_tasks_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_TASKS_BIN",
        Some("CARGO_BIN_EXE_impromptu-tasks"),
        TASKS_BIN_NAME,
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
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(TaskStoreSlot::with_env(env))
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    plugin_builder().serve_stdio().await
}

fn config_has_multi_user_tenancy(cfg_path: Option<&std::path::Path>) -> Result<bool, String> {
    let Some(path) = cfg_path.filter(|p| p.exists()) else {
        return Ok(false);
    };
    let root = impromptu_core::config::load_config_json(path)?;
    let entry = impromptu_core::plugin::resolve_named_plugin_group(
        root.as_object(),
        "store",
        "rbac",
        true,
        None,
        None,
    )?;
    Ok(entry
        .config
        .pointer("/tenancy/mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("multi_user")))
}

/// Runs `impromptu-tasks migrate` against a Store target over `core::rpc` (defaults to
/// `--dry-run`; pass `--apply` to mutate) and prints the JSON [`TaskMigrateResp`] to stdout.
pub fn run_migrate_cli(args: &[String]) -> Result<String, String> {
    let mut store_target: Option<String> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut principal_arg: Option<String> = None;
    let mut dry_run = true;
    let mut backfill_prose_origins = false;
    let mut preserve_legacy_change_fields = false;
    let mut i = 0usize;
    let next_val = |args: &[String], idx: &mut usize, flag: &str| -> Result<String, String> {
        *idx += 1;
        args.get(*idx)
            .cloned()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("{flag} requires a non-empty value"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_target = Some(next_val(args, &mut i, "--store")?),
            "--config" => config_path = Some(PathBuf::from(next_val(args, &mut i, "--config")?)),
            "--principal" => principal_arg = Some(next_val(args, &mut i, "--principal")?),
            "--apply" => dry_run = false,
            "--dry-run" => dry_run = true,
            "--backfill-prose-origins" => backfill_prose_origins = true,
            "--preserve-legacy-change-fields" => preserve_legacy_change_fields = true,
            "-h" | "--help" => {
                return Ok(
                    "Usage: impromptu-tasks migrate [--store <PATH>] [--config <PATH>] \
                     [--principal <ID>] [--dry-run|--apply] [--backfill-prose-origins] \
                     [--preserve-legacy-change-fields]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown migrate flag '{other}' (try --help)")),
        }
        i += 1;
    }
    let cfg_path = impromptu_core::config::resolve_config_path(config_path.as_deref());
    let target = store_target.unwrap_or_else(|| {
        impromptu_store::resolve_store_db_path(None).to_string_lossy().into_owned()
    });
    let identity_principal = impromptu_store::read_identity_principal(cfg_path.as_deref())?;
    let is_cfg_multi_user = config_has_multi_user_tenancy(cfg_path.as_deref())?;
    let explicit_principal = principal_arg.or(identity_principal);
    if is_cfg_multi_user {
        let Some(ref raw_p) = explicit_principal else {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user task migrations"
                    .into(),
            );
        };
        impromptu_store::validate_multi_user_principal("principal", raw_p)
            .map_err(|e| e.to_string())?;
        let _ = Caller::from_external(raw_p)?;
    }
    let store = impromptu_store::open_store_target(&target, cfg_path.as_deref())?;
    let is_shared = is_cfg_multi_user || store.is_multi_user()?;
    let principal = match explicit_principal {
        Some(p) => p,
        None if is_shared => {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user task migrations"
                    .into(),
            );
        }
        None => impromptu_store::DEFAULT_HUMAN_PRINCIPAL.to_string(),
    };
    if is_shared {
        impromptu_store::validate_multi_user_principal("principal", &principal)
            .map_err(|e| e.to_string())?;
    }
    let caller = Caller::from_external(&principal)?;
    let store = store.with_caller(caller.clone());
    let resp = TaskMigrator::migrate(
        &store,
        &caller,
        TaskMigrateReq {
            store: None,
            dry_run: Some(dry_run),
            backfill_prose_origins: Some(backfill_prose_origins),
            preserve_legacy_change_fields: Some(preserve_legacy_change_fields),
        },
    )?;
    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())
}
