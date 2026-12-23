//! Turn-domain plugin RPC payloads (`ToolCallResult`, `EventHandleResult`, `model/complete`,
//! `prompt`), `parse_agent_state`, and the combined contract `MethodSpec` catalog.

use crate::{Message, ModelReply, Part, StatePatch, StepDecision, StreamChunk, TurnState};
pub use impromptu_core::plugin::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, EventParams, GroupConfigEntry, HelloParams, HelloReply,
    HostContext, PingResult, ShutdownParams, StateGetParams, StateGetResult, StateMeta,
    ToolCallParams, ToolsListParams, ToolsListResult,
};
pub use impromptu_core::plugin::peer::{
    emit_event_msg, parse_config_cli_arg, register_plugin_lifecycle, serve_plugin_io,
    serve_stdio_plugin, PluginPeerSlot,
};
use impromptu_core::plugin::EmitMsg;
pub use impromptu_core::plugin::{
    validate_hello_surface_methods, validate_rpc_version, CORE_PLUGIN_RPC_VERSION,
    METHOD_AGENT_PING, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_STATE_GET,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{
    check_schema_compatible, find_contract_method, schema_matches_contract,
    validate_hello_methods_against, SchemaDir,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

// Model & harness completion
pub const METHOD_MODEL_COMPLETE: &str = "model/complete";
pub const METHOD_PROMPT: &str = "prompt";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolCallResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<Part>,
    /// Optional additive own-namespace state updates (`Some(v)` upsert, `None` delete).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
}

// ── 2. Model & harness completion ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelCompleteParams {
    pub model: String,
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_specs: Vec<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::ReasoningEffort>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PromptParams {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub stream: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelCompleteResult {
    #[schemars(with = "Value")]
    pub reply: ModelReply,
}

/// Encodes a failed model completion (`error` + optional partial `ModelReply` carrying usage/meta)
/// into a standard [`RpcError`].
pub fn model_error_to_rpc(error: impl Into<String>, reply: Option<ModelReply>) -> RpcError {
    let msg = error.into();
    match reply {
        Some(r) => RpcError::with_data(RpcErrorCode::Upstream, msg, json!({ "reply": r })),
        None => RpcError::new(RpcErrorCode::Upstream, msg),
    }
}

/// Extracts `(message, Option<ModelReply>)` from an [`RpcError`] returned by `model/complete`.
pub fn rpc_error_to_model(err: RpcError) -> (String, Option<ModelReply>) {
    let reply = err
        .data
        .as_ref()
        .and_then(|d| d.get("reply"))
        .and_then(|r| serde_json::from_value::<ModelReply>(r.clone()).ok());
    (err.message, reply)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelErrorKind {
    InvalidConfig,
    RateLimited,
    Permanent,
    Transient,
    #[default]
    Upstream,
}

/// Typed `model/complete` error contract replacing provider string-prefix hacks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelRpcError {
    pub kind: ModelErrorKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub reply: Option<ModelReply>,
}

impl ModelRpcError {
    pub fn upstream(message: impl Into<String>) -> Self {
        Self { kind: ModelErrorKind::Upstream, message: message.into(), ..Default::default() }
    }

    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self { kind: ModelErrorKind::InvalidConfig, message: message.into(), ..Default::default() }
    }

    pub fn rate_limited(message: impl Into<String>, retry_after_ms: Option<i64>) -> Self {
        Self {
            kind: ModelErrorKind::RateLimited,
            message: message.into(),
            http_status: Some(429),
            retry_after_ms,
            ..Default::default()
        }
    }

    pub fn permanent(message: impl Into<String>, http_status: Option<u16>) -> Self {
        Self {
            kind: ModelErrorKind::Permanent,
            message: message.into(),
            http_status,
            ..Default::default()
        }
    }

    pub fn with_reply(mut self, reply: Option<ModelReply>) -> Self {
        self.reply = reply;
        self
    }

    pub fn into_rpc_error(self) -> RpcError {
        let code = match self.kind {
            ModelErrorKind::InvalidConfig => RpcErrorCode::InvalidParams,
            _ => RpcErrorCode::Upstream,
        };
        let msg = self.message.clone();
        let mut data = serde_json::Map::new();
        if let Some(ref r) = self.reply {
            if let Ok(rv) = serde_json::to_value(r) {
                data.insert("reply".into(), rv);
            }
        }
        if let Ok(mv) = serde_json::to_value(&self) {
            data.insert("model_error".into(), mv);
        }
        RpcError::with_data(code, msg, Value::Object(data))
    }

    pub fn from_rpc_error(err: RpcError) -> Self {
        if let Some(mut me) = err
            .data
            .as_ref()
            .and_then(|d| d.get("model_error"))
            .and_then(|v| serde_json::from_value::<ModelRpcError>(v.clone()).ok())
        {
            if me.message.is_empty() {
                me.message = err.message;
            }
            if me.reply.is_none() {
                me.reply = err
                    .data
                    .as_ref()
                    .and_then(|d| d.get("reply"))
                    .and_then(|r| serde_json::from_value::<ModelReply>(r.clone()).ok());
            }
            return me;
        }
        let kind = if err.code == RpcErrorCode::InvalidParams.code() {
            ModelErrorKind::InvalidConfig
        } else {
            ModelErrorKind::Upstream
        };
        let (message, reply) = rpc_error_to_model(err);
        Self { kind, message, reply, ..Default::default() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventHandleResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Value>")]
    pub next: Option<TurnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StatePatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<EmitMsg>,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub retry: bool,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<StepDecision>,
}

/// Parses required [`TurnState`] from an `event/handle` payload (`include_state = true`).
pub fn parse_agent_state(
    plugin_name: &str,
    kind: &str,
    state: Option<Value>,
) -> Result<TurnState, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{plugin_name} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    serde_json::from_value::<TurnState>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

/// Returns all core host-exposed [`MethodSpec`] entries (inbound from plugins to host).
pub fn host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::notify::<EmitMsg>(METHOD_EVENT_EMIT),
        MethodSpec::rpc::<StateGetParams, StateGetResult>(METHOD_STATE_GET),
    ]
}

/// Returns all core + turn/model plugin-exposed [`MethodSpec`] contracts.
pub fn plugin_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(METHOD_CONFIG_RELOAD),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
        MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
            METHOD_MODEL_COMPLETE,
        ),
        MethodSpec::stream::<PromptParams, StreamChunk, ModelCompleteResult>(METHOD_PROMPT),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
        MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE),
        MethodSpec::rpc::<(), PingResult>(METHOD_AGENT_PING),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(impromptu_core::rpc::RPC_METHODS_METHOD),
        MethodSpec::notify::<impromptu_core::rpc::CancelParams>(
            impromptu_core::rpc::RPC_CANCEL_METHOD,
        ),
    ]
}

/// Returns the deduplicated catalog of core + turn/model plugin + host [`MethodSpec`]s.
pub fn all_contract_methods() -> Vec<MethodSpec> {
    let mut out = plugin_methods();
    out.extend(host_methods());
    out
}

pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    let all = all_contract_methods();
    find_contract_method(&all, method).cloned()
}

/// Validates live `MethodSpec` entries advertised in [`HelloReply::methods`] against
/// [`all_contract_methods`] (also accepting `core::plugin::PluginBuilder`'s LLM-free
/// `ToolCallResult` / `EventHandleResult` wire schemas).
pub fn validate_hello_methods(plugin: &str, methods: &[MethodSpec]) -> Result<(), String> {
    let contracts = all_contract_methods();
    if let Err(strict_err) = validate_hello_methods_against(
        plugin,
        methods,
        &contracts,
        &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
    ) {
        let mut core_contracts = contracts;
        let core_overrides = [
            MethodSpec::rpc::<ToolCallParams, impromptu_core::plugin::ToolCallResult>(
                METHOD_TOOLS_CALL,
            ),
            MethodSpec::rpc::<EventParams, impromptu_core::plugin::EventHandleResult>(
                METHOD_EVENT_HANDLE,
            ),
        ];
        for override_spec in core_overrides {
            if let Some(slot) = core_contracts.iter_mut().find(|c| c.method == override_spec.method)
            {
                *slot = override_spec;
            }
        }
        return validate_hello_methods_against(
            plugin,
            methods,
            &core_contracts,
            &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
        )
        .map_err(|_| strict_err);
    }
    Ok(())
}
