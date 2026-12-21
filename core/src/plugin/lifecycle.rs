//! LLM-free plugin lifecycle payloads and reserved host `[plugins]` policy keys.

use super::protocol::{
    CallbackDecl, CommandDecl, EmitMsg, LayoutDecl, ModelDecl, ObjectDecl, SkillDecl, TableDecl,
    ToolDecl, WidgetDecl,
};
use super::CORE_PLUGIN_RPC_VERSION;
use crate::rpc::MethodSpec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Reserved host configuration keys under `[plugins]` that are never interpreted as plugin
/// or group names.
pub const RESERVED_PLUGINS_TABLE_KEYS: &[&str] = &[
    "paths",
    "roots",
    "dirs",
    "disabled",
    "auto_reload",
    "spawn_limits",
];

/// Host-owned lifecycle, capability, and install-provenance keys permitted under `[plugins.<name>]`.
/// Stripped from plugin-facing `spec.config` / `GroupConfigEntry.config` payloads so plugin schemas
/// with `additionalProperties = false` remain strictly isolated from host policy controls.
pub const PLUGIN_POLICY_KEYS: &[&str] = &[
    "enabled",
    "grant_manifest",
    "allow",
    "allow_in_subagent",
    "emit_allow",
    "tables_allow",
    "read_tables",
    "write_tables",
    "env",
    "cmd",
    "source",
    "rev",
];

// ── Lifecycle payloads ────────────────────────────────────────────────────────────────────────

/// Typed host runtime context delivered to out-of-process plugins in [`HelloParams::host`],
/// replacing ad-hoc `IMP_*` environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HostContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default)]
    pub spawn_depth: usize,
}

impl HostContext {
    pub fn is_empty(&self) -> bool {
        self.cwd.is_none()
            && self.state_dir.is_none()
            && self.config_path.is_none()
            && self.store_target.is_none()
            && self.principal.is_none()
            && self.role.is_none()
            && self.model.is_none()
            && self.trace_id.is_none()
            && !self.is_subagent
            && self.spawn_depth == 0
    }
}

fn default_group_enabled() -> bool {
    true
}

/// Per-group enable state and scoped config payload delivered in [`HelloParams::group_configs`]
/// and [`ConfigReloadParams::group_configs`] for multi-group (`[[groups]]`) OOP plugin binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct GroupConfigEntry {
    #[serde(default = "default_group_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub config: Value,
}

impl Default for GroupConfigEntry {
    fn default() -> Self {
        Self {
            enabled: true,
            config: Value::Null,
        }
    }
}

impl GroupConfigEntry {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            config: Value::Null,
        }
    }

    pub fn with_config(enabled: bool, config: Value) -> Self {
        Self { enabled, config }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HelloParams {
    pub rpc_version: u32,
    pub agent_id: String,
    pub runtime_id: u64,
    pub granted: Vec<String>,
    /// Typed host runtime paths, identity, and subagent context (additive `v1` field).
    #[serde(default, skip_serializing_if = "HostContext::is_empty")]
    pub host: HostContext,
    /// Plugin-scoped configuration payload merged from `[<plugin>]` + programmatic host overrides.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub config: Value,
    /// Per-group `{ enabled, config }` map for multi-group (`[[groups]]`) plugin binaries.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_configs: BTreeMap<String, GroupConfigEntry>,
    /// Optional per-principal HMAC capability token authenticating OOP `store/*` sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
}

impl HelloParams {
    /// Returns whether `group` is enabled according to `group_configs`, falling back to
    /// `default_enabled` when the host did not specify an entry for `group`.
    pub fn group_enabled(&self, group: &str, default_enabled: bool) -> bool {
        self.group_configs
            .get(group)
            .map_or(default_enabled, |entry| entry.enabled)
    }

    /// Returns the non-null scoped config for `group` when present in `group_configs`.
    pub fn group_config(&self, group: &str) -> Option<&Value> {
        self.group_configs
            .get(group)
            .map(|entry| &entry.config)
            .filter(|v| !v.is_null())
    }
}

/// Live in-place configuration & group-toggle reload payload for `config/reload`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ConfigReloadParams {
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_configs: BTreeMap<String, GroupConfigEntry>,
}

impl ConfigReloadParams {
    pub fn group_enabled(&self, group: &str, default_enabled: bool) -> bool {
        self.group_configs
            .get(group)
            .map_or(default_enabled, |entry| entry.enabled)
    }

    pub fn group_config(&self, group: &str) -> Option<&Value> {
        self.group_configs
            .get(group)
            .map(|entry| &entry.config)
            .filter(|v| !v.is_null())
    }
}



#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ShutdownParams {
    pub reason: String,
}

// ── 1. Tools (MCP-compatible) ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolsListParams {}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Reply returned by a plugin handling live `config/reload`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ConfigReloadResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<CallbackDecl>,
}

/// LLM-free `plugin/hello` reply matching the JSON-RPC v1 wire contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HelloReply {
    pub rpc_version: u32,
    pub name: Option<String>,
    pub version: Option<String>,
    pub events: Vec<CallbackDecl>,
    pub tools: Vec<ToolDecl>,
    pub skills: Vec<SkillDecl>,
    pub widgets: Vec<WidgetDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<ObjectDecl>,
    pub layouts: Vec<LayoutDecl>,
    pub tables: Vec<TableDecl>,
    pub models: Vec<ModelDecl>,
    pub denied: Vec<String>,
    #[serde(default)]
    pub has_background_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<MethodSpec>,
}

impl Default for HelloReply {
    fn default() -> Self {
        Self {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            name: None,
            version: None,
            events: Vec::new(),
            tools: Vec::new(),
            skills: Vec::new(),
            widgets: Vec::new(),
            commands: Vec::new(),
            objects: Vec::new(),
            layouts: Vec::new(),
            tables: Vec::new(),
            models: Vec::new(),
            denied: Vec::new(),
            has_background_source: false,
            config_schema: None,
            methods: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolsListResult {
    pub tools: Vec<ToolDecl>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolCallParams {
    pub name: String,
    pub args: Value,
    pub turn: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolCallResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StateMeta {
    pub turns: u64,
    pub step: u64,
    pub message_count: usize,
    pub est_tokens: usize,
    pub approx_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub shutting_down: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventParams {
    pub kind: String,
    pub turn: u64,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_meta: Option<StateMeta>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StateGetParams {
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StateGetResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// LLM-free `event/handle` result (`next`, `patch`, and `decision` carried as raw JSON values
/// and interpreted by [`super::RuntimeBridge`] implementations in domain plugins).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventHandleResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<EmitMsg>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PingResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// Wire envelope for host-to-plugin `tools/call` carrying an optional allowlisted `trusted` map
/// alongside [`ToolCallParams`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCallEnvelope {
    pub name: String,
    pub args: Value,
    pub turn: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted: BTreeMap<String, Value>,
}

/// Wire envelope for host-to-plugin `event/handle` carrying an optional allowlisted `trusted` map
/// alongside [`EventParams`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventEnvelope {
    pub kind: String,
    pub turn: u64,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_meta: Option<StateMeta>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted: BTreeMap<String, Value>,
}

impl EventEnvelope {
    pub fn from_parts(params: &EventParams, trusted: BTreeMap<String, Value>) -> Self {
        Self {
            kind: params.kind.clone(),
            turn: params.turn,
            payload: params.payload.clone(),
            state: params.state.clone(),
            state_meta: params.state_meta.clone(),
            trusted,
        }
    }

    pub fn into_parts(self) -> (EventParams, BTreeMap<String, Value>) {
        (
            EventParams {
                kind: self.kind,
                turn: self.turn,
                payload: self.payload,
                state: self.state,
                state_meta: self.state_meta,
            },
            self.trusted,
        )
    }
}
