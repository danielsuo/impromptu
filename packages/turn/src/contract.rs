//! Typed `core::rpc` schema contract (`MethodSpec` catalog, manifest constants, and state DTOs)
//! for `impromptu-turn` (`packages/turn/`).
//!
//! `impromptu-turn` serves NDJSON `core::rpc` exclusively through
//! [`crate::plugin::PluginBuilder`]; this module provides the single source of truth
//! shared by [`crate::plugin_builder`], `plugin.toml`, and live NDJSON parity tests.

pub use crate::durable_journal::{
    ToolReplaySafety, TurnPhase, TurnSignalKind, E_EXECUTION_UNKNOWN, E_LEASE_LOST,
};
pub use crate::plugin::{
    CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};

use crate::{TurnConfig, TURN_DONE_EVENT, TURN_ERROR_EVENT, TURN_START_EVENT};
use crate::plugin::{
    EventHandleResult, EventParams, HelloParams, HelloReply, ShutdownParams, ToolsListParams,
    ToolsListResult,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PLUGIN_NAME: &str = "turn";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const TURN_STEER_EVENT: &str = "steer";
pub const MODEL_CALL_EVENT: &str = "model.call";
pub const MODEL_ERROR_EVENT: &str = "model.error";
pub const TOOL_EXEC_EVENT: &str = "tool.exec";
pub const TOOL_ERROR_EVENT: &str = "tool.error";
pub const TURN_PARKED_EVENT: &str = "turn.parked";
pub const TURN_RESUMED_EVENT: &str = "turn.resumed";

/// Ordered blocking event patterns declared in `plugin.toml` (`consumes` & `[[callbacks]]`).
pub const TURN_CONSUMED_EVENTS: &[&str] = &[
    TURN_START_EVENT,
    TURN_STEER_EVENT,
    TURN_PARKED_EVENT,
    TURN_RESUMED_EVENT,
    TURN_DONE_EVENT,
];

/// Ordered emitted event kinds declared in `plugin.toml` (`emits` & `capabilities.emit_allow`).
pub const TURN_EMITTED_EVENTS: &[&str] = &[
    MODEL_CALL_EVENT,
    TOOL_EXEC_EVENT,
    TURN_PARKED_EVENT,
    TURN_RESUMED_EVENT,
    TURN_DONE_EVENT,
    TURN_ERROR_EVENT,
];

/// Structured snapshot persisted under `State.plugin_state["turn"]` by `TurnRuntime` / `Turn`.
///
/// Uses `#[serde(default, deny_unknown_fields)]` so live `event/handle` patches stay locked 1:1
/// against the keys written by `apply_turn_event_obj` in `src/lib.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnState {
    pub max_model_retries: u32,
    pub active_turn: Option<u64>,
    pub status: Option<String>,
    pub source: Option<String>,
    pub trigger_kind: Option<String>,
    pub steered: Option<bool>,
    pub last_steer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<Vec<String>>,
    pub turns_completed: Option<u64>,
    pub last_status: Option<String>,
    pub last_steps: Option<u64>,
    pub consecutive_errors: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_suppressed: Option<bool>,
}

/// Typed wire payload emitted on [`TURN_PARKED_EVENT`] (`"turn.parked"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnParkedPayload {
    pub turn: u64,
    pub step: u64,
    pub reason: String,
    pub wake_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jitter_on: Vec<String>,
}

/// Typed wire payload emitted on [`TURN_RESUMED_EVENT`] (`"turn.resumed"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnResumedPayload {
    pub turn: u64,
    pub step: u64,
    pub reason: String,
    pub wake_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_event: Option<String>,
    pub parked_ms: u64,
}

/// Typed wire payload emitted on [`crate::TURN_ERROR_EVENT`] (`"turn.error"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnErrorPayload {
    pub turn: u64,
    pub step: u64,
    pub steps: u64,
    pub status: String,
    pub error: String,
    pub consecutive_errors: u32,
    pub suppressed: bool,
    pub source: String,
    pub trigger_kind: String,
}

/// Returns the JSON Schema for [`TurnConfig`] advertised via `plugin/hello` (`config_schema`).
pub fn config_schema() -> Value {
    crate::schema_for::<TurnConfig>()
}

/// Returns the canonical typed [`MethodSpec`] catalog exposed by `impromptu-turn` via
/// [`crate::plugin::PluginBuilder`].
///
/// The returned list matches `plugin_builder(TurnRuntime::default()).method_specs()` and the
/// live `impromptu-turn` NDJSON `rpc/methods` response (excluding the transport-level
/// `rpc/methods` and `rpc/cancel` introspection methods auto-registered by `RpcPeer`).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        MethodSpec::rpc::<crate::plugin::ConfigReloadParams, crate::plugin::ConfigReloadResult>(
            crate::plugin::METHOD_CONFIG_RELOAD,
        ),
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
    ];
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}
