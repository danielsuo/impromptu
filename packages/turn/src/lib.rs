//! Turn execution state machine ([`Turn`], [`run_turn_loop`]) and out-of-process `core::rpc`
//! coordinator ([`TurnRuntime`], `impromptu-turn`) built directly atop `impromptu_core`.

pub mod config;
pub mod contract;
pub mod durable_journal;
mod engine;
pub mod plugin;
pub mod policy;
pub mod runtime;
mod step;
pub mod tools;
pub mod turn;

pub use config::{
    TurnConfig, DEFAULT_ERROR_MAX_CHARS, DEFAULT_MAX_COMPACTIONS_PER_TURN,
    DEFAULT_MAX_IDENTICAL_TOOL_STEPS, DEFAULT_MAX_MODEL_RETRIES, DEFAULT_MAX_STEPS_PER_TURN,
    DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS, DEFAULT_MODEL_TIMEOUT_SECS,
    MAX_STEP_DECISION_RETRIES, TURN_CONFIG_KEY, TURN_DONE_EVENT, TURN_ERROR_EVENT,
    TURN_START_EVENT, TURN_STATE_KEY,
};
pub use config::summarize_turn_error;
pub use contract::{
    TurnErrorPayload, TurnParkedPayload, TurnResumedPayload, MODEL_CALL_EVENT, MODEL_ERROR_EVENT,
    TOOL_ERROR_EVENT, TOOL_EXEC_EVENT, TURN_PARKED_EVENT, TURN_RESUMED_EVENT, TURN_STEER_EVENT,
};
pub use durable_journal::{
    canonical_json_sha256, clamp_max_crash_restarts, reconstruct_and_resume, sha256_hex,
    turn_checkpoint_node_id, turn_lease_node_id, turn_signal_node_id, validate_turn_id,
    AcquireTurnOutcome, ActiveToolIntent, DurableTurnSession, DurableTurnSlot,
    InMemoryTurnJournal, LeaseRenewalGuard, MaintenanceDrainOutcome, MaintenanceMode,
    MaintenanceState, OpDedupeProbe, ParkReleaseOutcome, PendingToolIntent, RecoveryDecision,
    RecoveryPollConfig, ShutdownReason, ToolOutcomeRecord, ToolReplaySafety, TurnCheckpointState,
    TurnJournal, TurnLeaseError, TurnLeaseHandle, TurnPhase, TurnSignalKind, TurnSignalRecord,
    TurnSignalStatus, DEFAULT_DRAIN_TIMEOUT_SECS, DEFAULT_MAX_TURN_CRASH_RESTARTS,
    DEFAULT_TURN_LEASE_TTL_MS, DEFAULT_UNSAFE_TOOL_GRACE_SECS, E_EXECUTION_UNKNOWN, E_LEASE_LOST,
    MAX_DRAIN_TIMEOUT_SECS, MAX_TURN_CRASH_RESTARTS_LIMIT, MAX_TURN_LEASE_TTL_MS,
    MIN_DRAIN_TIMEOUT_SECS, MIN_TURN_CRASH_RESTARTS, MIN_TURN_LEASE_TTL_MS,
    PARK_REASON_SELF_UPDATE_DRAIN, SYSTEM_MAINTENANCE_KIND, SYSTEM_MAINTENANCE_NODE_ID,
    TURN_CHECKPOINT_ID_PREFIX, TURN_CHECKPOINT_KIND, TURN_CHECKPOINT_STATUS_TAGS,
    TURN_LEASE_PREFIX, TURN_SIGNAL_ID_PREFIX, TURN_SIGNAL_KIND, TURN_SIGNAL_STATUS_TAGS,
};
pub use engine::{run_single_turn_prompt, run_turn_loop, run_turn_loop_with};
pub use plugin::ToolDeclTurnExt;
pub use tools::*;
pub use turn::*;
pub use policy::{
    StructuredModelError, TurnErrorGuardState, TurnRetry, DEFAULT_ERROR_BACKOFF_MS,
    DEFAULT_ERROR_COOLDOWN_MS, DEFAULT_MAX_ERROR_BACKOFF_MS, DEFAULT_RETRY_BASE_DELAY_MS,
    DEFAULT_RETRY_MAX_DELAY_MS, TURN_ERROR_GUARD_KEY, TURN_RETRY_NAME,
};
pub use runtime::{plugin_builder, run_plugin_io, run_stdio_plugin, TurnRuntime};
pub use step::repair_unmatched_tool_calls;

pub(crate) use config::{apply_turn_event_obj, extract_turn_error_text};
use engine::PluginTurnDriver;
use impromptu_core::state_get;
pub(crate) use impromptu_core::{
    lock_or_recover, matches_event, matches_event_pattern, Context, Event, EventQueue, Func,
    Input, Output, Plugin, StateFn,
};

pub(crate) fn inp(
    name: &str,
    kind: &str,
    turn: u64,
    payload: serde_json::Value,
    ctx: Arc<Context>,
) -> Input {
    Input::new(name, Event::new(kind, payload), turn).with_ctx(ctx)
}

struct TurnForkInstalled;

struct HostUiRendererHook;

impl UiRendererHook for HostUiRendererHook {
    fn resolve<'a>(
        &self,
        name: &str,
        declared: Option<&str>,
        lookup: &mut dyn FnMut(&str) -> Option<&'a str>,
    ) -> Option<String> {
        impromptu_core::plugin::resolve_tool_ui_renderer(name, declared, lookup)
    }
}

/// Idempotently install turn-domain hooks (`TurnDirective::merge`, [`TurnForkHook`],
/// tool `ui_renderer` resolution, and baseline [`DefaultTaintAuthorizer`]) onto `ctx`.
pub fn install_host_hooks(ctx: &mut Context) {
    use impromptu_core::contracts::{ContextContractExt, EntityScope, PluginContractMeta, PluginGroupKind};
    if !ctx.extensions.contains::<TurnForkInstalled>() {
        ctx.extensions.insert(TurnForkInstalled);
        ctx.register_ext_merger::<TurnDirective>(TurnDirective::merge);
        ctx.register_ext_merger::<StepDecision>(StepDecision::merge);
        ctx.on_fork(Arc::new(TurnForkHook));
        let fmt: impromptu_core::TraceFormatter = Arc::new(|inp, res, ms| {
            serde_json::json!({
                "input": turn::turn_input_to_json(inp),
                "output": turn::turn_output_result_to_json(res),
                "ms": ms,
            })
        });
        ctx.extensions.insert(fmt);
        ctx.declare_plugin_contract(
            PluginContractMeta::new("host_tools", EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .pinned(true)
                .binary("host")
                .description("Host tool execution & authorization lifecycle dispatch")
                .lifecycle_emits(&["tool.call", "tool.done"]),
        );
    }
    if !ctx.extensions.contains::<Arc<dyn UiRendererHook>>() {
        let hook: Arc<dyn UiRendererHook> = Arc::new(HostUiRendererHook);
        ctx.extensions.insert(hook);
    }
    if !ctx.extensions.contains::<Arc<dyn ToolAuthorizer>>() {
        let auth: Arc<dyn ToolAuthorizer> = Arc::new(DefaultTaintAuthorizer);
        ctx.extensions.insert(auth);
    }
    if !ctx.extensions.contains::<impromptu_core::agent::RuntimeBridgeFactory>() {
        let factory: impromptu_core::agent::RuntimeBridgeFactory = Arc::new(|| {
            Arc::new(plugin::TurnRuntimeBridge::new())
                as Arc<dyn impromptu_core::plugin::RuntimeBridge>
        });
        ctx.extensions.insert(factory);
    }
    tools::ensure_tool_call_auth_gate(ctx);
}

/// Adapts a canonical `impromptu_core::agent::Model` to the `#[async_trait]` [`Model`] trait,
/// forwarding `as_any`, `model_id`, `active_model_slot`, and `fork` directly to the inner model.
#[derive(Clone)]
pub struct CoreModelAdapter(pub Arc<dyn impromptu_core::agent::Model>);

#[async_trait::async_trait]
impl Model for CoreModelAdapter {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let mut cb = |chunk| on_chunk(chunk);
        self.0.complete(messages, tools, &mut cb).await
    }

    async fn complete_cancellable(
        &self,
        messages: &[Message],
        tools: &[Value],
        cancel: tokio_util::sync::CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let mut cb = |chunk| on_chunk(chunk);
        self.0.complete_cancellable(messages, tools, cancel, &mut cb).await
    }

    async fn complete_with_effort(
        &self,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        cancel: tokio_util::sync::CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let mut cb = |chunk| on_chunk(chunk);
        self.0.complete_with_effort(messages, tools, effort, cancel, &mut cb).await
    }

    fn model_id(&self) -> Option<String> {
        self.0.model_id()
    }

    fn active_model_slot(&self) -> Option<plugin::ActiveModelSlot> {
        self.0.active_model_slot()
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        self.0.fork().map(|m| Arc::new(Self(m)) as Arc<dyn Model>)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        self.0.as_any()
    }
}

/// Adapts an `#[async_trait]` [`Model`] to the canonical `impromptu_core::agent::Model` trait,
/// forwarding `as_any`, `model_id`, `active_model_slot`, and `fork` directly to the inner model.
#[derive(Clone)]
pub struct TurnModelAdapter(pub Arc<dyn Model>);

impl impromptu_core::agent::Model for TurnModelAdapter {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        on_chunk: ChunkSink<'a>,
    ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            let mut cb = |chunk| on_chunk(chunk);
            self.0.complete(messages, tools, &mut cb).await
        })
    }

    fn complete_cancellable<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        cancel: tokio_util::sync::CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            let mut cb = |chunk| on_chunk(chunk);
            self.0.complete_cancellable(messages, tools, cancel, &mut cb).await
        })
    }

    fn complete_with_effort<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: tokio_util::sync::CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            let mut cb = |chunk| on_chunk(chunk);
            self.0.complete_with_effort(messages, tools, effort, cancel, &mut cb).await
        })
    }

    fn model_id(&self) -> Option<String> {
        self.0.model_id()
    }

    fn active_model_slot(&self) -> Option<plugin::ActiveModelSlot> {
        self.0.active_model_slot()
    }

    fn fork(&self) -> Option<Arc<dyn impromptu_core::agent::Model>> {
        self.0.fork().map(|m| Arc::new(Self(m)) as Arc<dyn impromptu_core::agent::Model>)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        self.0.as_any()
    }
}
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// Pure in-process single-attempt turn-lifecycle capability plugin ([`Plugin`] + [`RunDriver`]).
///
/// Retry budgets, consecutive-error inter-turn backoff, and duplicate `turn.error` cooldown
/// suppression live in the separate [`TurnRetry`] (`"turn_retry"`) policy plugin.
#[derive(Debug, Clone, Default)]
pub struct Turn {
    pub config: TurnConfig,
    explicit_retries: bool,
}

impl Turn {
    pub fn new(config: TurnConfig) -> Self {
        Self { config, explicit_retries: true }
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let rt = TurnRuntime::from_config_path(cfg_path);
        if let Some(err) = rt.config_err {
            return Err(err);
        }
        Ok(Self { config: rt.config, explicit_retries: false })
    }

    pub fn register(self, ctx: &mut Context) {
        let _ = <Self as Plugin>::register(&self, ctx);
    }
}

impl Plugin for Turn {
    fn name(&self) -> &str {
        contract::PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_core::contracts::{ContextContractExt, EntityScope, PluginContractMeta};
        install_host_hooks(ctx);
        ctx.declare_plugin_contract(
            PluginContractMeta::new(contract::PLUGIN_NAME, EntityScope::Agent)
                .kind(impromptu_core::PluginGroupKind::Capability)
                .pinned(true)
                .binary("impromptu-turn")
                .description("Drives the Agent turn loop, model calls, and step lifecycle events.")
                .lifecycle_emits(&[
                    "turn.start",
                    "turn.parked",
                    "turn.resumed",
                    "turn.done",
                    "turn.error",
                    "turn.steer",
                    "step.start",
                    "step.done",
                    "model.call",
                    "model.start",
                    "model.chunk",
                    "model.thought",
                    "model.done",
                    "model.error",
                    "model.usage",
                    "tool.exec",
                    "tool.error",
                ]),
        );
        if !ctx.has_external_state() {
            ctx.enable_memory_state();
        }
        let base_cfg = self.config.clone();
        let explicit = self.explicit_retries;
        ctx.set_run_driver(Arc::new(PluginTurnDriver {
            cfg: base_cfg.clone(),
            explicit_retries: explicit,
        }));
        if explicit && self.config != TurnConfig::default() {
            ctx.plugin_state_insert(TURN_CONFIG_KEY, json!(self.config));
        }
        if ctx.funcs.iter().any(|f| f.name == "oop.turn") {
            return Ok(());
        }
        let rt = Arc::new(TurnRuntime::new(base_cfg));
        ctx.on(contract::PLUGIN_NAME, contract::TURN_CONSUMED_EVENTS, move |inp, state| {
            let rt = rt.clone();
            async move {
                let mut turn_obj = state_get(&state, TURN_STATE_KEY)
                    .await?
                    .as_ref()
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let ts = inp.ctx().map(ContextTurnExt::turn_state);
                let retry_default = inp
                    .ctx()
                    .and_then(|c| c.extensions.get::<TurnRetry>().map(|r| r.max_model_retries));
                let seed = TurnConfig {
                    max_model_retries: match retry_default {
                        Some(_) if explicit => rt.config.max_model_retries,
                        Some(r) => r,
                        None if explicit => rt.config.max_model_retries,
                        None => 0,
                    },
                    ..rt.config.clone()
                };
                let eff = seed.effective_for_state_fn_or(&state, ts.as_ref()).await?;
                let turns = ts.as_ref().map_or(0, |s| s.turns);
                apply_turn_event_obj(
                    &mut turn_obj,
                    inp.kind(),
                    inp.payload(),
                    eff.max_model_retries,
                    Some(turns),
                );
                Ok(Output::default().with_plugin_state(TURN_STATE_KEY, &Value::Object(turn_obj)))
            }
        });
        Ok(())
    }
}

