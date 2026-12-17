use super::super::protocol::{
    CallbackDecl, CommandDecl, LayoutDecl, ModelDecl, ObjectDecl, SkillDecl, TableDecl, ToolDecl,
    WidgetDecl,
};
use crate::rpc::{MethodSpec, RpcError, RpcErrorCode};
use crate::{Message, ModelReply, Part};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Current major contract version required across `plugin.toml` manifests and `plugin/hello`.
pub const CORE_PLUGIN_RPC_VERSION: u32 = 1;

/// Validates an integer major `rpc_version` against [`CORE_PLUGIN_RPC_VERSION`].
pub fn validate_rpc_version(plugin: &str, version: u32) -> Result<(), String> {
    if version != CORE_PLUGIN_RPC_VERSION {
        return Err(format!(
            "plugin '{plugin}' declares rpc_version={version}, but host requires rpc_version={CORE_PLUGIN_RPC_VERSION}"
        ));
    }
    Ok(())
}

// ── Method names (single source of truth; zero raw string scatter) ─────────────────────────────

pub const METHOD_PLUGIN_HELLO: &str = "plugin/hello";
pub const METHOD_PLUGIN_SHUTDOWN: &str = "plugin/shutdown";
pub const METHOD_CONFIG_RELOAD: &str = "config/reload";

// 1. Tools (MCP-compatible)
pub const METHOD_TOOLS_LIST: &str = "tools/list";
pub const METHOD_TOOLS_CALL: &str = "tools/call";

// 2. Model & harness completion
pub const METHOD_MODEL_COMPLETE: &str = "model/complete";
pub const METHOD_PROMPT: &str = "prompt";

// 3. Store (`StoreBackend` + `PluginStoreBridge`)
pub const METHOD_STORE_OPEN: &str = "store/open";
pub const METHOD_STORE_CLOSE: &str = "store/close";
pub const METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
pub const METHOD_STORE_READ: &str = "store/read";
pub const METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
pub const METHOD_STORE_COMMIT: &str = "store/commit";
pub const METHOD_STORE_WATCH: &str = "store/watch";
pub const METHOD_STORE_ENSURE_TABLES: &str = "store/ensure_tables";
pub const METHOD_STORE_TABLE_QUERY: &str = "store/table_query";
pub const METHOD_STORE_TABLE_GET: &str = "store/table_get";
pub const METHOD_STORE_TABLE_PUT: &str = "store/table_put";
pub const METHOD_STORE_TABLE_PATCH: &str = "store/table_patch";
pub const METHOD_STORE_TABLE_DELETE: &str = "store/table_delete";

// 4. Events & state (blocking/async/observe + host emit + bidirectional state/get)
pub const METHOD_EVENT_HANDLE: &str = "event/handle";
pub const METHOD_EVENT_OBSERVE: &str = "event/observe";
pub const METHOD_EVENT_EMIT: &str = "event/emit";
pub const METHOD_STATE_GET: &str = "state/get";

// 5. Context compaction (`turn.before_model` / `context/compact`)
pub const METHOD_CONTEXT_COMPACT: &str = "context/compact";

// 6. Tape / Skills / Widgets
pub const METHOD_TAPE_LOAD: &str = "tape/load";
pub const METHOD_TAPE_LATEST_SEQ: &str = "tape/latest_seq";
pub const METHOD_TAPE_SINCE_SEQ: &str = "tape/since_seq";
pub const METHOD_TAPE_SKILL_USAGE: &str = "tape/skill_usage";
pub const METHOD_SKILL_READ: &str = "skill/read";
pub const METHOD_WIDGET_ACTION: &str = "widget/action";

// Health / UI Prompt
pub const METHOD_AGENT_PING: &str = "agent/ping";
pub const METHOD_UI_PROMPT: &str = "ui/prompt";

/// Host-bound UI prompt request sent by a plugin (`ctx.ui.prompt`) with an explicit
/// `blocked_kind` classification (for example `input_request`, `tool_access_request`,
/// `review_request`, `digest`, `one_way_gate`, or a plugin-defined reason).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UiPromptRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_media: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// Host response returned to a plugin for [`METHOD_UI_PROMPT`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UiPromptResponse {
    pub value: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<crate::Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<String>,
}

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

/// Live in-place configuration & group-toggle reload payload for [`METHOD_CONFIG_RELOAD`].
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

/// Reply returned by a plugin handling live [`METHOD_CONFIG_RELOAD`].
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
    /// True when this plugin hosts a long-lived background source/poller that should keep the host
    /// running after turn completion (replaces hardcoded plugin-name deny lists).
    #[serde(default)]
    pub has_background_source: bool,
    /// Optional plugin-contributed Settings schema section descriptor merged into `/api/config/schema`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    /// Typed `core::rpc` method specs advertised by the plugin on `plugin/hello`.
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ShutdownParams {
    pub reason: String,
}

// ── 1. Tools (MCP-compatible) ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolsListParams {}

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

pub use super::super::catalog_rpc::{
    CatalogBucketEntry, CatalogDelta, CatalogModelEntry, CatalogSampleEntry, CatalogUsageEvent,
};

