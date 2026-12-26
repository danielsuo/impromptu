//! Thin, `reqwest`-free L1 peer-agent runtime coordinator (`plugins/agents/`, `impromptu_agents`)
//! and pure-data `[contracts] agent_runtime = 1` wire module ([`wire`]).

pub mod checkpoints;
pub mod config;
pub mod coordinator;
pub mod hook_bridge;
pub mod inbox_broker;
pub mod mcp_bridge;
pub mod quota_wake;
pub mod registry;
pub mod rpc_runtime;
pub mod standing;
pub mod usage_bridge;
pub mod wire;

pub use checkpoints::*;
pub use config::*;
pub use coordinator::*;
pub use hook_bridge::*;
pub use inbox_broker::*;
pub use mcp_bridge::*;
pub use quota_wake::*;
pub use registry::*;
pub use rpc_runtime::*;
pub use standing::*;
pub use usage_bridge::*;

use impromptu_core::contracts::{
    ContextContractExt, EntityScope, PluginContractMeta, PluginGroupKind,
};
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, PLUGIN_POLICY_KEYS,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Context, Plugin};
use impromptu_store::{epoch_now_ms, generate_store_uid, in_memory_store, Caller};
use impromptu_turn::plugin::PluginBuilder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use wire::{
    wire_schema_bundle, AgentRuntimeDescriptor, AgentUsageEvent, CancelReason, EmptyParams,
    InteractionDecision, SteerInput, TurnInput,
};

pub const PLUGIN_NAME: &str = "agents";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const AGENTS_BIN_NAME: &str = "impromptu-agents";
pub const AGENTS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/agents.css", include_bytes!("../ui/agents.css")),
    ("ui/dist/agents_model.js", include_bytes!("../ui/dist/agents_model.js")),
    ("ui/dist/agents_panel.js", include_bytes!("../ui/dist/agents_panel.js")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
];

pub const fn embedded_ui_assets() -> &'static [(&'static str, &'static [u8])] {
    EMBEDDED_UI_ASSETS
}

pub const METHOD_AGENTS_WIRE_SCHEMAS: &str = "agents/wire_schemas";
pub const METHOD_AGENTS_DASHBOARD: &str = "agents/dashboard";
pub const METHOD_AGENTS_RUNTIMES_LIST: &str = "agents/runtimes_list";
pub const METHOD_AGENTS_PROFILES_LIST: &str = "agents/profiles_list";
pub const METHOD_AGENTS_SESSIONS_LIST: &str = "agents/sessions_list";
pub const METHOD_AGENTS_SESSION_GET: &str = "agents/session_get";
pub const METHOD_AGENTS_SESSION_CREATE: &str = "agents/session_create";
pub const METHOD_AGENTS_SESSION_RESUME: &str = "agents/session_resume";
pub const METHOD_AGENTS_SESSION_FORK: &str = "agents/session_fork";
pub const METHOD_AGENTS_SESSION_REVERT: &str = "agents/session_revert";
pub const METHOD_AGENTS_SESSION_CLOSE: &str = "agents/session_close";
pub const METHOD_AGENTS_TURN_START: &str = "agents/turn_start";
pub const METHOD_AGENTS_TURN_STEER: &str = "agents/turn_steer";
pub const METHOD_AGENTS_TURN_CANCEL: &str = "agents/turn_cancel";
pub const METHOD_AGENTS_TAPE_READ: &str = "agents/tape_read";
pub const METHOD_AGENTS_CHECKPOINTS_LIST: &str = "agents/checkpoints_list";
pub const METHOD_AGENTS_INTERACTIONS_LIST: &str = "agents/interactions_list";
pub const METHOD_AGENTS_INTERACTION_RESOLVE: &str = "agents/interaction_resolve";
pub const METHOD_AGENTS_USAGE_SNAPSHOT: &str = "agents/usage_snapshot";
pub const METHOD_AGENTS_USAGE_SUMMARY: &str = "agents/usage_summary";
pub const METHOD_AGENTS_QUOTA_WAKES_LIST: &str = "agents/quota_wakes_list";
pub const METHOD_AGENTS_QUOTA_WAKE_CANCEL: &str = "agents/quota_wake_cancel";
pub const METHOD_AGENTS_QUOTA_WAKES_TICK: &str = "agents/quota_wakes_tick";
pub const METHOD_AGENTS_QUOTA_OVERVIEW: &str = "agents/quota_overview";
pub const METHOD_AGENTS_SYNC_RUNTIMES: &str = "agents/sync_runtimes";
pub const METHOD_AGENTS_EVENT_INGEST: &str = "agents/event_ingest";
pub const METHOD_HOST_AGENT_RUNTIME_CALL: &str = "host/agent_runtime_call";
pub const METHOD_HOST_AGENT_WAITING: &str = "host/agent_waiting";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SyncRuntimesParams {
    pub plugin_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_root: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_generations: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncRuntimesResult {
    pub coordinator: AgentsCoordinatorConfig,
    pub runtimes: Vec<AgentRuntimeDescriptor>,
    pub profiles: Vec<ComposedAgentProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaOverviewParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventIngestResult {
    pub delivered: bool,
}

struct HostPeerRuntimeCaller(Arc<std::sync::Mutex<Option<impromptu_turn::plugin::PluginEmitter>>>);

#[async_trait::async_trait]
impl RpcAgentRuntimeCaller for HostPeerRuntimeCaller {
    async fn call_runtime_rpc(
        &self,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let emitter = impromptu_core::lock_or_recover(&self.0)
            .clone()
            .ok_or_else(|| "agents host RPC channel not yet initialized".to_string())?;
        emitter
            .call_host(
                METHOD_HOST_AGENT_RUNTIME_CALL,
                serde_json::json!({
                    "plugin_id": plugin_id,
                    "method": method,
                    "params": params,
                }),
            )
            .await
    }
}

struct HostWaitingHandler(Arc<std::sync::Mutex<Option<impromptu_turn::plugin::PluginEmitter>>>);

#[async_trait::async_trait]
impl McpWaitingHandler for HostWaitingHandler {
    async fn plan_initial_waits(
        &self,
        caller: &Caller,
        node_id: &str,
        targets: &[String],
    ) -> Result<PlannedWaitOps, String> {
        let emitter = impromptu_core::lock_or_recover(&self.0)
            .clone()
            .ok_or_else(|| "agents host RPC channel not yet initialized".to_string())?;
        let val = emitter
            .call_host(
                METHOD_HOST_AGENT_WAITING,
                serde_json::json!({
                    "op": "plan_initial",
                    "caller": caller.principal,
                    "node_id": node_id,
                    "targets": targets,
                }),
            )
            .await?;
        serde_json::from_value(val)
            .map_err(|e| format!("invalid {METHOD_HOST_AGENT_WAITING} plan_initial response: {e}"))
    }

    async fn set_waiting_on(
        &self,
        _store: &Arc<impromptu_store::Store>,
        caller: &Caller,
        request: Value,
    ) -> Result<Value, String> {
        let emitter = impromptu_core::lock_or_recover(&self.0)
            .clone()
            .ok_or_else(|| "agents host RPC channel not yet initialized".to_string())?;
        emitter
            .call_host(
                METHOD_HOST_AGENT_WAITING,
                serde_json::json!({
                    "op": "set",
                    "caller": caller.principal,
                    "request": request,
                }),
            )
            .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionGetParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionRevertParams {
    pub session_id: String,
    pub checkpoint_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnStartParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<wire::ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnStartResult {
    pub session_id: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TurnOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnSteerParams {
    pub session_id: String,
    pub turn_id: String,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnCancelParams {
    pub session_id: String,
    #[serde(default)]
    pub reason: Option<CancelReason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionFilterParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub active_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaWakesTickParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaWakeCancelResult {
    pub session_id: String,
    pub cancelled: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsUsageSummary {
    pub total_events: usize,
    pub billed_usd: f64,
    pub shadow_usd: f64,
    pub buckets: Vec<BucketUsageSummary>,
    pub events: Vec<AgentUsageEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsDashboardSnapshot {
    pub coordinator: AgentsCoordinatorConfig,
    pub runtimes: Vec<AgentRuntimeDescriptor>,
    pub profiles: Vec<ComposedAgentProfile>,
    pub sessions: Vec<AgentSessionRecord>,
    pub pending_interactions: Vec<PendingInteractionInfo>,
    pub quota_wakes: Vec<QuotaAutoResumeRecord>,
    pub usage: AgentsUsageSummary,
    pub generated_at_ms: i64,
}

pub fn build_usage_summary(coord: &AgentCoordinator) -> AgentsUsageSummary {
    let ub = coord.usage_bridge();
    let buckets = ub.all_bucket_summaries();
    let events = ub.events();
    let mut billed_usd = 0.0_f64;
    let mut shadow_usd = 0.0_f64;
    for b in &buckets {
        billed_usd += b.billed_usd;
        shadow_usd += b.shadow_usd;
    }
    AgentsUsageSummary {
        total_events: events.len(),
        billed_usd,
        shadow_usd,
        buckets,
        events,
    }
}

pub fn build_dashboard_snapshot(coord: &AgentCoordinator) -> Result<AgentsDashboardSnapshot, String> {
    let sessions = coord.list_sessions()?;
    let mut pending_interactions = Vec::new();
    for s in &sessions {
        pending_interactions.extend(coord.inbox_broker().pending_for_session(&s.session_id));
    }
    pending_interactions.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.interaction_id.cmp(&b.interaction_id))
    });
    Ok(AgentsDashboardSnapshot {
        coordinator: coord.registry().coordinator_config(),
        runtimes: coord.registry().list_runtimes(),
        profiles: coord.registry().list_profiles(),
        sessions,
        pending_interactions,
        quota_wakes: coord.list_quota_auto_resumes(None, false)?,
        usage: build_usage_summary(coord),
        generated_at_ms: epoch_now_ms(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapeReadParams {
    pub session_id: String,
    #[serde(default)]
    pub after_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionResolveParams {
    pub interaction_id: String,
    pub decision: InteractionDecision,
}

#[derive(Clone)]
pub struct Agents {
    coordinator: Arc<AgentCoordinator>,
}

impl Agents {
    pub fn new(coordinator: Arc<AgentCoordinator>) -> Self {
        Self { coordinator }
    }
    pub fn in_memory() -> Result<Self, String> {
        let store = Arc::new(in_memory_store());
        register_agent_schemas_on_store(&store)?;
        Ok(Self {
            coordinator: Arc::new(AgentCoordinator::new(store, Caller::agent(PLUGIN_NAME)?)?),
        })
    }
    pub fn coordinator(&self) -> &Arc<AgentCoordinator> {
        &self.coordinator
    }
}

impl Plugin for Agents {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }
    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.extensions.insert(Arc::clone(&self.coordinator));
        ctx.declare_plugin_contract(
            PluginContractMeta::new(PLUGIN_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(AGENTS_BIN_NAME)
                .description(
                    "Thin L1 peer-agent coordinator and [contracts] agent_runtime = 1 seam",
                ),
        );
        Ok(())
    }
}

fn rerr(code: RpcErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg.into())
}

fn apply_rpc_coordinator_config(
    coord: &AgentCoordinator,
    config: &Value,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<bool, RpcError> {
    let entry = group_configs.get(PLUGIN_NAME);
    let enabled = entry.is_none_or(|g| g.enabled);
    let mut merged = serde_json::Map::new();
    let mut saw_layer = false;
    for (label, layer) in [
        ("plugins.agents", Some(config)),
        ("group_configs.agents.config", entry.map(|g| &g.config)),
    ] {
        match layer {
            None | Some(Value::Null) => {}
            Some(Value::Object(obj)) => {
                saw_layer = true;
                for (k, v) in obj {
                    if !PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
            Some(_) => {
                return Err(rerr(
                    RpcErrorCode::InvalidParams,
                    format!("{label}: expected object"),
                ));
            }
        }
    }
    if saw_layer {
        // The host merges top-level `[agents.<id>]` profile tables into `config` and
        // `group_configs.agents.config` alongside `[plugins.agents]` (same plugin name).
        // `AgentsCoordinatorConfig` has no object-valued fields, so peel off unknown object
        // entries into a synthetic `[agents]` map and validate peer profiles fail-closed via
        // `AgentsConfigSet::from_root_value` (while keeping wrong-typed known fields and unknown
        // scalar/array keys in `merged` so `deny_unknown_fields` still rejects them, and
        // `[plugins.agents]` itself is validated directly from `config_root` at boot and sync).
        let schema_val = serde_json::to_value(schemars::schema_for!(AgentsCoordinatorConfig))
            .map_err(|e| rerr(RpcErrorCode::InternalError, e.to_string()))?;
        let Some(known_props) = schema_val.get("properties").and_then(Value::as_object) else {
            return Err(rerr(
                RpcErrorCode::InternalError,
                "AgentsCoordinatorConfig schema must expose object properties",
            ));
        };
        let mut agent_tables = serde_json::Map::new();
        merged.retain(|k, v| {
            if !known_props.contains_key(k) && v.is_object() {
                agent_tables.insert(k.clone(), v.clone());
                false
            } else {
                true
            }
        });
        if !agent_tables.is_empty() {
            AgentsConfigSet::from_root_value(&serde_json::json!({ "agents": agent_tables }))
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
        }
        let mut coordinator =
            serde_json::from_value::<AgentsCoordinatorConfig>(Value::Object(merged))
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?
                .validated()
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
        let mut next = coord.registry().config();
        // Defer `default_agent` until `agents/sync_runtimes` binds peer runtimes and profiles so
        // registering runtimes one by one (e.g. `acp` before `claude`) or reloading while a preset
        // runtime is disabled does not fail mid-sync.
        if let Some(def) = coordinator.default_agent.as_deref() {
            let no_runtimes = coord.registry().list_runtimes().is_empty();
            let pending_profile = agent_tables.contains_key(def)
                && !coord
                    .registry()
                    .list_profiles()
                    .iter()
                    .any(|p| p.agent_id == def);
            let disabled_preset = coordinator.auto_register_default_presets
                && !agent_tables.contains_key(def)
                && !next.agents.contains_key(def)
                && next.plugin_enabled.get(def).copied() == Some(false);
            if no_runtimes || pending_profile || disabled_preset {
                coordinator.default_agent = None;
            }
        }
        next.coordinator = coordinator;
        coord
            .apply_config(next)
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
    }
    Ok(enabled)
}

pub fn plugin_builder_with(coord: Arc<AgentCoordinator>) -> PluginBuilder {
    let standing = StandingSupervisor::new(Arc::clone(&coord), StandingSupervisorConfig::default());
    plugin_builder_with_standing(coord, standing)
}

pub fn plugin_builder_with_standing(
    coord: Arc<AgentCoordinator>,
    standing: StandingSupervisor,
) -> PluginBuilder {
    let (c0, c1, c2, c3, c4, c5, c6, c7, c8) = (
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord,
    );
    let builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<AgentsCoordinatorConfig>()
        .on_hello(move |p: HelloParams, _reply, _peer| {
            apply_rpc_coordinator_config(&c0, &p.config, &p.group_configs).map(|_| ())
        })
        .on_config_reload(move |p: ConfigReloadParams| {
            let c = c8.clone();
            async move {
                let enabled = apply_rpc_coordinator_config(&c, &p.config, &p.group_configs)?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: if enabled {
                        vec![PLUGIN_NAME.into()]
                    } else {
                        vec![]
                    },
                    tools: vec![],
                    events: vec![],
                })
            }
        })
        .rpc_method(METHOD_AGENTS_WIRE_SCHEMAS, |_: EmptyParams| async move {
            Ok(wire_schema_bundle())
        })
        .rpc_method(METHOD_AGENTS_RUNTIMES_LIST, move |_: EmptyParams| {
            let c = c1.clone();
            async move { Ok(c.registry().list_runtimes()) }
        })
        .rpc_method(METHOD_AGENTS_PROFILES_LIST, move |_: EmptyParams| {
            let c = c2.clone();
            async move { Ok(c.registry().list_profiles()) }
        })
        .rpc_method(METHOD_AGENTS_SESSIONS_LIST, move |_: EmptyParams| {
            let c = c3.clone();
            async move {
                c.list_sessions()
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_GET, move |p: SessionGetParams| {
            let c = c4.clone();
            async move {
                c.get_session(&p.session_id)
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_AGENTS_TAPE_READ, move |p: TapeReadParams| {
            let c = c5.clone();
            async move {
                c.read_tape(&p.session_id, p.after_seq, p.limit)
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(
            METHOD_AGENTS_INTERACTION_RESOLVE,
            move |p: InteractionResolveParams| {
                let c = c6.clone();
                async move {
                    c.resolve_interaction(&p.interaction_id, p.decision)
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(METHOD_AGENTS_USAGE_SNAPSHOT, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    c.usage_snapshot(&p.session_id)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_DASHBOARD, {
            let c = c7.clone();
            move |_: EmptyParams| {
                let c = c.clone();
                async move {
                    build_dashboard_snapshot(&c)
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_CREATE, {
            let c = c7.clone();
            move |req: CreateSessionRequest| {
                let c = c.clone();
                async move {
                    c.create_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_RESUME, {
            let c = c7.clone();
            move |req: ResumeSessionRequest| {
                let c = c.clone();
                async move {
                    c.resume_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_FORK, {
            let c = c7.clone();
            move |req: ForkSessionRequest| {
                let c = c.clone();
                async move {
                    c.fork_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_REVERT, {
            let c = c7.clone();
            move |p: SessionRevertParams| {
                let c = c.clone();
                async move {
                    c.revert_session_detailed(&p.session_id, &p.checkpoint_id)
                        .await
                        .map_err(|e| {
                            RpcError::with_data(
                                RpcErrorCode::InvalidParams,
                                e.to_string(),
                                serde_json::json!({
                                    "code": e.code.as_str(),
                                    "message": e.message,
                                }),
                            )
                        })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_CLOSE, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    c.close_session(&p.session_id)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_START, {
            let c = c7.clone();
            move |p: TurnStartParams| {
                let c = c.clone();
                async move {
                    let turn_id = match p.turn_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        Some(id) => id.to_string(),
                        None => {
                            let uid = generate_store_uid()
                                .map_err(|e| rerr(RpcErrorCode::InternalError, e))?;
                            format!("turn-{}", &uid[..12])
                        }
                    };
                    let mut input = TurnInput::new(turn_id.clone(), p.prompt);
                    input.attachments = p.attachments;
                    input.model_override = p.model_override;
                    input.effort_override = p.effort_override;
                    let handle = c
                        .start_turn(&p.session_id, input)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    let outcome = if p.wait {
                        Some(
                            handle
                                .wait()
                                .await
                                .map_err(|e| rerr(RpcErrorCode::InternalError, e))?,
                        )
                    } else {
                        None
                    };
                    Ok(TurnStartResult {
                        session_id: p.session_id,
                        turn_id,
                        outcome,
                    })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_STEER, {
            let c = c7.clone();
            move |p: TurnSteerParams| {
                let c = c.clone();
                async move {
                    c.steer_turn(
                        &p.session_id,
                        SteerInput {
                            turn_id: p.turn_id,
                            prompt: p.prompt,
                        },
                    )
                    .await
                    .map(|()| wire::AckResult { ok: true })
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_CANCEL, {
            let c = c7.clone();
            move |p: TurnCancelParams| {
                let c = c.clone();
                async move {
                    c.cancel_turn(&p.session_id, p.reason.unwrap_or(CancelReason::UserRequested))
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_CHECKPOINTS_LIST, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    c.list_file_checkpoints(&p.session_id)
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_INTERACTIONS_LIST, {
            let c = c7.clone();
            move |p: SessionFilterParams| {
                let c = c.clone();
                async move {
                    let mut out = Vec::new();
                    match p.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(sid) => out.extend(c.inbox_broker().pending_for_session(sid)),
                        None => {
                            for s in c
                                .list_sessions()
                                .map_err(|e| rerr(RpcErrorCode::InternalError, e))?
                            {
                                out.extend(c.inbox_broker().pending_for_session(&s.session_id));
                            }
                        }
                    }
                    Ok(out)
                }
            }
        })
        .rpc_method(METHOD_AGENTS_USAGE_SUMMARY, {
            let c = c7.clone();
            move |_: EmptyParams| {
                let c = c.clone();
                async move { Ok(build_usage_summary(&c)) }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKES_LIST, {
            let c = c7.clone();
            move |p: SessionFilterParams| {
                let c = c.clone();
                async move {
                    c.list_quota_auto_resumes(p.session_id.as_deref(), p.active_only)
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKE_CANCEL, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    let cancelled = c
                        .cancel_quota_auto_resume(&p.session_id)
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    Ok(QuotaWakeCancelResult {
                        session_id: p.session_id,
                        cancelled,
                    })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKES_TICK, {
            let c = c7.clone();
            move |p: QuotaWakesTickParams| {
                let c = c.clone();
                async move {
                    let outcomes = c
                        .tick_due_cron_triggers(p.now_ms.unwrap_or_else(epoch_now_ms))
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))?;
                    let encoded: Vec<Value> = outcomes
                        .into_iter()
                        .map(|r| match r {
                            Ok(o) => serde_json::json!({
                                "ok": true,
                                "trigger_id": o.trigger_id,
                                "session_id": o.session_id,
                                "resumed": o.resumed,
                                "turn_id": o.turn_id,
                                "fire_count": o.fire_count,
                                "next_fire_at_ms": o.next_fire_at_ms,
                                "status": o.status.as_str(),
                            }),
                            Err(err) => serde_json::json!({ "ok": false, "error": err }),
                        })
                        .collect();
                    Ok(encoded)
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_OVERVIEW, {
            let c = c7.clone();
            move |p: QuotaOverviewParams| {
                let c = c.clone();
                async move {
                    let sid = p
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let bk = p
                        .bucket_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    if let Some(ref s) = sid {
                        c.usage_snapshot(s)
                            .await
                            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    }
                    let summary = build_usage_summary(&c);
                    let buckets: Vec<_> = summary
                        .buckets
                        .into_iter()
                        .filter(|b| bk.as_deref().is_none_or(|f| b.effective_bucket_key == f))
                        .collect();
                    let quota_profiles: Vec<_> = c
                        .usage_bridge()
                        .quota_profiles()
                        .into_iter()
                        .filter(|x| bk.as_deref().is_none_or(|f| x.bucket_key == f))
                        .collect();
                    let quota_snapshots: Vec<_> = c
                        .usage_bridge()
                        .quota_snapshots()
                        .into_iter()
                        .filter(|x| bk.as_deref().is_none_or(|f| x.bucket_key == f))
                        .collect();
                    let quota_wakes: Vec<_> = c
                        .list_quota_auto_resumes(sid.as_deref(), false)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|w| bk.as_deref().is_none_or(|f| w.effective_bucket_key == f))
                        .collect();
                    let session_usage = sid.as_deref().map(|s| c.usage_bridge().session_snapshot(s));
                    Ok(serde_json::json!({
                        "now_ms": epoch_now_ms(),
                        "total_events": summary.total_events,
                        "billed_usd": summary.billed_usd,
                        "shadow_usd": summary.shadow_usd,
                        "buckets": buckets,
                        "quota_profiles": quota_profiles,
                        "quota_snapshots": quota_snapshots,
                        "quota_wakes": quota_wakes,
                        "session_usage": session_usage,
                        "auto_resume_policy": c.quota_auto_resume_policy(),
                    }))
                }
            }
        });
    let emitter_slot: Arc<std::sync::Mutex<Option<impromptu_turn::plugin::PluginEmitter>>> =
        Arc::new(std::sync::Mutex::new(None));
    c7.set_waiting_handler_if_unset(Arc::new(HostWaitingHandler(Arc::clone(&emitter_slot))));
    let sync_slot = Arc::clone(&emitter_slot);
    let source_slot = Arc::clone(&emitter_slot);
    let sync_coord = c7.clone();
    let sync_standing = standing.clone();
    let ingest_coord = c7.clone();
    let source_coord = c7;
    let source_standing = standing;
    builder
        .rpc_method(METHOD_AGENTS_SYNC_RUNTIMES, move |p: SyncRuntimesParams| {
            let c = sync_coord.clone();
            let sup = sync_standing.clone();
            let slot = Arc::clone(&sync_slot);
            async move {
                let caller: Arc<dyn RpcAgentRuntimeCaller> = Arc::new(HostPeerRuntimeCaller(slot));
                let mut warnings = c
                    .sync_rpc_runtimes_with_generations(
                        &p.plugin_ids,
                        p.runtime_generations.as_ref(),
                        caller,
                    )
                    .await;
                if let Some(root) = p.config_root {
                    match AgentsConfigSet::from_root_value(&root) {
                        Ok(mut cfg) => {
                            let reg = c.registry();
                            let mut deferred = Vec::new();
                            let plugin_enabled = &cfg.plugin_enabled;
                            cfg.agents.retain(|aid, prof| {
                                let rt_enabled =
                                    plugin_enabled.get(&prof.runtime).copied().unwrap_or(true);
                                if !prof.enabled || (rt_enabled && reg.runtime(&prof.runtime).is_some())
                                {
                                    true
                                } else {
                                    deferred.push((aid.clone(), prof.runtime.clone()));
                                    false
                                }
                            });
                            for (aid, rid) in &deferred {
                                warnings.push(format!(
                                    "agents.{aid}.runtime: deferred because runtime '{rid}' is not currently registered or running"
                                ));
                            }
                            if let Some(def) = cfg.coordinator.default_agent.as_deref() {
                                let deferred_profile = deferred.iter().any(|(aid, _)| aid == def);
                                let disabled_preset =
                                    cfg.plugin_enabled.get(def).copied() == Some(false);
                                let deferred_preset =
                                    cfg.coordinator.auto_register_default_presets
                                        && !cfg.agents.contains_key(def)
                                        && (disabled_preset
                                            || (p.plugin_ids.iter().any(|id| id.trim() == def)
                                                && reg.runtime(def).is_none()));
                                if deferred_profile || deferred_preset {
                                    warnings.push(format!(
                                        "plugins.agents.default_agent: deferred '{def}' until its runtime is registered"
                                    ));
                                    cfg.coordinator.default_agent = None;
                                }
                            }
                            if let Err(err) = c.apply_config(cfg) {
                                warnings.push(err.to_string());
                            }
                        }
                        Err(err) => warnings.push(err.to_string()),
                    }
                }
                let deployments = c.registry().config().deployments;
                warnings.extend(sup.reconcile(&deployments).await);
                Ok(SyncRuntimesResult {
                    coordinator: c.registry().coordinator_config(),
                    runtimes: c.registry().list_runtimes(),
                    profiles: c.registry().list_profiles(),
                    warnings,
                })
            }
        })
        .rpc_method(METHOD_AGENTS_EVENT_INGEST, move |p: Value| {
            let router = ingest_coord.event_router().clone();
            async move {
                let delivered = router
                    .dispatch_value(p)
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                Ok(EventIngestResult { delivered })
            }
        })
        .source(move |_host, emitter, stop| {
            *impromptu_core::lock_or_recover(&source_slot) = Some(emitter.clone());
            let c = source_coord.clone();
            let sup = source_standing.clone();
            async move {
                let mut rx = c.subscribe_events();
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        msg = rx.recv() => match msg {
                            Ok(env) => {
                                if let Ok(v) = serde_json::to_value(&env) {
                                    let _ = emitter.notify_host(wire::NOTIFY_AGENT_EVENT, v).await;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        },
                    }
                }
                sup.shutdown().await;
            }
        })
}

pub fn plugin_builder() -> Result<PluginBuilder, String> {
    Ok(plugin_builder_with(Arc::clone(
        Agents::in_memory()?.coordinator(),
    )))
}

pub async fn run_plugin_io_with_coordinator<R, W>(
    coordinator: Arc<AgentCoordinator>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let standing =
        StandingSupervisor::new(Arc::clone(&coordinator), StandingSupervisorConfig::default());
    let res = plugin_builder_with_standing(coordinator, standing.clone())
        .serve_io(reader, writer)
        .await;
    standing.shutdown().await;
    res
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
    let lookup = |k: &str| -> Option<String> {
        env.get(k)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
    };
    let cfg_path = lookup("IMP_CONFIG_PATH")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file());
    let store = if let Some(raw_target) =
        lookup("IMP_STORE_TARGET").or_else(|| lookup("IMP_STORE_PATH"))
    {
        let store_sock = lookup(impromptu_store::STORE_SOCKET_ENV).map(std::path::PathBuf::from);
        if store_sock.is_none() && impromptu_store::is_memory_target(&raw_target) {
            in_memory_store()
        } else {
            let target_str = raw_target.clone();
            let open_cfg = cfg_path.clone();
            tokio::task::spawn_blocking(move || -> Result<impromptu_store::Store, String> {
                use impromptu_store::StoreOpener;
                let target = impromptu_store::StoreTarget::parse(&target_str)?;
                let mut opener =
                    impromptu_store::RpcStoreOpener::from_config_path(open_cfg.as_deref())?;
                if let Some(sock) = store_sock {
                    opener = opener.with_store_socket(sock);
                }
                opener.open(&target)
            })
            .await
            .map_err(|e| {
                format!("impromptu-agents: store open task failed for '{raw_target}': {e}")
            })?
            .map_err(|e| format!("impromptu-agents: failed to open store '{raw_target}': {e}"))?
        }
    } else {
        in_memory_store()
    };
    let shared = Arc::new(store);
    if shared.hooks().is_some_and(|h| h.has_schema_registry()) {
        register_agent_schemas_on_store(&shared)?;
    }
    let mut cfg = match cfg_path {
        Some(ref p) => {
            let root = impromptu_core::config::load_config_json(p).map_err(|e| {
                format!("impromptu-agents: config read error in {}: {e}", p.display())
            })?;
            AgentsConfigSet::from_root_value(&root)
                .map_err(|e| format!("impromptu-agents: config error in {}: {e}", p.display()))?
        }
        None => AgentsConfigSet::default(),
    };
    // `from_root_value` already validated peer `[agents.<id>]` shapes and slugs fail-closed;
    // defer binding them (and `default_agent`) to runtimes until `agents/sync_runtimes` registers
    // enabled peer runtime plugins and applies `config_root`, since zero runtimes are registered
    // at plugin boot and `sync_rpc_runtimes` registers runtimes incrementally.
    cfg.agents.clear();
    cfg.deployments.clear();
    cfg.coordinator.default_agent = None;
    let coord = Arc::new(AgentCoordinator::with_config(
        shared,
        Caller::agent(PLUGIN_NAME)?,
        cfg,
    )?);
    let standing = StandingSupervisor::new(
        Arc::clone(&coord),
        StandingSupervisorConfig {
            config_dir: cfg_path
                .as_deref()
                .and_then(std::path::Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(std::path::Path::to_path_buf),
            ..Default::default()
        },
    );
    let wake_loop = coord.spawn_cron_wake_loop(std::time::Duration::from_secs(2));
    let res = plugin_builder_with_standing(coord, standing.clone())
        .serve_io(reader, writer)
        .await;
    standing.shutdown().await;
    wake_loop.shutdown().await;
    res
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_env(reader, writer, &BTreeMap::new()).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    run_plugin_io_with_env(tokio::io::stdin(), tokio::io::stdout(), &BTreeMap::new()).await
}
