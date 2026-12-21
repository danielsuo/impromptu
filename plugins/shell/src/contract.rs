//! `impromptu-shell` `core::rpc` contract constants, typed schemas, and `MethodSpec` catalog.

use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::contract_method_spec;
use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PLUGIN_NAME: &str = "shell";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const SHELL_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const TOOL_RUN_SHELL_COMMAND: &str = "run_shell_command";
pub const TOOL_SHELL_DRY_RUN: &str = "shell_dry_run";
pub const SHELL_TOOL_NAMES: &[&str] = &[TOOL_RUN_SHELL_COMMAND, TOOL_SHELL_DRY_RUN];
pub const SHELL_TOOL_TIMEOUT_MS: u64 = 1_800_000;

pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_STEP_START: &str = "step.start";
pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";

pub const SHELL_CONSUMED_EVENTS: &[&str] = &[
    EVENT_TURN_START,
    EVENT_TURN_DONE,
    EVENT_STEP_START,
    EVENT_TOOL_CALL,
    EVENT_TOOL_DONE,
];

pub const EVENT_LOOP_BREAKER_ESCALATE: &str = "loop_breaker.escalate";
pub const SHELL_EMITTED_EVENTS: &[&str] = &[EVENT_LOOP_BREAKER_ESCALATE];

// Typed input schema for `run_shell_command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BashArgs {
    /// The shell command to execute
    #[schemars(length(min = 1))]
    pub command: String,
    /// Maximum run time in seconds (default 30)
    #[schemars(range(min = 1))]
    pub timeout_seconds: Option<u64>,
}

// Typed input schema for `shell_dry_run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DryRunArgs {
    /// The shell command to dry-run check without spawning or mutating files
    #[schemars(length(min = 1))]
    pub command: String,
}

/// Typed plugin configuration payload received via `HelloParams::config`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ShellPluginConfig {
    /// Default command timeout in seconds (`>= 1` when specified).
    #[schemars(range(min = 1))]
    pub timeout_secs: Option<u64>,
    /// Optional bashrc initialization file path.
    #[schemars(length(min = 1))]
    pub bashrc: Option<String>,
    /// Whether configured background `[[sources]]` may run (`true` by default).
    pub allow_bg: Option<bool>,
}

impl ShellPluginConfig {
    /// Parses `HelloParams::config`, safely defaulting `Value::Null` and failing closed on
    /// malformed or out-of-bounds configuration values.
    pub fn from_plugin_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err("invalid [plugins.shell] config: expected JSON object or null".into());
        }
        let mut cfg: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("invalid [plugins.shell] config: {e}"))?;
        if cfg.timeout_secs == Some(0) {
            return Err("invalid [plugins.shell] config: timeout_secs must be >= 1".into());
        }
        if let Some(rc) = &cfg.bashrc {
            let trimmed = rc.trim();
            if trimmed.is_empty() {
                return Err("invalid [plugins.shell] config: bashrc must not be empty".into());
            }
            cfg.bashrc = Some(trimmed.to_string());
        }
        Ok(cfg)
    }
}

/// Typed event payload emitted on `loop_breaker.escalate`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ShellLoopBreakerEscalatePayload {
    pub target: String,
    pub text: String,
    pub reason: String,
    pub agent: Option<String>,
}

/// Returns the collected [`MethodSpec`] catalog exposed by `impromptu-shell` over `core::rpc`.
pub fn shell_plugin_methods() -> Vec<MethodSpec> {
    [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        impromptu_core::plugin::METHOD_CONFIG_RELOAD,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        contract_method_spec(m)
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect()
}

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-shell`.
pub fn shell_host_methods() -> Vec<MethodSpec> {
    [METHOD_EVENT_EMIT]
        .into_iter()
        .map(|m| {
            contract_method_spec(m)
                .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
        })
        .collect()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-shell`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = shell_plugin_methods();
    for spec in shell_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}
