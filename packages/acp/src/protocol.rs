//! Pure Agent Client Protocol (ACP v1) JSON-RPC 2.0 wire types and deterministic translation into
//! `impromptu_core::agent::wire` (`AgentEvent`, `InteractionRequest`, `InteractionDecision`,
//! `AgentUsageReport`, `QuotaProfile`, and `QuotaSnapshot`).
//!
//! Grounded in `github.com/agentclientprotocol/agent-client-protocol` `schema/v1/{meta,schema,
//! schema.unstable}.json` (`protocolVersion = 1`).

use crate::bridge::effective_bucket_key;
use crate::config::AcpClientCapabilitiesConfig;
use impromptu_core::agent::wire::{
    canonical_quota_bucket_key, validate_identifier_slug, AgentEvent, AgentUsageReport,
    ContentBlock, CredentialBinding, DiffFileStatus, DiffFileSummary, DisjointTokenUsage,
    DoorClass, ElicitationMode, HookPhase, InteractionDecision, InteractionPayload,
    InteractionRequest, InteractionVerdict, McpMountSpec, McpMountTransport, MessageRole,
    QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot, SharingScope, SubagentStatus,
    ToolCallPhase, TurnFailure, TurnFailureCode, TurnInput, UsageCallOutcome, UsageContextTier,
    UsageCost, UsageCostSource, UsageSourceKind,
};
use impromptu_core::redact::{is_sensitive_key_name, redact_json, redact_secrets, REDACTED};
use impromptu_core::rpc::{RpcId, JSONRPC_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Supported ACP major protocol version (`uint16`, `schema/v1/meta.json`).
pub const ACP_PROTOCOL_VERSION: u16 = 1;

// Client -> Agent methods (`schema/v1/meta.json` + `meta.unstable.json`).
pub const ACP_METHOD_INITIALIZE: &str = "initialize";
pub const ACP_METHOD_AUTHENTICATE: &str = "authenticate";
pub const ACP_METHOD_AUTH_STATUS: &str = "auth/status";
pub const ACP_METHOD_SESSION_NEW: &str = "session/new";
pub const ACP_METHOD_SESSION_LOAD: &str = "session/load";
pub const ACP_METHOD_SESSION_RESUME: &str = "session/resume";
pub const ACP_METHOD_SESSION_FORK: &str = "session/fork";
pub const ACP_METHOD_SESSION_CLOSE: &str = "session/close";
pub const ACP_METHOD_SESSION_SET_MODE: &str = "session/set_mode";
pub const ACP_METHOD_SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
pub const ACP_METHOD_SESSION_PROMPT: &str = "session/prompt";
pub const ACP_METHOD_SESSION_CANCEL: &str = "session/cancel";
pub const ACP_METHOD_QUOTA_STATUS: &str = "quota/status";

// Agent -> Client methods & notifications (`schema/v1/meta.json` + `meta.unstable.json`).
pub const ACP_METHOD_SESSION_UPDATE: &str = "session/update";
pub const ACP_METHOD_REQUEST_PERMISSION: &str = "session/request_permission";
pub const ACP_METHOD_ELICITATION_CREATE: &str = "elicitation/create";
pub const ACP_METHOD_ELICITATION_COMPLETE: &str = "elicitation/complete";
pub const ACP_METHOD_AUTH_STATUS_UPDATE: &str = "auth/status_update";
pub const ACP_METHOD_QUOTA_STATUS_UPDATE: &str = "quota/status_update";
pub const ACP_METHOD_CANCEL_REQUEST: &str = "$/cancel_request";

// Standard JSON-RPC 2.0 + ACP v1 error codes (`schema/v1/schema.json` `ErrorCode`).
pub const ACP_ERR_PARSE: i64 = -32700;
pub const ACP_ERR_INVALID_REQUEST: i64 = -32600;
pub const ACP_ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ACP_ERR_INVALID_PARAMS: i64 = -32602;
pub const ACP_ERR_INTERNAL: i64 = -32603;
pub const ACP_ERR_REQUEST_CANCELLED: i64 = -32800;
pub const ACP_ERR_AUTH_REQUIRED: i64 = -32000;
pub const ACP_ERR_RESOURCE_NOT_FOUND: i64 = -32002;

/// Long-context pricing cliff threshold (200k input tokens, `specs/agent-runtimes.md` §6.2).
const LONG_CONTEXT_INPUT_THRESHOLD: u64 = 200_000;
const DEFAULT_QUOTA_STALE_AFTER_MS: i64 = 300_000;

// ---------------------------------------------------------------------------
// Strict JSON-RPC 2.0 wire frame parsing (fail-closed on malformed frames)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for AcpRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ACP JSON-RPC error {}: {}",
            self.code,
            redact_secrets(&self.message)
        )
    }
}

/// Strictly validated inbound ACP JSON-RPC 2.0 wire frame.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpInboundFrame {
    Request {
        id: RpcId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: RpcId,
        outcome: Result<Value, AcpRpcError>,
    },
}

fn parse_rpc_id(raw: &Value) -> Result<RpcId, String> {
    match raw {
        Value::Number(n) => n
            .as_u64()
            .map(RpcId::Int)
            .ok_or_else(|| format!("invalid JSON-RPC id '{raw}' (expected u64 or string)")),
        Value::String(s) => Ok(RpcId::Str(s.clone())),
        _ => Err(format!(
            "invalid JSON-RPC id type (expected integer or string, got {})",
            value_kind(raw)
        )),
    }
}

fn value_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Parses one UTF-8 NDJSON line into a validated [`AcpInboundFrame`], failing closed on any
/// malformed JSON, wrong `jsonrpc` version, or ambiguous request/response envelope.
pub fn parse_jsonrpc_line(line: &str) -> Result<AcpInboundFrame, String> {
    let raw: Value = serde_json::from_str(line).map_err(|e| {
        format!(
            "malformed ACP JSON-RPC frame: {}",
            redact_secrets(&e.to_string())
        )
    })?;
    let obj = raw.as_object().ok_or_else(|| {
        format!(
            "malformed ACP JSON-RPC frame: expected object, got {}",
            value_kind(&raw)
        )
    })?;

    match obj.get("jsonrpc") {
        Some(Value::String(v)) if v == JSONRPC_VERSION => {}
        Some(Value::String(other)) => {
            return Err(format!(
                "unsupported JSON-RPC version '{}' (expected '2.0')",
                redact_secrets(other)
            ));
        }
        Some(other) => {
            return Err(format!(
                "malformed ACP JSON-RPC frame: 'jsonrpc' must be string '2.0', got {}",
                value_kind(other)
            ));
        }
        None => {
            return Err("malformed ACP JSON-RPC frame: missing required 'jsonrpc': '2.0'".into());
        }
    }

    let has_method = obj.contains_key("method");
    let has_result = obj.contains_key("result");
    let has_error = obj.contains_key("error");

    if has_method {
        if has_result || has_error {
            return Err(
                "malformed ACP JSON-RPC frame: contains both 'method' and 'result'/'error'".into(),
            );
        }
        let method = obj
            .get("method")
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| {
                "malformed ACP JSON-RPC frame: 'method' must be a non-empty string".to_string()
            })?
            .to_string();
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        if !matches!(params, Value::Object(_) | Value::Array(_) | Value::Null) {
            return Err(format!(
                "malformed ACP JSON-RPC frame: 'params' must be object or array, got {}",
                value_kind(&params)
            ));
        }
        return match obj.get("id") {
            None => Ok(AcpInboundFrame::Notification { method, params }),
            Some(id_val) => Ok(AcpInboundFrame::Request {
                id: parse_rpc_id(id_val)?,
                method,
                params,
            }),
        };
    }

    let id_val = obj.get("id").ok_or_else(|| {
        "malformed ACP JSON-RPC frame: missing both 'method' and 'id'".to_string()
    })?;
    let id = parse_rpc_id(id_val)?;
    match (has_result, has_error) {
        (true, false) => Ok(AcpInboundFrame::Response {
            id,
            outcome: Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
        }),
        (false, true) => {
            let err_val = obj.get("error").cloned().unwrap_or(Value::Null);
            let err: AcpRpcError = serde_json::from_value(err_val).map_err(|e| {
                format!(
                    "malformed ACP JSON-RPC error object: {}",
                    redact_secrets(&e.to_string())
                )
            })?;
            Ok(AcpInboundFrame::Response {
                id,
                outcome: Err(err),
            })
        }
        (true, true) => {
            Err("malformed ACP JSON-RPC response: contains both 'result' and 'error'".into())
        }
        (false, false) => {
            Err("malformed ACP JSON-RPC response: contains neither 'result' nor 'error'".into())
        }
    }
}

pub fn encode_jsonrpc_request(id: u64, method: &str, params: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "method": method,
        "params": params,
    }))
    .map_err(|e| format!("encode ACP request '{method}': {e}"))
}

pub fn encode_jsonrpc_notification(method: &str, params: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": method,
        "params": params,
    }))
    .map_err(|e| format!("encode ACP notification '{method}': {e}"))
}

pub fn encode_jsonrpc_result(id: &RpcId, result: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "result": result,
    }))
    .map_err(|e| format!("encode ACP result: {e}"))
}

pub fn encode_jsonrpc_error(
    id: &RpcId,
    code: i64,
    message: impl Into<String>,
) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    }))
    .map_err(|e| format!("encode ACP error: {e}"))
}

// ---------------------------------------------------------------------------
// ACP v1 handshake, capabilities & session wire types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpImplementation {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpFsCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpClientAuthCapabilities {
    pub terminal: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpClientCapabilities {
    pub fs: AcpFsCapabilities,
    pub terminal: bool,
    pub auth: AcpClientAuthCapabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<Value>,
}

impl From<AcpClientCapabilitiesConfig> for AcpClientCapabilities {
    fn from(c: AcpClientCapabilitiesConfig) -> Self {
        Self {
            fs: AcpFsCapabilities::default(),
            terminal: false,
            auth: AcpClientAuthCapabilities::default(),
            elicitation: c.elicitation.then(|| json!({ "form": {}, "url": {} })),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeRequest {
    pub protocol_version: u16,
    pub client_capabilities: AcpClientCapabilities,
    pub client_info: AcpImplementation,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpPromptCapabilities {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpMcpCapabilities {
    pub http: bool,
    pub sse: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpSessionCapabilities {
    pub list: Option<Value>,
    pub resume: Option<Value>,
    pub fork: Option<Value>,
    pub close: Option<Value>,
    pub delete: Option<Value>,
    pub system_prompt: Option<Value>,
}

impl AcpSessionCapabilities {
    pub fn supports_resume(&self) -> bool {
        self.resume.as_ref().is_some_and(|v| !v.is_null())
    }
    pub fn supports_fork(&self) -> bool {
        self.fork.as_ref().is_some_and(|v| !v.is_null())
    }
    pub fn supports_close(&self) -> bool {
        self.close.as_ref().is_some_and(|v| !v.is_null())
    }
    pub fn supports_system_prompt_append(&self) -> bool {
        self.system_prompt.as_ref().is_some_and(|v| {
            v.get("append")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| v.is_object())
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpAgentCapabilities {
    pub load_session: bool,
    pub prompt_capabilities: AcpPromptCapabilities,
    pub mcp_capabilities: AcpMcpCapabilities,
    pub session_capabilities: AcpSessionCapabilities,
    pub auth: Value,
    pub quota: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAuthMethod {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub method_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    pub protocol_version: Value,
    #[serde(default)]
    pub agent_capabilities: AcpAgentCapabilities,
    #[serde(default)]
    pub auth_methods: Vec<AcpAuthMethod>,
    #[serde(default)]
    pub agent_info: Option<AcpImplementation>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

/// Validates that an ACP server negotiated strictly `protocolVersion == 1` (integer `1`), failing
/// closed with an actionable diagnostic on older/newer/non-integer versions.
pub fn validate_negotiated_version(resp: &InitializeResponse) -> Result<u16, String> {
    let Some(ver) = resp.protocol_version.as_u64() else {
        return Err(format!(
            "unsupported ACP protocolVersion {} (expected integer {ACP_PROTOCOL_VERSION})",
            redact_secrets(&resp.protocol_version.to_string())
        ));
    };
    if ver != u64::from(ACP_PROTOCOL_VERSION) {
        return Err(format!(
            "unsupported ACP protocolVersion {ver} (expected {ACP_PROTOCOL_VERSION})"
        ));
    }
    Ok(ACP_PROTOCOL_VERSION)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpEnvVariable {
    pub name: String,
    pub value: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHttpHeader {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for AcpHttpHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sensitive = self.name.eq_ignore_ascii_case("authorization")
            || self.name.eq_ignore_ascii_case("proxy-authorization")
            || is_sensitive_key_name(&self.name);
        let shown = if sensitive {
            REDACTED
        } else {
            self.value.as_str()
        };
        f.debug_struct("AcpHttpHeader")
            .field("name", &self.name)
            .field("value", &shown)
            .finish()
    }
}

/// ACP v1 `McpServer` union (`stdio` has no `type` tag; `http` and `sse` carry `"type"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcpMcpServer {
    Http {
        #[serde(rename = "type")]
        transport_type: String,
        name: String,
        url: String,
        headers: Vec<AcpHttpHeader>,
    },
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: Vec<AcpEnvVariable>,
    },
}

/// Converts Impromptu [`McpMountSpec`] entries into ACP v1 `mcpServers`, enforcing the agent's
/// advertised `mcpCapabilities` (`stdio` is baseline; `http` requires `mcpCapabilities.http`).
pub fn mcp_mounts_to_acp(
    mounts: &[McpMountSpec],
    mcp_caps: &AcpMcpCapabilities,
) -> Result<Vec<AcpMcpServer>, String> {
    mcp_mounts_to_acp_with_bearer(mounts, mcp_caps, None)
}

/// Like [`mcp_mounts_to_acp`], attaching an `Authorization: Bearer <token>` header to the single
/// matching Streamable HTTP mount when `bearer` (`(mount_name, token)`) is supplied.
pub fn mcp_mounts_to_acp_with_bearer(
    mounts: &[McpMountSpec],
    mcp_caps: &AcpMcpCapabilities,
    bearer: Option<(&str, &str)>,
) -> Result<Vec<AcpMcpServer>, String> {
    let mut out = Vec::with_capacity(mounts.len());
    let mut saw_bearer_target = false;
    for mount in mounts {
        let name = mount.name.trim();
        if let Some((target, _)) = bearer {
            if name.eq_ignore_ascii_case(target) {
                if saw_bearer_target {
                    return Err(format!(
                        "duplicate MCP mount '{name}' collides with bearer-bound mount '{target}'"
                    ));
                }
                saw_bearer_target = true;
            }
        }
        if name.is_empty() {
            return Err("MCP mount name must not be empty".into());
        }
        match &mount.transport {
            McpMountTransport::Stdio { command, args } => {
                let cmd = command.trim();
                if cmd.is_empty() {
                    return Err(format!(
                        "MCP mount '{name}': stdio command must not be empty"
                    ));
                }
                out.push(AcpMcpServer::Stdio {
                    name: name.to_string(),
                    command: cmd.to_string(),
                    args: args.clone(),
                    env: Vec::new(),
                });
            }
            McpMountTransport::StreamableHttp { url } => {
                if !mcp_caps.http {
                    return Err(format!(
                        "MCP mount '{name}' requires Streamable HTTP transport, but ACP agent did not advertise mcpCapabilities.http"
                    ));
                }
                let u = url.trim();
                if !(u.starts_with("http://") || u.starts_with("https://")) {
                    return Err(format!(
                        "MCP mount '{name}': invalid HTTP URL scheme (expected http:// or https://)"
                    ));
                }
                let mut headers = Vec::new();
                if mount.has_bearer_auth {
                    if let Some((target, token)) = bearer {
                        if target == name {
                            headers.push(AcpHttpHeader {
                                name: "Authorization".into(),
                                value: format!("Bearer {token}"),
                            });
                        }
                    }
                }
                out.push(AcpMcpServer::Http {
                    transport_type: "http".into(),
                    name: name.to_string(),
                    url: u.to_string(),
                    headers,
                });
            }
            McpMountTransport::UnixSocket { .. } => {
                return Err(format!(
                    "MCP mount '{name}' uses unix_socket transport, which is not supported by ACP v1 mcpServers"
                ));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSystemPrompt {
    pub mode: String,
    pub content: Vec<AcpContentBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionRequest {
    pub cwd: String,
    pub mcp_servers: Vec<AcpMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<AcpSystemPrompt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResponse {
    pub session_id: String,
    #[serde(default)]
    pub modes: Option<Value>,
    #[serde(default)]
    pub config_options: Option<Vec<Value>>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionRequest {
    pub session_id: String,
    pub cwd: String,
    pub mcp_servers: Vec<AcpMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<AcpSystemPrompt>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LoadSessionResponse {
    pub modes: Option<Value>,
    pub config_options: Option<Vec<Value>>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionRequest {
    pub session_id: String,
    pub cwd: String,
    pub mcp_servers: Vec<AcpMcpServer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionModeRequest {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionConfigOptionRequest {
    pub session_id: String,
    pub config_id: String,
    pub value: Value,
}

// ---------------------------------------------------------------------------
// ACP v1 prompt, cancel, content blocks, and streaming session/update types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AcpContentBlock {
    Text {
        text: String,
    },
    ResourceLink {
        name: String,
        uri: String,
        #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    Audio {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    Resource {
        resource: Value,
    },
}

impl AcpContentBlock {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text.as_str()),
            Self::Resource { resource } => resource.get("text").and_then(Value::as_str),
            _ => None,
        }
    }
}

pub fn turn_input_to_acp_prompt(
    input: &TurnInput,
    system_prompt_prefix: Option<&str>,
) -> Vec<AcpContentBlock> {
    let mut blocks = Vec::with_capacity(1 + input.attachments.len());
    let prompt_text = match system_prompt_prefix
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(extra) => format!("{}\n\n[Additional Instructions]\n{extra}", input.prompt),
        None => input.prompt.clone(),
    };
    blocks.push(AcpContentBlock::Text { text: prompt_text });
    for att in &input.attachments {
        match att {
            ContentBlock::Text { text } => {
                blocks.push(AcpContentBlock::Text { text: text.clone() });
            }
            ContentBlock::FileRef { path, media_type } => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(path.as_str())
                    .to_string();
                let uri = if path.starts_with("file://") {
                    path.clone()
                } else {
                    format!("file://{path}")
                };
                blocks.push(AcpContentBlock::ResourceLink {
                    name,
                    uri,
                    mime_type: media_type.clone(),
                });
            }
            ContentBlock::BlobRef { sha256, media_type } => {
                blocks.push(AcpContentBlock::ResourceLink {
                    name: format!("blob-{sha256}"),
                    uri: format!("blob://{sha256}"),
                    mime_type: Some(media_type.clone()),
                });
            }
        }
    }
    blocks
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptRequest {
    pub session_id: String,
    pub prompt: Vec<AcpContentBlock>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpStopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    #[serde(other)]
    Other,
}

impl AcpStopReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EndTurn => "end_turn",
            Self::MaxTokens => "max_tokens",
            Self::MaxTurnRequests => "max_turn_requests",
            Self::Refusal => "refusal",
            Self::Cancelled => "cancelled",
            Self::Other => "other",
        }
    }
}

/// ACP v1 `Usage` object (`inputTokens` includes cached input; `outputTokens` includes thoughts).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpUsage {
    pub total_tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub thought_tokens: Option<u64>,
    pub cached_read_tokens: Option<u64>,
    pub cached_write_tokens: Option<u64>,
}

impl AcpUsage {
    pub fn is_populated(&self) -> bool {
        self.total_tokens.is_some()
            || self.input_tokens.is_some()
            || self.output_tokens.is_some()
            || self.thought_tokens.is_some()
            || self.cached_read_tokens.is_some()
            || self.cached_write_tokens.is_some()
    }

    /// Converts ACP inclusive token fields into Impromptu's strictly disjoint leaf buckets
    /// (`uncached_input = input - cache_read - cache_write`, `output = output - thought`).
    pub fn to_disjoint(&self) -> DisjointTokenUsage {
        let cache_read = self.cached_read_tokens.unwrap_or(0);
        let cache_write = self.cached_write_tokens.unwrap_or(0);
        let cached_total = cache_read.saturating_add(cache_write);
        let uncached_input = self
            .input_tokens
            .map(|inp| inp.saturating_sub(cached_total))
            .unwrap_or(0);
        let thinking = self.thought_tokens.unwrap_or(0);
        let output = self
            .output_tokens
            .map(|out| out.saturating_sub(thinking))
            .unwrap_or(0);
        let mut usage = DisjointTokenUsage {
            uncached_input_tokens: uncached_input,
            cache_read_tokens: cache_read,
            cache_write_5m_tokens: cache_write,
            cache_write_1h_tokens: 0,
            output_tokens: output,
            thinking_tokens: thinking,
            tool_input_tokens: 0,
            total_tokens: None,
            service_units: 0,
        };
        let computed = usage.computed_total_tokens();
        usage.total_tokens = Some(match self.total_tokens {
            Some(total) => total.max(computed),
            None => computed,
        });
        usage
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCost {
    pub amount: f64,
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResponse {
    pub stop_reason: AcpStopReason,
    #[serde(default)]
    pub usage: Option<AcpUsage>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelNotification {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    pub session_id: String,
    pub update: Value,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[serde(other)]
    Other,
}

pub const fn tool_kind_to_door(kind: Option<AcpToolKind>) -> DoorClass {
    match kind {
        Some(AcpToolKind::Read | AcpToolKind::Search | AcpToolKind::Think | AcpToolKind::Fetch) => {
            DoorClass::Read
        }
        Some(AcpToolKind::Delete | AcpToolKind::Execute) => DoorClass::OneWay,
        Some(
            AcpToolKind::Edit | AcpToolKind::Move | AcpToolKind::SwitchMode | AcpToolKind::Other,
        )
        | None => DoorClass::TwoWay,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl AcpToolCallStatus {
    pub const fn to_phase(self, is_initial: bool) -> ToolCallPhase {
        match self {
            Self::Pending => ToolCallPhase::Started,
            Self::InProgress if is_initial => ToolCallPhase::Started,
            Self::InProgress => ToolCallPhase::Progress,
            Self::Completed => ToolCallPhase::Completed,
            Self::Failed => ToolCallPhase::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDiff {
    pub path: String,
    #[serde(default)]
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpToolCallPayload {
    pub tool_call_id: String,
    pub title: Option<String>,
    pub name: Option<String>,
    pub kind: Option<AcpToolKind>,
    pub status: Option<AcpToolCallStatus>,
    pub content: Option<Vec<Value>>,
    pub locations: Option<Vec<Value>>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
}

/// Per-session cursor that converts ACP cumulative `usage_update` session counters (`cost`,
/// `cumulativeUsage`) into exact non-negative per-turn deltas across multi-turn sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionUsageCursor {
    prev_cumulative_cost_usd: Option<f64>,
    prev_cumulative_tokens: Option<DisjointTokenUsage>,
}

fn subtract_disjoint(curr: DisjointTokenUsage, prev: DisjointTokenUsage) -> DisjointTokenUsage {
    let mut delta = DisjointTokenUsage {
        uncached_input_tokens: curr
            .uncached_input_tokens
            .saturating_sub(prev.uncached_input_tokens),
        cache_read_tokens: curr
            .cache_read_tokens
            .saturating_sub(prev.cache_read_tokens),
        cache_write_5m_tokens: curr
            .cache_write_5m_tokens
            .saturating_sub(prev.cache_write_5m_tokens),
        cache_write_1h_tokens: curr
            .cache_write_1h_tokens
            .saturating_sub(prev.cache_write_1h_tokens),
        output_tokens: curr.output_tokens.saturating_sub(prev.output_tokens),
        thinking_tokens: curr.thinking_tokens.saturating_sub(prev.thinking_tokens),
        tool_input_tokens: curr
            .tool_input_tokens
            .saturating_sub(prev.tool_input_tokens),
        total_tokens: None,
        service_units: curr.service_units.saturating_sub(prev.service_units),
    };
    let computed = delta.computed_total_tokens();
    let total_diff = curr
        .effective_total_tokens()
        .saturating_sub(prev.effective_total_tokens());
    delta.total_tokens = Some(total_diff.max(computed));
    delta
}

/// Tracks per-tool-call name/kind metadata across `tool_call` and incremental `tool_call_update`
/// frames, plus streamed assistant text, usage, cost, and quota observations for the active turn.
#[derive(Debug, Default)]
pub struct TurnAccumulator {
    pub assistant_text: String,
    tools: BTreeMap<String, (String, Option<AcpToolKind>)>,
    pub token_usage: Option<DisjointTokenUsage>,
    cumulative_tokens: Option<DisjointTokenUsage>,
    pub reported_model: Option<String>,
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
    /// Direct per-turn cost from `_meta.cost` / `_meta.costUsd` (takes precedence over cumulative).
    pub turn_cost_usd: Option<f64>,
    /// Cumulative session cost from `usage_update.cost`.
    cumulative_cost_usd: Option<f64>,
    pub request_id: Option<String>,
    pub quota_pools: Vec<AcpQuotaPool>,
    pub extra_meta: Map<String, Value>,
}

impl TurnAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Maps one ACP `session/update` payload into zero or more canonical [`AgentEvent`]s while
    /// updating accumulated assistant text, tool metadata, and usage/quota metrics.
    pub fn ingest_session_update(
        &mut self,
        update: &Value,
        notification_meta: Option<&Value>,
    ) -> Vec<AgentEvent> {
        let Some(tag) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return Vec::new();
        };
        if let Some(meta) = notification_meta {
            self.ingest_meta(meta);
        }
        if let Some(meta) = update.get("_meta") {
            self.ingest_meta(meta);
        }

        match tag {
            "agent_message_chunk" => self.map_message_chunk(update, MessageRole::Assistant),
            "user_message_chunk" => self.map_message_chunk(update, MessageRole::User),
            "agent_thought_chunk" => {
                let Some((delta, item_id)) = extract_chunk_text(update) else {
                    return Vec::new();
                };
                if delta.is_empty() {
                    return Vec::new();
                }
                vec![AgentEvent::ThoughtDelta { delta, item_id }]
            }
            "tool_call" => self.map_tool_call(update, true),
            "tool_call_update" => self.map_tool_call(update, false),
            "usage_update" => {
                self.ingest_usage_update(update);
                Vec::new()
            }
            "token_usage" => {
                self.ingest_token_usage_update(update);
                Vec::new()
            }
            "subagent_update" => map_subagent_update(update).into_iter().collect(),
            "compaction_update" => map_compaction_update(update).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    fn map_message_chunk(&mut self, update: &Value, role: MessageRole) -> Vec<AgentEvent> {
        let Some((delta, item_id)) = extract_chunk_text(update) else {
            return Vec::new();
        };
        if delta.is_empty() {
            return Vec::new();
        }
        if role == MessageRole::Assistant {
            self.assistant_text.push_str(&delta);
        }
        vec![AgentEvent::MessageDelta {
            role,
            delta,
            item_id,
        }]
    }

    fn map_tool_call(&mut self, update: &Value, is_initial: bool) -> Vec<AgentEvent> {
        let Ok(tc) = serde_json::from_value::<AcpToolCallPayload>(update.clone()) else {
            return Vec::new();
        };
        let call_id = tc.tool_call_id.trim().to_string();
        if call_id.is_empty() {
            return Vec::new();
        }
        let prev = self.tools.get(&call_id).cloned();
        let tool_name = tc
            .name
            .as_deref()
            .or(tc.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| prev.as_ref().map(|(n, _)| n.clone()))
            .unwrap_or_else(|| "acp_tool".into());
        let kind = tc.kind.or_else(|| prev.as_ref().and_then(|(_, k)| *k));
        self.tools
            .insert(call_id.clone(), (tool_name.clone(), kind));

        let phase = match tc.status {
            Some(st) => st.to_phase(is_initial),
            None if is_initial => ToolCallPhase::Started,
            None => ToolCallPhase::Progress,
        };
        let door = Some(tool_kind_to_door(kind));
        let input = tc.raw_input.as_ref().map(redact_json);

        let mut diffs = Vec::new();
        let mut content_texts = Vec::new();
        if let Some(items) = &tc.content {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("diff") => {
                        if let Ok(d) = serde_json::from_value::<AcpDiff>(item.clone()) {
                            diffs.push(d);
                        }
                    }
                    Some("content") => {
                        if let Some(cb) = item
                            .get("content")
                            .and_then(|v| serde_json::from_value::<AcpContentBlock>(v.clone()).ok())
                        {
                            if let Some(t) = cb.as_text() {
                                if !t.is_empty() {
                                    content_texts.push(t.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let output = tc.raw_output.as_ref().map(redact_json).or_else(|| {
            (!content_texts.is_empty())
                .then(|| Value::String(redact_secrets(&content_texts.join("\n"))))
        });

        let mut events = vec![AgentEvent::ToolCall {
            call_id,
            tool_name,
            phase,
            door,
            input,
            output,
            is_error: phase == ToolCallPhase::Failed,
        }];

        if !diffs.is_empty() {
            events.push(diffs_to_event(&diffs));
        }
        events
    }

    fn ingest_usage_update(&mut self, update: &Value) {
        if let Some(used) = update.get("used").and_then(Value::as_u64) {
            self.context_used = Some(used);
        }
        if let Some(size) = update.get("size").and_then(Value::as_u64) {
            self.context_size = Some(size);
        }
        if let Some(cost_val) = update.get("cost") {
            self.ingest_cost_value(cost_val, true);
        }
        if let Some(cum) = update.get("cumulativeUsage") {
            if let Ok(u) = serde_json::from_value::<AcpUsage>(cum.clone()) {
                if u.is_populated() {
                    self.cumulative_tokens = Some(u.to_disjoint());
                }
            }
        }
    }

    fn ingest_token_usage_update(&mut self, update: &Value) {
        if let Some(model) = update
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.reported_model = Some(model.to_string());
        }
        if let Some(usage_val) = update.get("usage") {
            if let Ok(u) = serde_json::from_value::<AcpUsage>(usage_val.clone()) {
                if u.is_populated() {
                    let delta = u.to_disjoint();
                    match &mut self.token_usage {
                        Some(acc) => acc.accumulate(&delta),
                        None => self.token_usage = Some(delta),
                    }
                }
            }
        }
    }

    pub fn ingest_prompt_response(&mut self, resp: &PromptResponse) {
        if let Some(u) = &resp.usage {
            if u.is_populated() {
                // `PromptResponse.usage` is authoritative for the whole turn (replaces partial stream).
                self.token_usage = Some(u.to_disjoint());
            }
        }
        if let Some(meta) = &resp.meta {
            self.ingest_meta(meta);
        }
    }

    pub fn ingest_quota_status(&mut self, payload: &Value) {
        if let Some(pools) = payload
            .get("pools")
            .and_then(Value::as_array)
            .and_then(|arr| {
                let parsed: Vec<AcpQuotaPool> = arr
                    .iter()
                    .filter_map(|v| serde_json::from_value::<AcpQuotaPool>(v.clone()).ok())
                    .collect();
                (!parsed.is_empty()).then_some(parsed)
            })
        {
            self.quota_pools = pools;
        }
    }

    fn ingest_meta(&mut self, meta: &Value) {
        let Some(obj) = meta.as_object() else {
            return;
        };
        if let Some(u) = obj.get("usage") {
            self.ingest_acp_usage_value(u, self.token_usage.is_none());
        }
        if let Some(cost) = obj.get("cost") {
            self.ingest_cost_value(cost, false);
        } else if let Some(usd) = obj
            .get("costUsd")
            .or_else(|| obj.get("cost_usd"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.turn_cost_usd = Some(usd);
        }
        if let Some(model) = obj
            .get("model")
            .or_else(|| obj.get("modelId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.reported_model = Some(model.to_string());
        }
        if let Some(req_id) = obj
            .get("requestId")
            .or_else(|| obj.get("request_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.request_id = Some(req_id.to_string());
        }
        if let Some(q) = obj.get("quota") {
            self.ingest_quota_status(q);
        }
    }

    fn ingest_cost_value(&mut self, val: &Value, is_cumulative: bool) {
        if let Ok(c) = serde_json::from_value::<AcpCost>(val.clone()) {
            if c.amount.is_finite() && c.amount >= 0.0 && c.currency.eq_ignore_ascii_case("USD") {
                if is_cumulative {
                    self.cumulative_cost_usd = Some(c.amount);
                } else {
                    self.turn_cost_usd = Some(c.amount);
                }
            } else if c.amount.is_finite() && c.amount >= 0.0 {
                self.extra_meta
                    .insert("reported_cost_amount".into(), json!(c.amount));
                self.extra_meta.insert(
                    "reported_cost_currency".into(),
                    Value::String(redact_secrets(&c.currency)),
                );
            }
        }
    }

    fn ingest_acp_usage_value(&mut self, val: &Value, overwrite: bool) {
        if !overwrite && self.token_usage.is_some() {
            return;
        }
        if let Ok(u) = serde_json::from_value::<AcpUsage>(val.clone()) {
            if u.is_populated() {
                self.token_usage = Some(u.to_disjoint());
            }
        }
    }

    /// Builds a unified [`AgentUsageReport`] for canonical usage ingestion whenever the
    /// turn observed any ACP token, context-window, cost, rate-limit, or quota telemetry (never
    /// fabricates token counts when a server omits usage, and converts cumulative session
    /// `usage_update` counters into non-negative per-turn deltas via `cursor`).
    pub fn build_usage_report(
        &self,
        params: &UsageReportInput<'_>,
        cursor: &mut SessionUsageCursor,
    ) -> Option<AgentUsageReport> {
        let resolved_tokens = match (self.token_usage, self.cumulative_tokens) {
            (Some(turn), Some(cum)) => {
                cursor.prev_cumulative_tokens = Some(cum);
                Some(turn)
            }
            (Some(turn), None) => Some(turn),
            (None, Some(cum)) => {
                let delta = match cursor.prev_cumulative_tokens {
                    Some(prev) => subtract_disjoint(cum, prev),
                    None => cum,
                };
                cursor.prev_cumulative_tokens = Some(cum);
                Some(delta)
            }
            (None, None) => None,
        };

        let resolved_cost_usd = match (self.turn_cost_usd, self.cumulative_cost_usd) {
            (Some(turn), Some(cum)) => {
                cursor.prev_cumulative_cost_usd = Some(cum);
                Some(turn)
            }
            (Some(turn), None) => Some(turn),
            (None, Some(cum)) => {
                let delta = match cursor.prev_cumulative_cost_usd {
                    Some(prev) => (cum - prev).max(0.0),
                    None => cum,
                };
                cursor.prev_cumulative_cost_usd = Some(cum);
                Some(delta)
            }
            (None, None) => None,
        };

        let has_signal = resolved_tokens.is_some()
            || self.context_used.is_some()
            || resolved_cost_usd.is_some()
            || !self.quota_pools.is_empty()
            || params.rate_limited;
        if !has_signal {
            return None;
        }

        // Never copy `context_used` (a cumulative context-window occupancy gauge) into per-turn
        // `tokens.total_tokens`, which would over-count across multi-turn sessions; record it in
        // `extra.context_used_tokens` instead.
        let tokens = resolved_tokens.unwrap_or_default();

        let context_tier = if tokens.input_tokens() > LONG_CONTEXT_INPUT_THRESHOLD
            || self
                .context_used
                .is_some_and(|u| u > LONG_CONTEXT_INPUT_THRESHOLD)
        {
            UsageContextTier::LongContext
        } else if resolved_tokens.is_some() || self.context_used.is_some() {
            UsageContextTier::Standard
        } else {
            UsageContextTier::Unknown
        };

        let cost = match (resolved_cost_usd, params.credential) {
            (Some(usd), CredentialBinding::Subscription { .. }) => UsageCost {
                billed_usd: None,
                shadow_usd: Some(usd),
                cost_source: UsageCostSource::SubscriptionShadow,
            },
            (
                Some(usd),
                CredentialBinding::ApiKey { .. } | CredentialBinding::Enterprise { .. },
            ) => UsageCost {
                billed_usd: Some(usd),
                shadow_usd: None,
                cost_source: UsageCostSource::RuntimeReported,
            },
            (None, _) => UsageCost::default(),
        };

        let model = self
            .reported_model
            .as_deref()
            .or(params.model_hint)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(params.preset_id)
            .to_string();

        let (quota_profiles, quota_snapshots) = map_quota_pools(
            &self.quota_pools,
            params.runtime_id,
            params.provider_family,
            params.credential,
            params.ts_ms,
        );

        let mut extra = self.extra_meta.clone();
        extra.insert(
            "acp_preset".into(),
            Value::String(params.preset_id.to_string()),
        );
        if let Some(used) = self.context_used {
            extra.insert("context_used_tokens".into(), json!(used));
        }
        if let Some(size) = self.context_size {
            extra.insert("context_size_tokens".into(), json!(size));
        }

        Some(AgentUsageReport {
            provider_family: params.provider_family.to_string(),
            model,
            credential: params.credential.clone(),
            tokens,
            cost,
            call: UsageCallOutcome {
                duration_ms: params.duration_ms,
                status_code: params.rate_limited.then_some(429),
                rate_limited: params.rate_limited,
                retry_after_ms: params.retry_after_ms,
            },
            source_kind: UsageSourceKind::LiveTurn,
            context_tier,
            fast_mode: false,
            dedup_key: None,
            request_id: self.request_id.clone(),
            quota_profiles,
            quota_snapshots,
            extra: redact_json(&Value::Object(extra)),
        })
    }
}

pub struct UsageReportInput<'a> {
    pub runtime_id: &'a str,
    pub preset_id: &'a str,
    pub provider_family: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub model_hint: Option<&'a str>,
    pub credential: &'a CredentialBinding,
    pub duration_ms: u64,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
    pub ts_ms: i64,
}

// ---------------------------------------------------------------------------
// Unstable ACP `quota/{status,status_update}` -> QuotaProfile / QuotaSnapshot
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpQuotaPool {
    pub pool_id: String,
    pub label: Option<String>,
    pub meters: Vec<AcpQuotaMeter>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpQuotaMeter {
    pub meter_id: String,
    pub label: Option<String>,
    pub used_percent: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub unit: Option<String>,
    pub window_ms: Option<i64>,
    pub resets_at_ms: Option<i64>,
}

pub fn map_quota_pools(
    pools: &[AcpQuotaPool],
    runtime_id: &str,
    provider_family: &str,
    credential: &CredentialBinding,
    ts_ms: i64,
) -> (Vec<QuotaProfile>, Vec<QuotaSnapshot>) {
    if pools.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let primary_bucket = effective_bucket_key(provider_family, runtime_id, credential).ok();
    let sharing_scope = match credential {
        CredentialBinding::Subscription { .. } => SharingScope::Isolated,
        CredentialBinding::ApiKey { .. } => SharingScope::SharedUser,
        CredentialBinding::Enterprise { .. } => SharingScope::SharedPool,
    };
    let ts_nonneg = ts_ms.max(0);
    let mut profiles = Vec::new();
    let mut snapshots = Vec::new();

    for (idx, pool) in pools.iter().enumerate() {
        let bucket_key = if idx == 0 {
            primary_bucket
                .clone()
                .unwrap_or_else(|| fallback_pool_bucket(provider_family, runtime_id, &pool.pool_id))
        } else {
            fallback_pool_bucket(provider_family, runtime_id, &pool.pool_id)
        };
        let mut constraints = Vec::with_capacity(pool.meters.len());
        for meter in &pool.meters {
            let cid = validate_identifier_slug("meter_id", &meter.meter_id)
                .unwrap_or_else(|_| "rolling".into());
            let limit_units = meter.limit.filter(|v| v.is_finite() && *v > 0.0);
            let remaining_units = meter
                .remaining
                .filter(|v| v.is_finite() && *v >= 0.0)
                .or_else(|| match (limit_units, meter.used) {
                    (Some(lim), Some(used)) if used.is_finite() && used >= 0.0 => {
                        Some((lim - used).max(0.0))
                    }
                    _ => None,
                });
            let remaining_fraction = meter
                .used_percent
                .filter(|p| p.is_finite())
                .map(|p| (1.0 - p / 100.0).clamp(0.0, 1.0))
                .or_else(|| match (remaining_units, limit_units) {
                    (Some(rem), Some(lim)) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
                    _ => None,
                });
            let unit = meter
                .unit
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("tokens")
                .to_string();
            let window_ms = meter.window_ms.filter(|w| *w > 0).unwrap_or(18_000_000);
            constraints.push(QuotaConstraint::RollingBudget {
                id: cid.clone(),
                window_ms,
                unit,
                remaining_fraction,
                remaining_units,
                limit_units,
                reset_at_ms: meter.resets_at_ms,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: Vec::new(),
            });
            snapshots.push(QuotaSnapshot {
                id: QuotaSnapshot::canonical_id(&bucket_key, &cid, ts_nonneg),
                bucket_key: bucket_key.clone(),
                constraint_id: cid,
                ts_ms: ts_nonneg,
                remaining_fraction,
                remaining_units,
                limit_units,
                reset_at_ms: meter.resets_at_ms,
                ..QuotaSnapshot::default()
            });
        }

        let profile = QuotaProfile {
            bucket_key: bucket_key.clone(),
            display_name: pool
                .label
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| pool.pool_id.clone()),
            pool_kind: QuotaPoolKind::Account,
            sharing_scope,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms: ts_nonneg,
            errors_429_tracked: true,
            constraints,
            ..QuotaProfile::default()
        };
        if let Ok(norm) = profile.normalized() {
            profiles.push(norm);
        }
    }

    (profiles, snapshots)
}

fn fallback_pool_bucket(provider_family: &str, runtime_id: &str, pool_id: &str) -> String {
    let slug = validate_identifier_slug("pool_id", pool_id).unwrap_or_else(|_| "default".into());
    canonical_quota_bucket_key(provider_family, runtime_id, &slug)
}

// ---------------------------------------------------------------------------
// ACP `session/request_permission` & `elicitation/create` bidirectional mapping
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionRequest {
    pub session_id: String,
    pub tool_call: AcpToolCallPayload,
    pub options: Vec<PermissionOption>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RequestPermissionOutcome {
    Cancelled,
    #[serde(rename_all = "camelCase")]
    Selected {
        option_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionResponse {
    pub outcome: RequestPermissionOutcome,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

impl RequestPermissionResponse {
    pub const fn cancelled() -> Self {
        Self {
            outcome: RequestPermissionOutcome::Cancelled,
            meta: None,
        }
    }
}

/// Prefix used by ACP servers that expose MCP tools as `mcp__<server>__<tool>`.
const MCP_QUALIFIED_TOOL_PREFIX: &str = "mcp__";
/// Wrapper tool name used by ACP servers (such as `agy`) that dispatch MCP calls via
/// `rawInput` `{ ServerName, ToolName, Arguments }`.
const MCP_WRAPPER_TOOL_NAME: &str = "call_mcp_tool";
const MCP_SERVER_INPUT_KEYS: &[&str] = &["ServerName", "serverName", "server_name"];
const MCP_TOOL_INPUT_KEYS: &[&str] = &["ToolName", "toolName", "tool_name"];

/// Per-session anti-recursion single-gate policy (`specs/agent-runtimes.md`) for calls targeting
/// the coordinator-mounted loopback bearer MCP bridge, which authorizes each call once inside
/// Impromptu's MCP bridge using the tool's real `DoorClass` and `AgentToolPolicy`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SingleGateMcpPolicy {
    pub servers: BTreeSet<String>,
    pub denied_tools: BTreeSet<String>,
    pub always_ask_tools: BTreeSet<String>,
}

/// Outcome of evaluating an ACP `session/request_permission` tool call against
/// [`SingleGateMcpPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingleGateMcpDecision {
    /// Target is a verified single-gate loopback MCP mount not blocked by `denied_tools` or
    /// `always_ask_tools`; the caller may reply with `allow_once` only (never `allow_always`).
    AllowOnce,
    /// Target is a verified single-gate loopback MCP mount explicitly listed in `denied_tools`.
    Deny { tool_name: String },
    /// Not eligible for single-gate bypass; forward to the normal host permission flow.
    Forward,
}

fn extract_unique_exact_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for key in keys {
        let Some(val) = obj.get(*key) else {
            continue;
        };
        let s = val.as_str()?;
        if s.is_empty() || s != s.trim() {
            return None;
        }
        if let Some(prev) = found {
            if prev != s {
                return None;
            }
        } else {
            found = Some(s);
        }
    }
    found
}

/// Extracts `(server, tool)` from an ACP tool call's explicit `name` (never `title`).
///
/// Recognizes `mcp__<server>__<tool>` and `call_mcp_tool` with unambiguous `ServerName`/`ToolName`
/// (or camelCase/snake_case equivalents) in `raw_input`. Fails closed (`None`) on missing, empty,
/// whitespace-padded, non-string, conflicting, or ambiguous (`__` inside qualified `tool`) fields.
pub fn extract_mcp_tool_target(tool_call: &AcpToolCallPayload) -> Option<(&str, &str)> {
    let raw_name = tool_call.name.as_deref()?;
    if raw_name.is_empty() || raw_name != raw_name.trim() {
        return None;
    }
    if let Some(rest) = raw_name.strip_prefix(MCP_QUALIFIED_TOOL_PREFIX) {
        let (server, tool) = rest.split_once("__")?;
        if server.is_empty()
            || tool.is_empty()
            || server != server.trim()
            || tool != tool.trim()
            || tool.contains("__")
        {
            return None;
        }
        return Some((server, tool));
    }
    if raw_name == MCP_WRAPPER_TOOL_NAME {
        let obj = tool_call.raw_input.as_ref()?.as_object()?;
        let server = extract_unique_exact_str(obj, MCP_SERVER_INPUT_KEYS)?;
        let tool = extract_unique_exact_str(obj, MCP_TOOL_INPUT_KEYS)?;
        return Some((server, tool));
    }
    None
}

impl SingleGateMcpPolicy {
    /// Evaluates whether `tool_call` targets a mounted single-gate loopback MCP server.
    pub fn evaluate(&self, tool_call: &AcpToolCallPayload) -> SingleGateMcpDecision {
        if self.servers.is_empty() {
            return SingleGateMcpDecision::Forward;
        }
        let Some(raw_name) = tool_call
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return SingleGateMcpDecision::Forward;
        };
        let Some((server, tool)) = extract_mcp_tool_target(tool_call) else {
            return SingleGateMcpDecision::Forward;
        };
        if !self.servers.contains(server) {
            return SingleGateMcpDecision::Forward;
        }
        let qualified = format!("{MCP_QUALIFIED_TOOL_PREFIX}{server}__{tool}");
        let matches_set = |set: &BTreeSet<String>| {
            set.contains(raw_name) || set.contains(&qualified) || set.contains(tool)
        };
        if matches_set(&self.denied_tools) {
            return SingleGateMcpDecision::Deny {
                tool_name: qualified,
            };
        }
        if matches_set(&self.always_ask_tools) {
            return SingleGateMcpDecision::Forward;
        }
        SingleGateMcpDecision::AllowOnce
    }
}

/// Converts an ACP `session/request_permission` call into an Impromptu [`InteractionRequest`]
/// with scrubbed preview data and `DoorClass` derived from ACP `ToolKind`.
pub fn permission_request_to_interaction(
    interaction_id: String,
    req: &RequestPermissionRequest,
    timeout_ms: u64,
) -> InteractionRequest {
    let tool_name = req
        .tool_call
        .name
        .as_deref()
        .or(req.tool_call.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("acp_tool")
        .to_string();
    let title = req
        .tool_call
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets)
        .unwrap_or_else(|| format!("Approve {tool_name}"));
    let door = tool_kind_to_door(req.tool_call.kind);
    let scope = req
        .tool_call
        .locations
        .as_ref()
        .and_then(|locs| locs.first())
        .and_then(|loc| loc.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);
    let input_preview = req
        .tool_call
        .raw_input
        .as_ref()
        .map(redact_json)
        .unwrap_or_else(|| Value::Object(Map::new()));

    InteractionRequest {
        interaction_id,
        title,
        payload: InteractionPayload::Permission {
            tool_name,
            door,
            scope,
            input_preview,
            reason: None,
        },
        timeout_ms: Some(timeout_ms),
    }
}

/// Selects the ACP [`RequestPermissionOutcome`] corresponding to a host [`InteractionDecision`].
///
/// Strictly fail-closed: `Deny`/`Decline` never fall back to an allow option (if the server
/// offered zero reject options, returns `Cancelled`), and `Cancel`/`Timeout` always emit ACP
/// `{"outcome": "cancelled"}`.
pub fn select_permission_outcome(
    options: &[PermissionOption],
    decision: &InteractionDecision,
) -> RequestPermissionOutcome {
    let pick = |preferred: PermissionOptionKind, fallback: PermissionOptionKind| {
        options
            .iter()
            .find(|o| o.kind == preferred)
            .or_else(|| options.iter().find(|o| o.kind == fallback))
            .map(|o| RequestPermissionOutcome::Selected {
                option_id: o.option_id.clone(),
            })
            .unwrap_or(RequestPermissionOutcome::Cancelled)
    };

    match decision.verdict {
        // Never escalate a one-shot `AllowOnce` into persistent `allow_always`; fail closed if the
        // server omitted an `allow_once` option.
        InteractionVerdict::AllowOnce | InteractionVerdict::Accept | InteractionVerdict::Answer => {
            options
                .iter()
                .find(|o| o.kind == PermissionOptionKind::AllowOnce)
                .map(|o| RequestPermissionOutcome::Selected {
                    option_id: o.option_id.clone(),
                })
                .unwrap_or(RequestPermissionOutcome::Cancelled)
        }
        // `AlwaysAllow` may safely narrow to `allow_once` when persistent allow is not offered.
        InteractionVerdict::AlwaysAllow => pick(
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::AllowOnce,
        ),
        InteractionVerdict::Deny | InteractionVerdict::Decline => pick(
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ),
        InteractionVerdict::Cancel | InteractionVerdict::Timeout => {
            RequestPermissionOutcome::Cancelled
        }
    }
}

fn decision_reason_meta(decision: &InteractionDecision) -> Option<Value> {
    let reason = decision
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(json!({ "reason": redact_secrets(reason) }))
}

/// Builds the full ACP [`RequestPermissionResponse`] for a host [`InteractionDecision`],
/// forwarding non-empty user guidance/notes (redacted) via ACP's optional `_meta.reason`
/// extension while omitting `_meta` when no reason is present.
pub fn permission_decision_to_response(
    options: &[PermissionOption],
    decision: &InteractionDecision,
) -> RequestPermissionResponse {
    RequestPermissionResponse {
        outcome: select_permission_outcome(options, decision),
        meta: decision_reason_meta(decision),
    }
}

/// Maps an ACP `elicitation/create` call into [`InteractionRequest`].
pub fn elicitation_request_to_interaction(
    interaction_id: String,
    params: &Value,
    timeout_ms: u64,
) -> InteractionRequest {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(redact_secrets)
        .unwrap_or_else(|| "ACP elicitation requested".into());
    let server_name = params
        .get("serverName")
        .or_else(|| params.get("server"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("acp")
        .to_string();
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .map(str::to_string);
    let mode = if params.get("mode").and_then(Value::as_str) == Some("url") || url.is_some() {
        ElicitationMode::Url
    } else {
        ElicitationMode::Form
    };
    let requested_schema = params
        .get("requestedSchema")
        .or_else(|| params.get("schema"))
        .cloned();
    InteractionRequest {
        interaction_id,
        title: format!("Input requested by {server_name}"),
        payload: InteractionPayload::Elicitation {
            server_name,
            message,
            mode,
            requested_schema,
            url,
        },
        timeout_ms: Some(timeout_ms),
    }
}

pub fn elicitation_decision_to_response(decision: &InteractionDecision) -> Value {
    let mut obj = Map::new();
    match decision.verdict {
        InteractionVerdict::Accept
        | InteractionVerdict::AllowOnce
        | InteractionVerdict::AlwaysAllow => {
            obj.insert("action".into(), Value::String("accept".into()));
            if let Some(content) = &decision.content {
                obj.insert("content".into(), content.clone());
            }
            if let Some(meta) = decision_reason_meta(decision) {
                obj.insert("_meta".into(), meta);
            }
        }
        InteractionVerdict::Decline | InteractionVerdict::Deny => {
            obj.insert("action".into(), Value::String("decline".into()));
            if let Some(meta) = decision_reason_meta(decision) {
                obj.insert("_meta".into(), meta);
            }
        }
        InteractionVerdict::Cancel | InteractionVerdict::Timeout | InteractionVerdict::Answer => {
            obj.insert("action".into(), Value::String("cancel".into()));
        }
    }
    Value::Object(obj)
}

// ---------------------------------------------------------------------------
// Error classification & helper translators
// ---------------------------------------------------------------------------

/// Classifies an ACP [`AcpRpcError`] into a canonical [`TurnFailure`] (preserving non-retryable
/// `AuthRequired`, `BillingExhausted`, and `QuotaBlocked` invariants and scrubbing secrets).
pub fn classify_acp_error(err: &AcpRpcError) -> (TurnFailure, Option<u64>) {
    let scrubbed = redact_secrets(&err.message);
    let lower = scrubbed.to_ascii_lowercase();
    let retry_after_ms = err.data.as_ref().and_then(|d| {
        d.get("retryAfterMs")
            .or_else(|| d.get("retry_after_ms"))
            .and_then(Value::as_u64)
    });
    let data_code = err
        .data
        .as_ref()
        .and_then(|d| d.get("code").or_else(|| d.get("reason")))
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);

    let code = if err.code == ACP_ERR_AUTH_REQUIRED
        || matches!(
            data_code.as_deref(),
            Some("auth_required" | "unauthenticated")
        )
        || lower.contains("auth_required")
        || lower.contains("authentication required")
    {
        TurnFailureCode::AuthRequired
    } else if matches!(
        data_code.as_deref(),
        Some("billing_exhausted" | "insufficient_credits")
    ) || lower.contains("insufficient credits")
        || lower.contains("billing")
    {
        TurnFailureCode::BillingExhausted
    } else if matches!(
        data_code.as_deref(),
        Some("rate_limited" | "quota_exceeded" | "quota_blocked")
    ) || lower.contains("rate limit")
        || lower.contains("quota exceeded")
        || lower.contains("429")
    {
        TurnFailureCode::QuotaBlocked
    } else if matches!(data_code.as_deref(), Some("context_overflow"))
        || lower.contains("context length")
        || lower.contains("context window")
    {
        TurnFailureCode::ContextOverflow
    } else {
        TurnFailureCode::RuntimeError
    };

    (
        TurnFailure::new(code, scrubbed).normalized(),
        retry_after_ms,
    )
}

fn extract_chunk_text(update: &Value) -> Option<(String, Option<String>)> {
    let block: AcpContentBlock = serde_json::from_value(update.get("content")?.clone()).ok()?;
    let text = block.as_text()?.to_string();
    let item_id = update
        .get("messageId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((text, item_id))
}

fn diffs_to_event(diffs: &[AcpDiff]) -> AgentEvent {
    let mut files = Vec::with_capacity(diffs.len());
    let mut patch_sections = Vec::with_capacity(diffs.len());

    for d in diffs {
        let old = d.old_text.as_deref().unwrap_or("");
        let new = d.new_text.as_str();
        let status = match (d.old_text.is_none(), old.is_empty(), new.is_empty()) {
            (true, _, false) => DiffFileStatus::Added,
            (false, false, true) => DiffFileStatus::Deleted,
            _ => DiffFileStatus::Modified,
        };
        let (additions, deletions, hunk) = summarize_text_diff(&d.path, old, new);
        files.push(DiffFileSummary {
            path: d.path.clone(),
            status,
            additions,
            deletions,
        });
        if !hunk.is_empty() {
            patch_sections.push(hunk);
        }
    }

    AgentEvent::DiffUpdated {
        files,
        unified_diff: (!patch_sections.is_empty())
            .then(|| redact_secrets(&patch_sections.join("\n"))),
        checkpoint_id: None,
    }
}

fn summarize_text_diff(path: &str, old: &str, new: &str) -> (u32, u32, String) {
    let old_lines: Vec<&str> = if old.is_empty() {
        Vec::new()
    } else {
        old.lines().collect()
    };
    let new_lines: Vec<&str> = if new.is_empty() {
        Vec::new()
    } else {
        new.lines().collect()
    };
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed = &old_lines[prefix..old_lines.len() - suffix];
    let added = &new_lines[prefix..new_lines.len() - suffix];
    if removed.is_empty() && added.is_empty() {
        return (0, 0, String::new());
    }
    let common = bounded_lcs_len(removed, added);
    let deletions = u32::try_from(removed.len().saturating_sub(common)).unwrap_or(u32::MAX);
    let additions = u32::try_from(added.len().saturating_sub(common)).unwrap_or(u32::MAX);
    let mut out = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@",
        prefix + 1,
        removed.len(),
        prefix + 1,
        added.len()
    );
    for l in removed {
        out.push_str("\n-");
        out.push_str(l);
    }
    for l in added {
        out.push_str("\n+");
        out.push_str(l);
    }
    (additions, deletions, out)
}

/// Computes exact line LCS length on bounded middle slices (`<= 65_536` cells) so multi-hunk
/// whole-file ACP `Diff` payloads report accurate `additions`/`deletions` without quadratic blowup.
fn bounded_lcs_len(a: &[&str], b: &[&str]) -> usize {
    const MAX_CELLS: usize = 65_536;
    if a.is_empty() || b.is_empty() || a.len().saturating_mul(b.len()) > MAX_CELLS {
        return 0;
    }
    let mut prev = vec![0usize; b.len() + 1];
    let mut curr = vec![0usize; b.len() + 1];
    for &al in a {
        for (j, &bl) in b.iter().enumerate() {
            curr[j + 1] = if al == bl {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn map_subagent_update(update: &Value) -> Option<AgentEvent> {
    let subagent_id = update
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let status = match update.get("state").and_then(Value::as_str) {
        Some("spawned" | "pending" | "starting") => SubagentStatus::Spawned,
        Some("completed" | "done" | "succeeded") => SubagentStatus::Completed,
        Some("failed" | "error") => SubagentStatus::Failed,
        Some("cancelled" | "canceled") => SubagentStatus::Cancelled,
        _ => SubagentStatus::Running,
    };
    let name = update
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);
    let summary = update
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);
    Some(AgentEvent::SubagentUpdated {
        subagent_id,
        status,
        name,
        summary,
    })
}

fn map_compaction_update(update: &Value) -> Option<AgentEvent> {
    let phase = match update.get("status").and_then(Value::as_str) {
        Some("started" | "in_progress") => HookPhase::Started,
        Some("failed" | "error") => HookPhase::Failed,
        Some("completed" | "done") => HookPhase::Completed,
        _ => return None,
    };
    let detail = update
        .get("trigger")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);
    Some(AgentEvent::HookFired {
        hook_name: "acp.compaction".into(),
        phase,
        stop_hook_active: false,
        blocked: false,
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_and_elicitation_responses_forward_redacted_reason_meta() {
        let secret = format!("{}{}", "sk-", "ant-api03-fixture0123456789abcdefghij");
        let options = vec![
            PermissionOption {
                option_id: "allow".into(),
                name: "Allow once".into(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                option_id: "reject".into(),
                name: "Reject".into(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ];

        let plain = permission_decision_to_response(&options, &InteractionDecision::allow_once("i1"));
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })
        );

        let deny = InteractionDecision::deny("i2", format!("  use staging instead of {secret}  "));
        let deny_val = serde_json::to_value(permission_decision_to_response(&options, &deny)).unwrap();
        assert_eq!(deny_val["outcome"], json!({ "outcome": "selected", "optionId": "reject" }));
        let reason = deny_val["_meta"]["reason"].as_str().unwrap();
        assert!(reason.starts_with("use staging instead of "));
        assert!(!reason.contains(&secret));

        let blank_decline = elicitation_decision_to_response(&InteractionDecision::decline(
            "i3",
            Some("   ".into()),
        ));
        assert_eq!(blank_decline, json!({ "action": "decline" }));

        let guided_decline = elicitation_decision_to_response(&InteractionDecision::decline(
            "i4",
            Some(format!("skip and drop {secret}")),
        ));
        assert_eq!(guided_decline["action"], "decline");
        let el_reason = guided_decline["_meta"]["reason"].as_str().unwrap();
        assert!(el_reason.starts_with("skip and drop "));
        assert!(!el_reason.contains(&secret));

        let mut accept = InteractionDecision::accept("i5", Some(json!({ "q1": "a" })));
        accept.reason = Some("prefer minimal".into());
        assert_eq!(
            elicitation_decision_to_response(&accept),
            json!({
                "action": "accept",
                "content": { "q1": "a" },
                "_meta": { "reason": "prefer minimal" }
            })
        );
    }
}
