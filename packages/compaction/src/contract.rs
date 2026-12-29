//! Typed `core::rpc` schema contract (`MethodSpec` catalog, manifest constants, and state DTOs)
//! for `impromptu-compaction` (`packages/compaction/`).
//!
//! `impromptu-compaction` serves NDJSON `core::rpc` exclusively through
//! [`impromptu_core::plugin::PluginBuilder`]; this module provides the single source of truth
//! shared by [`crate::plugin_builder`], `plugin.toml`, and live NDJSON parity tests.

pub use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};

use crate::{CompactionConfig, ContextBreakdown, ContextParams};
use impromptu_core::agent::Message;
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, EmitMsg, EventHandleResult, EventParams, HelloParams,
    HelloReply, ShutdownParams, ToolsListParams, ToolsListResult,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const METHOD_CONTEXT_COMPACT: &str = "context/compact";

fn is_false(b: &bool) -> bool {
    !*b
}

mod arc_vec_serde {
    use impromptu_core::agent::Message;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(v: &Arc<Vec<Message>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<Message>>, D::Error> {
        Vec::<Message>::deserialize(d).map(Arc::new)
    }
}

/// Wire-compatible turn state patch emitted by `impromptu-compaction`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepend_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    /// Sets turn taint monotonically (`Some(true)` clamps to `Read`; `Some(false)` cannot untaint).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<Value>>")]
    pub replace_messages: Option<Vec<Message>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub append_messages: Vec<Message>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_state_patch: BTreeMap<String, Value>,
}

/// Wire-compatible turn state snapshot consumed by `impromptu-compaction`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnState {
    pub turns: u64,
    pub shutting_down: bool,
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub preserve_wire_tool_specs: bool,
    #[serde(default, with = "arc_vec_serde")]
    pub messages: Arc<Vec<Message>>,
    pub plugin_state: BTreeMap<String, Value>,
    pub system_prompt: String,
    pub tool_specs: Vec<Value>,
}

impl TurnState {
    /// Applies a [`StatePatch`] using the host turn-state merge semantics.
    pub fn apply_patch(&mut self, patch: StatePatch) {
        if patch.tainted == Some(true) {
            self.tainted = true;
        }
        for (prepend, raw) in [(true, patch.prepend_system), (false, patch.append_system)] {
            if let Some(t) = raw.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                self.system_prompt = match (self.system_prompt.trim().is_empty(), prepend) {
                    (true, _) => t.to_string(),
                    (false, true) => format!("{t}\n{}", self.system_prompt),
                    (false, false) => format!("{}\n{t}", self.system_prompt),
                };
            }
        }
        if let Some(allow) = patch.allow_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_some_and(|n| allow.iter().any(|a| a == n)));
            impromptu_core::tool::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(deny) = patch.deny_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_none_or(|n| !deny.iter().any(|d| d == n)));
            impromptu_core::tool::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(msgs) = patch.replace_messages {
            self.messages = Arc::new(msgs);
        }
        if !patch.append_messages.is_empty() {
            Arc::make_mut(&mut self.messages).extend(patch.append_messages);
        }
        for (k, v) in patch.plugin_state_patch {
            self.plugin_state.insert(k, v);
        }
    }
}

/// Strongly typed `event/handle` result produced by [`crate::CompactionRuntime`],
/// converted to [`EventHandleResult`] at the `core::rpc` boundary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionEventResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StatePatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<EmitMsg>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub compact: bool,
}

impl CompactionEventResult {
    /// Encodes this typed result into the LLM-free `core::plugin::EventHandleResult`.
    pub fn into_rpc_result(self) -> Result<EventHandleResult, RpcError> {
        let patch = self
            .patch
            .map(|p| {
                serde_json::to_value(p).map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("encode state patch: {e}"))
                })
            })
            .transpose()?;
        Ok(EventHandleResult {
            patch,
            emit: self.emit,
            retry: self.retry,
            compact: self.compact,
            ..Default::default()
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CompactParams {
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CompactResult {
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StatePatch>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
}

pub const PLUGIN_NAME: &str = "compaction";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const EVENT_STEP_START: &str = "step.start";
pub const EVENT_STEP_DONE: &str = "step.done";
pub const EVENT_MODEL_ERROR: &str = "model.error";
pub const EVENT_COMPACTION_DONE: &str = "compaction.done";
pub const EVENT_COMPACTION_LIMIT_REACHED: &str = "compaction.limit_reached";

pub const METHOD_COMPACTION_CONTEXT: &str = "compaction/context";

/// Hard byte ceiling for a rendered `<checkpoint_summary>...</checkpoint_summary>` block.
pub const MAX_CHECKPOINT_SUMMARY_BYTES: usize = 16 * 1024;

/// Hard byte ceiling for a compacted checkpoint head message.
pub const MAX_COMPACTED_HEAD_BYTES: usize = 32 * 1024;

/// Ordered blocking event patterns declared in `plugin.toml` (`consumes` & `[[callbacks]]`).
pub const COMPACTION_CONSUMED_EVENTS: &[&str] =
    &[EVENT_STEP_START, EVENT_STEP_DONE, EVENT_MODEL_ERROR];

/// Ordered emitted event kinds declared in `plugin.toml` (`emits`, `lifecycle_emits`, & `capabilities.emit_allow`).
pub const COMPACTION_EMITTED_EVENTS: &[&str] =
    &[EVENT_COMPACTION_DONE, EVENT_COMPACTION_LIMIT_REACHED];

/// Structured snapshot persisted under `State.plugin_state["compaction"]` by `CompactionRuntime`.
///
/// Uses `#[serde(default, deny_unknown_fields)]` so live `event/handle` & `compaction/compact`
/// state patches stay locked 1:1 with `HookState::to_value` in `src/lib.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionPluginState {
    pub anchor: Option<(u64, usize, u64)>,
    pub prefix_anchor: Option<(usize, u64)>,
    pub cooldown: u32,
    pub awaiting_reply: bool,
    pub last_thresh: u32,
    pub compaction_count: usize,
    pub limit_reached: bool,
    pub emitted_done_count: usize,
    pub emitted_limit_count: usize,
    pub last_model: Option<String>,
    pub learned_model_caps: BTreeMap<String, u32>,
}

/// Returns the JSON Schema for [`CompactionConfig`] advertised via `plugin/hello` (`config_schema`).
pub fn config_schema() -> Value {
    impromptu_core::rpc::schema_for::<CompactionConfig>()
}

/// Returns the compaction-specific [`MethodSpec`] entries in addition to standard lifecycle/event RPCs.
pub fn compaction_plugin_methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        MethodSpec::rpc::<CompactParams, CompactResult>(METHOD_CONTEXT_COMPACT),
        MethodSpec::rpc::<ContextParams, ContextBreakdown>(METHOD_COMPACTION_CONTEXT),
    ];
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

/// Returns host-callback [`MethodSpec`] entries invoked by `impromptu-compaction` (currently none).
pub fn compaction_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

/// Returns the full canonical typed [`MethodSpec`] catalog exposed by `impromptu-compaction` via
/// [`impromptu_core::plugin::PluginBuilder`].
///
/// Matches `plugin_builder(CompactionRuntime::default()).method_specs()` and the live
/// `impromptu-compaction` NDJSON `rpc/methods` response (excluding transport-level
/// `rpc/methods` and `rpc/cancel` auto-registered by `RpcPeer`).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(METHOD_CONFIG_RELOAD),
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
    ];
    specs.extend(compaction_plugin_methods());
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}
