//! Pure `codex app-server` v2 JSON-RPC 2.0 wire types, request builders, server-initiated
//! interaction translators, and streaming notification -> [`impromptu_core::agent::wire::AgentEvent`]
//! projection (with `core::redact` scrubbing at every boundary).

use crate::config::{build_session_config_overrides, CodexReasoningEffort, CodexRuntimeConfig};
use impromptu_core::agent::wire::{
    AgentEvent, ContentBlock, DiffFileStatus, DiffFileSummary, DoorClass, ElicitationMode,
    HookPhase, InteractionDecision, InteractionPayload, InteractionRequest, InteractionVerdict,
    McpMountSpec, MessageRole, QuestionOption, QuestionPrompt, SubagentStatus, ToolCallPhase,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput,
};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcId, JSONRPC_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

// Client -> `codex app-server` JSON-RPC 2.0 methods & notifications.
pub const METHOD_CODEX_INITIALIZE: &str = "initialize";
pub const NOTIFY_CODEX_INITIALIZED: &str = "initialized";
pub const METHOD_CODEX_THREAD_START: &str = "thread/start";
pub const METHOD_CODEX_THREAD_RESUME: &str = "thread/resume";
pub const METHOD_CODEX_THREAD_FORK: &str = "thread/fork";
pub const METHOD_CODEX_THREAD_ROLLBACK: &str = "thread/rollback";
pub const METHOD_CODEX_THREAD_UNSUBSCRIBE: &str = "thread/unsubscribe";
pub const METHOD_CODEX_TURN_START: &str = "turn/start";
pub const METHOD_CODEX_TURN_STEER: &str = "turn/steer";
pub const METHOD_CODEX_TURN_INTERRUPT: &str = "turn/interrupt";
pub const METHOD_CODEX_ACCOUNT_READ: &str = "account/read";
pub const METHOD_CODEX_RATE_LIMITS_READ: &str = "account/rateLimits/read";

// `codex app-server` -> Client notifications.
pub const NOTIFY_THREAD_STARTED: &str = "thread/started";
pub const NOTIFY_TURN_STARTED: &str = "turn/started";
pub const NOTIFY_TURN_COMPLETED: &str = "turn/completed";
pub const NOTIFY_TURN_DIFF_UPDATED: &str = "turn/diff/updated";
pub const NOTIFY_ITEM_STARTED: &str = "item/started";
pub const NOTIFY_ITEM_COMPLETED: &str = "item/completed";
pub const NOTIFY_AGENT_MESSAGE_DELTA: &str = "item/agentMessage/delta";
pub const NOTIFY_REASONING_SUMMARY_DELTA: &str = "item/reasoning/summaryTextDelta";
pub const NOTIFY_REASONING_TEXT_DELTA: &str = "item/reasoning/textDelta";
pub const NOTIFY_COMMAND_OUTPUT_DELTA: &str = "item/commandExecution/outputDelta";
pub const NOTIFY_FILE_CHANGE_OUTPUT_DELTA: &str = "item/fileChange/outputDelta";
pub const NOTIFY_MCP_PROGRESS: &str = "item/mcpToolCall/progress";
pub const NOTIFY_HOOK_STARTED: &str = "hook/started";
pub const NOTIFY_HOOK_COMPLETED: &str = "hook/completed";
pub const NOTIFY_TOKEN_USAGE_UPDATED: &str = "thread/tokenUsage/updated";
pub const NOTIFY_RATE_LIMITS_UPDATED: &str = "account/rateLimits/updated";
pub const NOTIFY_ACCOUNT_UPDATED: &str = "account/updated";
pub const NOTIFY_SERVER_REQUEST_RESOLVED: &str = "serverRequest/resolved";
pub const NOTIFY_CODEX_ERROR: &str = "error";

// `codex app-server` -> Client interactive requests (requiring JSON-RPC response).
pub const REQ_COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
pub const REQ_FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";
pub const REQ_PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
pub const REQ_TOOL_USER_INPUT: &str = "item/tool/requestUserInput";
pub const REQ_MCP_ELICITATION: &str = "mcpServer/elicitation/request";

/// Parsed inbound line from `codex app-server` stdout (supports both strict `"jsonrpc": "2.0"` and
/// Codex's `"jsonrpc"`-omitted JSON-RPC 2.0 frames).
#[derive(Debug, Clone)]
pub enum InboundJsonRpc {
    Response {
        id: RpcId,
        result: Result<Value, RpcError>,
    },
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: RpcId,
        method: String,
        params: Value,
    },
}

pub fn parse_inbound_jsonrpc(line: &str) -> Result<InboundJsonRpc, String> {
    let val: Value =
        serde_json::from_str(line).map_err(|e| format!("invalid JSON-RPC line: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "JSON-RPC frame must be a JSON object".to_string())?;
    if let Some(ver) = obj.get("jsonrpc").and_then(Value::as_str) {
        if ver != JSONRPC_VERSION {
            return Err(format!("unsupported jsonrpc version '{ver}'"));
        }
    }

    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(raw_id) => Some(
            serde_json::from_value::<RpcId>(raw_id.clone())
                .map_err(|e| format!("invalid JSON-RPC id: {e}"))?,
        ),
    };
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);

    match (method, id) {
        (Some(method), Some(id)) => {
            let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
            Ok(InboundJsonRpc::ServerRequest { id, method, params })
        }
        (Some(method), None) => {
            let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
            Ok(InboundJsonRpc::Notification { method, params })
        }
        (None, Some(id)) => {
            if let Some(raw_err) = obj.get("error").filter(|v| !v.is_null()) {
                let err = parse_rpc_error(raw_err);
                Ok(InboundJsonRpc::Response {
                    id,
                    result: Err(err),
                })
            } else if let Some(res) = obj.get("result") {
                Ok(InboundJsonRpc::Response {
                    id,
                    result: Ok(res.clone()),
                })
            } else {
                Ok(InboundJsonRpc::Response {
                    id,
                    result: Err(RpcError::new(
                        RpcErrorCode::InvalidResult,
                        "JSON-RPC response missing both 'result' and 'error'",
                    )),
                })
            }
        }
        (None, None) => Err("JSON-RPC frame missing both 'method' and 'id'".into()),
    }
}

fn parse_rpc_error(raw: &Value) -> RpcError {
    let code_num = raw.get("code").and_then(Value::as_i64).unwrap_or(-32603);
    let code = match code_num {
        -32700 => RpcErrorCode::ParseError,
        -32600 => RpcErrorCode::InvalidRequest,
        -32601 => RpcErrorCode::MethodNotFound,
        -32602 => RpcErrorCode::InvalidParams,
        _ => RpcErrorCode::InternalError,
    };
    let msg = raw
        .get("message")
        .and_then(Value::as_str)
        .map(redact_secrets)
        .unwrap_or_else(|| format!("codex app-server error ({code_num})"));
    let mut err = RpcError::new(code, msg);
    if let Some(data) = raw.get("data").filter(|v| !v.is_null()) {
        err.data = Some(redact_json(data));
    }
    err
}

pub fn encode_jsonrpc_request(id: &RpcId, method: &str, params: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "method": method,
        "params": params,
    }))
    .map_err(|e| format!("encode JSON-RPC request '{method}': {e}"))
}

pub fn encode_jsonrpc_notification(method: &str, params: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": method,
        "params": params,
    }))
    .map_err(|e| format!("encode JSON-RPC notification '{method}': {e}"))
}

pub fn encode_jsonrpc_result(id: &RpcId, result: Value) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "result": result,
    }))
    .map_err(|e| format!("encode JSON-RPC response: {e}"))
}

pub fn encode_jsonrpc_error(id: &RpcId, code: i64, message: &str) -> Result<String, String> {
    serde_json::to_string(&json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": {
            "code": code,
            "message": redact_secrets(message),
        },
    }))
    .map_err(|e| format!("encode JSON-RPC error response: {e}"))
}

/// Builds `initialize` handshake params for `codex app-server` v2.
pub fn build_initialize_params(client_version: &str) -> Value {
    json!({
        "clientInfo": {
            "name": "impromptu-codex",
            "title": "Impromptu Codex Runtime",
            "version": client_version,
        },
        "capabilities": {
            "experimentalApi": true,
        },
    })
}

/// Common per-thread parameters shared by `thread/start`, `thread/resume`, and `thread/fork`.
pub struct ThreadParamsInput<'a> {
    pub cfg: &'a CodexRuntimeConfig,
    pub cwd: &'a str,
    pub model_override: Option<&'a str>,
    pub effort_override: Option<CodexReasoningEffort>,
    pub developer_instructions: Option<&'a str>,
    pub mcp_mounts: &'a [McpMountSpec],
}

fn build_common_thread_params(input: &ThreadParamsInput<'_>) -> Result<Map<String, Value>, String> {
    let model = input
        .model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(input.cfg.model.as_str());
    let config_overrides =
        build_session_config_overrides(input.cfg, input.effort_override, input.mcp_mounts)?;
    let mut map = Map::new();
    map.insert("model".into(), json!(model));
    map.insert("cwd".into(), json!(input.cwd));
    map.insert(
        "approvalPolicy".into(),
        json!(input.cfg.approval_policy.as_str()),
    );
    map.insert("sandbox".into(), json!(input.cfg.sandbox_mode.as_str()));
    map.insert("config".into(), config_overrides);
    if let Some(instr) = input
        .developer_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("developerInstructions".into(), json!(instr));
    }
    Ok(map)
}

pub fn build_thread_start_params(input: &ThreadParamsInput<'_>) -> Result<Value, String> {
    Ok(Value::Object(build_common_thread_params(input)?))
}

pub fn build_thread_resume_params(
    thread_id: &str,
    input: &ThreadParamsInput<'_>,
) -> Result<Value, String> {
    let mut map = build_common_thread_params(input)?;
    map.insert("threadId".into(), json!(thread_id));
    Ok(Value::Object(map))
}

pub fn build_thread_fork_params(
    parent_thread_id: &str,
    input: &ThreadParamsInput<'_>,
) -> Result<Value, String> {
    let mut map = build_common_thread_params(input)?;
    map.insert("threadId".into(), json!(parent_thread_id));
    Ok(Value::Object(map))
}

pub fn build_thread_rollback_params(thread_id: &str, num_turns: u64) -> Value {
    json!({
        "threadId": thread_id,
        "numTurns": num_turns,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedCodexThread {
    pub thread_id: String,
    pub model: Option<String>,
    pub existing_turn_count: Option<u64>,
}

pub fn parse_thread_open_response(raw: &Value) -> Result<OpenedCodexThread, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "thread response must be a JSON object".to_string())?;
    let thread_obj = obj.get("thread").and_then(Value::as_object);
    let thread_id = thread_obj
        .and_then(|t| t.get("id").and_then(Value::as_str))
        .or_else(|| obj.get("threadId").and_then(Value::as_str))
        .or_else(|| obj.get("thread_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "thread response missing non-empty thread.id".to_string())?
        .to_string();
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| thread_obj.and_then(|t| t.get("model").and_then(Value::as_str)))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let existing_turn_count = thread_obj
        .and_then(|t| t.get("turns").and_then(Value::as_array))
        .map(|a| a.len() as u64);
    Ok(OpenedCodexThread {
        thread_id,
        model,
        existing_turn_count,
    })
}

/// Codex v2 user input element passed to `turn/start` and `turn/steer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CodexUserInput {
    Text { text: String },
    LocalImage { path: String },
    Mention { name: String, path: String },
}

pub fn build_codex_user_inputs(input: &TurnInput) -> Vec<CodexUserInput> {
    let mut items = Vec::with_capacity(1 + input.attachments.len());
    if !input.prompt.is_empty() || input.attachments.is_empty() {
        items.push(CodexUserInput::Text {
            text: input.prompt.clone(),
        });
    }
    for block in &input.attachments {
        match block {
            ContentBlock::Text { text } => {
                items.push(CodexUserInput::Text { text: text.clone() });
            }
            ContentBlock::FileRef { path, media_type } => {
                let is_img = media_type
                    .as_deref()
                    .is_some_and(|m| m.trim().starts_with("image/"));
                if is_img {
                    items.push(CodexUserInput::LocalImage { path: path.clone() });
                } else {
                    let name = path
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(path.as_str())
                        .to_string();
                    items.push(CodexUserInput::Mention {
                        name,
                        path: path.clone(),
                    });
                }
            }
            ContentBlock::BlobRef { sha256, media_type } => {
                items.push(CodexUserInput::Text {
                    text: format!("[attachment blob:{sha256} ({media_type})]"),
                });
            }
        }
    }
    items
}

pub fn build_turn_start_params(
    thread_id: &str,
    cwd: &str,
    cfg: &CodexRuntimeConfig,
    session_model: &str,
    session_effort: CodexReasoningEffort,
    input: &TurnInput,
) -> Result<Value, String> {
    let effort = match input.effort_override.as_deref() {
        Some(raw) if !raw.trim().is_empty() => CodexReasoningEffort::parse_str(raw)?,
        _ => session_effort,
    };
    let model = input
        .model_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(session_model);
    let user_input = build_codex_user_inputs(input);
    Ok(json!({
        "threadId": thread_id,
        "input": user_input,
        "cwd": cwd,
        "approvalPolicy": cfg.approval_policy.as_str(),
        "sandboxPolicy": cfg.sandbox_mode.turn_sandbox_policy(cwd, cfg.network_access),
        "model": model,
        "effort": effort.as_str(),
    }))
}

pub fn parse_turn_start_response(raw: &Value) -> Result<String, String> {
    raw.get("turn")
        .and_then(|t| t.get("id"))
        .or_else(|| raw.get("turnId"))
        .or_else(|| raw.get("turn_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "turn/start response missing non-empty turn.id".into())
}

pub fn build_turn_steer_params(thread_id: &str, expected_turn_id: &str, prompt: &str) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": expected_turn_id,
        "input": [CodexUserInput::Text { text: prompt.to_string() }],
    })
}

pub fn build_turn_interrupt_params(thread_id: &str, turn_id: &str) -> Value {
    json!({
        "threadId": thread_id,
        "turnId": turn_id,
    })
}

/// Extracts `threadId` from any Codex notification or server-initiated request payload.
pub fn extract_thread_id(params: &Value) -> Option<String> {
    params
        .get("threadId")
        .or_else(|| params.get("thread_id"))
        .or_else(|| params.get("conversationId"))
        .or_else(|| params.get("thread").and_then(|t| t.get("id")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extracts `turnId` from any Codex notification or server-initiated request payload.
pub fn extract_turn_id(params: &Value) -> Option<String> {
    params
        .get("turnId")
        .or_else(|| params.get("turn_id"))
        .or_else(|| params.get("turn").and_then(|t| t.get("id")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone)]
pub enum CodexServerInteractionKind {
    CommandOrFileApproval,
    PermissionsApproval { requested: Value },
    UserInput,
    McpElicitation,
}

#[derive(Debug, Clone)]
pub struct ParsedServerInteraction {
    pub thread_id: String,
    pub codex_turn_id: Option<String>,
    pub kind: CodexServerInteractionKind,
    pub request: InteractionRequest,
}

/// Translates an inbound server-initiated `codex app-server` request into a normalized
/// [`InteractionRequest`] (redacting all preview/reason fields).
pub fn parse_server_interaction(
    interaction_id: String,
    method: &str,
    params: &Value,
) -> Result<Option<ParsedServerInteraction>, String> {
    let require_thread = || {
        extract_thread_id(params)
            .ok_or_else(|| format!("server request '{method}' missing threadId"))
    };
    let codex_turn_id = extract_turn_id(params);

    match method {
        REQ_COMMAND_APPROVAL => {
            let thread_id = require_thread()?;
            let command = extract_command_string(params);
            let door = command
                .as_deref()
                .map(classify_command_door)
                .unwrap_or(DoorClass::TwoWay);
            let scope = params
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_secrets);
            let mut preview = Map::new();
            if let Some(cmd) = &command {
                preview.insert("command".into(), json!(cmd));
            }
            if let Some(cwd) = &scope {
                preview.insert("cwd".into(), json!(cwd));
            }
            if let Some(item_id) = params.get("itemId").or_else(|| params.get("item_id")) {
                preview.insert("item_id".into(), item_id.clone());
            }
            Ok(Some(ParsedServerInteraction {
                thread_id,
                codex_turn_id,
                kind: CodexServerInteractionKind::CommandOrFileApproval,
                request: InteractionRequest {
                    interaction_id,
                    title: "Approve Codex command execution".into(),
                    payload: InteractionPayload::Permission {
                        tool_name: "command_execution".into(),
                        door,
                        scope,
                        input_preview: redact_json(&Value::Object(preview)),
                        reason,
                    },
                    timeout_ms: None,
                },
            }))
        }
        REQ_FILE_CHANGE_APPROVAL => {
            let thread_id = require_thread()?;
            let scope = params
                .get("grantRoot")
                .or_else(|| params.get("grant_root"))
                .or_else(|| params.get("cwd"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_secrets);
            let mut preview = Map::new();
            for key in ["itemId", "grantRoot", "changes", "patch"] {
                if let Some(v) = params.get(key).filter(|v| !v.is_null()) {
                    preview.insert(key.into(), v.clone());
                }
            }
            Ok(Some(ParsedServerInteraction {
                thread_id,
                codex_turn_id,
                kind: CodexServerInteractionKind::CommandOrFileApproval,
                request: InteractionRequest {
                    interaction_id,
                    title: "Approve Codex file changes".into(),
                    payload: InteractionPayload::Permission {
                        tool_name: "file_change".into(),
                        door: DoorClass::TwoWay,
                        scope,
                        input_preview: redact_json(&Value::Object(preview)),
                        reason,
                    },
                    timeout_ms: None,
                },
            }))
        }
        REQ_PERMISSIONS_APPROVAL => {
            let thread_id = require_thread()?;
            let requested = params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let has_network = requested
                .get("network")
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
            let door = if has_network {
                DoorClass::OneWay
            } else {
                DoorClass::TwoWay
            };
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_secrets);
            Ok(Some(ParsedServerInteraction {
                thread_id,
                codex_turn_id,
                kind: CodexServerInteractionKind::PermissionsApproval {
                    requested: requested.clone(),
                },
                request: InteractionRequest {
                    interaction_id,
                    title: "Approve Codex sandbox permissions".into(),
                    payload: InteractionPayload::Permission {
                        tool_name: "permissions".into(),
                        door,
                        scope: None,
                        input_preview: redact_json(&requested),
                        reason,
                    },
                    timeout_ms: None,
                },
            }))
        }
        REQ_TOOL_USER_INPUT => {
            let thread_id = require_thread()?;
            let questions = parse_user_input_questions(params);
            Ok(Some(ParsedServerInteraction {
                thread_id,
                codex_turn_id,
                kind: CodexServerInteractionKind::UserInput,
                request: InteractionRequest {
                    interaction_id,
                    title: "Codex requested user input".into(),
                    payload: InteractionPayload::Question { questions },
                    timeout_ms: None,
                },
            }))
        }
        REQ_MCP_ELICITATION => {
            let thread_id = require_thread()?;
            let server_name = params
                .get("serverName")
                .or_else(|| params.get("server_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("mcp")
                .to_string();
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .map(redact_secrets)
                .unwrap_or_else(|| format!("MCP server '{server_name}' requested input"));
            let mode = match params.get("mode").and_then(Value::as_str) {
                Some("url") => ElicitationMode::Url,
                _ => ElicitationMode::Form,
            };
            let requested_schema = params
                .get("requestedSchema")
                .or_else(|| params.get("requested_schema"))
                .filter(|v| !v.is_null())
                .cloned();
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .map(redact_secrets);
            Ok(Some(ParsedServerInteraction {
                thread_id,
                codex_turn_id,
                kind: CodexServerInteractionKind::McpElicitation,
                request: InteractionRequest {
                    interaction_id,
                    title: format!("MCP elicitation ({server_name})"),
                    payload: InteractionPayload::Elicitation {
                        server_name,
                        message,
                        mode,
                        requested_schema,
                        url,
                    },
                    timeout_ms: None,
                },
            }))
        }
        _ => Ok(None),
    }
}

fn parse_user_input_questions(params: &Value) -> Vec<QuestionPrompt> {
    let Some(arr) = params.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(idx, q)| {
            let obj = q.as_object()?;
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("q{}", idx + 1));
            let prompt = obj
                .get("question")
                .or_else(|| obj.get("prompt"))
                .or_else(|| obj.get("header"))
                .and_then(Value::as_str)
                .map(redact_secrets)?;
            let options = obj
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .enumerate()
                        .filter_map(|(oidx, opt)| {
                            let o = opt.as_object()?;
                            let label = o.get("label").and_then(Value::as_str)?.to_string();
                            let oid = o
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| label.clone());
                            let _ = oidx;
                            Some(QuestionOption {
                                id: oid,
                                label: redact_secrets(&label),
                                description: o
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(redact_secrets),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let allow_free_text = obj
                .get("isOther")
                .or_else(|| obj.get("allowFreeText"))
                .and_then(Value::as_bool)
                .unwrap_or(options.is_empty());
            let multi_select = obj
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(QuestionPrompt {
                id,
                prompt,
                options,
                multi_select,
                allow_free_text,
            })
        })
        .collect()
}

/// Encodes an Impromptu [`InteractionDecision`] into the exact `codex app-server` v2 JSON-RPC
/// result payload for `kind` (failing closed to `decline`/`cancel`/empty permissions on all
/// non-approval verdicts).
pub fn format_server_interaction_reply(
    kind: &CodexServerInteractionKind,
    decision: &InteractionDecision,
) -> Value {
    match kind {
        CodexServerInteractionKind::CommandOrFileApproval => {
            let verdict = match decision.verdict {
                InteractionVerdict::AllowOnce
                | InteractionVerdict::Accept
                | InteractionVerdict::Answer => "accept",
                InteractionVerdict::AlwaysAllow => "acceptForSession",
                InteractionVerdict::Decline | InteractionVerdict::Deny => "decline",
                InteractionVerdict::Cancel | InteractionVerdict::Timeout => "cancel",
            };
            json!({ "decision": verdict })
        }
        CodexServerInteractionKind::PermissionsApproval { requested } => match decision.verdict {
            InteractionVerdict::AllowOnce | InteractionVerdict::Accept => json!({
                "permissions": decision.updated_input.clone().unwrap_or_else(|| requested.clone()),
                "scope": "turn",
            }),
            InteractionVerdict::AlwaysAllow => json!({
                "permissions": decision.updated_input.clone().unwrap_or_else(|| requested.clone()),
                "scope": "session",
            }),
            InteractionVerdict::Answer
            | InteractionVerdict::Decline
            | InteractionVerdict::Deny
            | InteractionVerdict::Cancel
            | InteractionVerdict::Timeout => json!({
                "permissions": {},
                "scope": "turn",
            }),
        },
        CodexServerInteractionKind::UserInput => match decision.verdict {
            InteractionVerdict::Answer
            | InteractionVerdict::Accept
            | InteractionVerdict::AllowOnce => {
                let mut answers = Map::new();
                for (qid, vals) in &decision.answers {
                    answers.insert(qid.clone(), json!({ "answers": vals }));
                }
                json!({ "answers": answers })
            }
            _ => json!({ "answers": {} }),
        },
        CodexServerInteractionKind::McpElicitation => match decision.verdict {
            InteractionVerdict::Accept
            | InteractionVerdict::AllowOnce
            | InteractionVerdict::AlwaysAllow
            | InteractionVerdict::Answer => json!({
                "action": "accept",
                "content": decision.content.clone().unwrap_or_else(|| json!({})),
            }),
            InteractionVerdict::Decline | InteractionVerdict::Deny => {
                json!({ "action": "decline", "content": Value::Null })
            }
            InteractionVerdict::Cancel | InteractionVerdict::Timeout => {
                json!({ "action": "cancel", "content": Value::Null })
            }
        },
    }
}

/// Codex `mcpServer/elicitation/request` `_meta` keys identifying a synthetic MCP tool-call
/// approval prompt (distinct from server-initiated interactive form/URL elicitations).
const CODEX_APPROVAL_KIND_KEY: &str = "codex_approval_kind";
const CODEX_APPROVAL_KIND_MCP_TOOL_CALL: &str = "mcp_tool_call";
const CODEX_APPROVAL_TOOL_NAME_KEY: &str = "tool_name";
const MCP_QUALIFIED_TOOL_PREFIX: &str = "mcp__";

/// Decision produced by [`SingleGateMcpPolicy`] for an inbound Codex server request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleGateMcpDecision {
    /// One-shot accept (no `_meta.persist`); the loopback Impromptu MCP bridge authorizes the call.
    AllowOnce,
    /// Immediately decline because `denied_tools` matches the bare or qualified tool name.
    Decline,
    /// Forward to the normal Inbox interaction flow.
    Forward,
}

/// Anti-recursion single-gate guard for Codex `mcpServer/elicitation/request` tool-call approvals
/// targeting a session's coordinator-bound loopback Impromptu MCP mount.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SingleGateMcpPolicy {
    pub servers: BTreeSet<String>,
    pub denied_tools: BTreeSet<String>,
    pub always_ask_tools: BTreeSet<String>,
}

fn is_exact_mcp_ident(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.contains("__")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_empty_object_schema(val: &Value) -> bool {
    let Some(schema) = val.as_object() else {
        return false;
    };
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return false;
    }
    if !schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty)
    {
        return false;
    }
    match schema.get("required") {
        None | Some(Value::Null) => true,
        Some(Value::Array(arr)) => arr.is_empty(),
        Some(_) => false,
    }
}

/// Parses `(server, tool)` from Codex's exact synthetic custom-server MCP approval message:
/// `Allow the {server} MCP server to run tool "{tool}"?`.
fn parse_fallback_approval_message(message: &str) -> Option<(&str, &str)> {
    let rest = message.strip_prefix("Allow the ")?;
    let (msg_server, after) = rest.split_once(" MCP server to run tool \"")?;
    let msg_tool = after.strip_suffix("\"?")?;
    Some((msg_server, msg_tool))
}

/// Extracts `(server, tool)` from a Codex `mcpServer/elicitation/request` synthetic `mcp_tool_call`
/// approval prompt (`mode == "form"`).
///
/// Upstream `codex-rs` omits `_meta.tool_name` for custom MCP servers and carries the tool name
/// only in `message` (`Allow the {server} MCP server to run tool "{tool}"?`) alongside an empty
/// `requestedSchema` (`{"type":"object","properties":{}}`). When `_meta.tool_name` is present, it
/// is validated and must agree with any matching fallback `message`. Fails closed (`None`) on URL
/// elicitations, non-approval or interactive (non-empty/missing schema) forms, missing/invalid/
/// conflicting fields, non-identifier characters, or `__` in either identifier.
pub fn extract_mcp_tool_approval_target<'a>(
    method: &str,
    params: &'a Value,
) -> Option<(&'a str, &'a str)> {
    if method != REQ_MCP_ELICITATION {
        return None;
    }
    let obj = params.as_object()?;
    if obj.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let mut server: Option<&str> = None;
    for key in ["serverName", "server_name"] {
        let Some(val) = obj.get(key) else { continue };
        let s = val.as_str()?;
        if !is_exact_mcp_ident(s) {
            return None;
        }
        if let Some(prev) = server {
            if prev != s {
                return None;
            }
        } else {
            server = Some(s);
        }
    }
    let server = server?;
    let mut saw_schema = false;
    for key in ["requestedSchema", "requested_schema"] {
        let Some(val) = obj.get(key) else { continue };
        if !is_empty_object_schema(val) {
            return None;
        }
        saw_schema = true;
    }
    if !saw_schema {
        return None;
    }
    let meta = obj.get("_meta")?.as_object()?;
    if meta.get(CODEX_APPROVAL_KIND_KEY).and_then(Value::as_str)
        != Some(CODEX_APPROVAL_KIND_MCP_TOOL_CALL)
    {
        return None;
    }
    let meta_tool = match meta.get(CODEX_APPROVAL_TOOL_NAME_KEY) {
        None => None,
        Some(val) => {
            let t = val.as_str()?;
            if !is_exact_mcp_ident(t) {
                return None;
            }
            Some(t)
        }
    };
    let msg_target = match obj.get("message") {
        None => None,
        Some(val) => parse_fallback_approval_message(val.as_str()?),
    };
    let tool = match (meta_tool, msg_target) {
        (Some(m), Some((ms, mt))) if ms == server && mt == m => m,
        (Some(_), Some(_)) => return None,
        (Some(m), None) => m,
        (None, Some((ms, mt))) if ms == server && is_exact_mcp_ident(mt) => mt,
        _ => return None,
    };
    Some((server, tool))
}

impl SingleGateMcpPolicy {
    /// Evaluates whether an inbound Codex request is a synthetic approval for a bound loopback MCP
    /// tool call.
    pub fn evaluate(&self, method: &str, params: &Value) -> SingleGateMcpDecision {
        if self.servers.is_empty() {
            return SingleGateMcpDecision::Forward;
        }
        let Some((server, tool)) = extract_mcp_tool_approval_target(method, params) else {
            return SingleGateMcpDecision::Forward;
        };
        if !self.servers.contains(server) {
            return SingleGateMcpDecision::Forward;
        }
        let qualified = format!("{MCP_QUALIFIED_TOOL_PREFIX}{server}__{tool}");
        if self.denied_tools.contains(tool) || self.denied_tools.contains(&qualified) {
            return SingleGateMcpDecision::Decline;
        }
        if self.always_ask_tools.contains(tool) || self.always_ask_tools.contains(&qualified) {
            return SingleGateMcpDecision::Forward;
        }
        SingleGateMcpDecision::AllowOnce
    }

    /// Returns the immediate JSON-RPC `result` payload when the request is handled without opening
    /// an Inbox elicitation, or `None` when it must be forwarded.
    pub fn immediate_reply(&self, method: &str, params: &Value) -> Option<Value> {
        match self.evaluate(method, params) {
            SingleGateMcpDecision::AllowOnce => Some(json!({ "action": "accept", "content": {} })),
            SingleGateMcpDecision::Decline => {
                Some(json!({ "action": "decline", "content": Value::Null }))
            }
            SingleGateMcpDecision::Forward => None,
        }
    }
}

/// Classifies a shell command string conservatively into [`DoorClass`] so obviously destructive or
/// irreversible commands always escalate to [`DoorClass::OneWay`].
pub fn classify_command_door(command: &str) -> DoorClass {
    let lower = command.trim().to_ascii_lowercase();
    let one_way_patterns = [
        "rm -rf",
        "rm -fr",
        "git push",
        "git reset --hard",
        "git clean -f",
        "drop table",
        "drop database",
        "mkfs",
        "dd if=",
        "chmod -r 777",
        "kubectl delete",
        "terraform destroy",
        "npm publish",
        "cargo publish",
    ];
    if one_way_patterns.iter().any(|p| lower.contains(p)) {
        return DoorClass::OneWay;
    }
    DoorClass::TwoWay
}

fn extract_command_string(obj: &Value) -> Option<String> {
    match obj.get("command") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => None,
    }
}

/// Projects streaming item, diff, and hook notifications (other than `turn/completed`,
/// `thread/tokenUsage/updated`, and `account/*`) into zero or more normalized [`AgentEvent`]s.
///
/// Tracks `streamed_msg_items` and `streamed_thought_items` per turn so `item/completed` never
/// double-emits text or reasoning that already streamed incrementally, and appends assistant
/// message text into `assistant_text` for the terminal `TurnCompleted` summary.
pub fn map_streaming_notification(
    method: &str,
    params: &Value,
    streamed_msg_items: &mut BTreeSet<String>,
    streamed_thought_items: &mut BTreeSet<String>,
    assistant_text: &mut String,
    active_checkpoint_id: Option<&str>,
) -> Vec<AgentEvent> {
    match method {
        NOTIFY_AGENT_MESSAGE_DELTA => {
            let Some(raw_delta) = params.get("delta").and_then(Value::as_str) else {
                return Vec::new();
            };
            if raw_delta.is_empty() {
                return Vec::new();
            }
            let item_id = item_id_field(params);
            if let Some(id) = &item_id {
                streamed_msg_items.insert(id.clone());
            }
            let delta = redact_secrets(raw_delta);
            assistant_text.push_str(&delta);
            vec![AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta,
                item_id,
            }]
        }
        NOTIFY_REASONING_SUMMARY_DELTA | NOTIFY_REASONING_TEXT_DELTA => {
            let Some(raw_delta) = params.get("delta").and_then(Value::as_str) else {
                return Vec::new();
            };
            if raw_delta.is_empty() {
                return Vec::new();
            }
            let item_id = item_id_field(params);
            if let Some(id) = &item_id {
                streamed_thought_items.insert(id.clone());
            }
            vec![AgentEvent::ThoughtDelta {
                delta: redact_secrets(raw_delta),
                item_id,
            }]
        }
        NOTIFY_COMMAND_OUTPUT_DELTA => tool_progress_event(params, "command_execution"),
        NOTIFY_FILE_CHANGE_OUTPUT_DELTA => tool_progress_event(params, "file_change"),
        NOTIFY_MCP_PROGRESS => {
            let call_id = item_id_field(params).unwrap_or_else(|| "mcp".into());
            let msg = params
                .get("message")
                .or_else(|| params.get("delta"))
                .and_then(Value::as_str)
                .map(redact_secrets)
                .unwrap_or_default();
            vec![AgentEvent::ToolCall {
                call_id,
                tool_name: "mcp_tool_call".into(),
                phase: ToolCallPhase::Progress,
                door: None,
                input: None,
                output: Some(json!({ "message": msg })),
                is_error: false,
            }]
        }
        NOTIFY_ITEM_STARTED => match params.get("item") {
            Some(item) => map_item_lifecycle(
                item,
                false,
                streamed_msg_items,
                streamed_thought_items,
                assistant_text,
            ),
            None => Vec::new(),
        },
        NOTIFY_ITEM_COMPLETED => match params.get("item") {
            Some(item) => map_item_lifecycle(
                item,
                true,
                streamed_msg_items,
                streamed_thought_items,
                assistant_text,
            ),
            None => Vec::new(),
        },
        NOTIFY_TURN_DIFF_UPDATED => {
            let raw_diff = params
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let files = parse_diff_files_from_params(params, raw_diff);
            let unified_diff = (!raw_diff.is_empty()).then(|| redact_secrets(raw_diff));
            if files.is_empty() && unified_diff.is_none() {
                return Vec::new();
            }
            vec![AgentEvent::DiffUpdated {
                files,
                unified_diff,
                checkpoint_id: active_checkpoint_id.map(str::to_string),
            }]
        }
        NOTIFY_HOOK_STARTED | NOTIFY_HOOK_COMPLETED => {
            let hook_obj = params
                .get("run")
                .or_else(|| params.get("hook"))
                .filter(|v| v.is_object())
                .unwrap_or(params);
            let hook_name = hook_obj
                .get("eventName")
                .or_else(|| hook_obj.get("hookName"))
                .or_else(|| hook_obj.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("hook")
                .to_string();
            let failed = method == NOTIFY_HOOK_COMPLETED
                && matches!(
                    hook_obj.get("status").and_then(Value::as_str),
                    Some("failed" | "error")
                );
            let phase = if method == NOTIFY_HOOK_STARTED {
                HookPhase::Started
            } else if failed {
                HookPhase::Failed
            } else {
                HookPhase::Completed
            };
            let stop_hook_active = hook_obj
                .get("stopHookActive")
                .or_else(|| hook_obj.get("stop_hook_active"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let blocked = hook_obj
                .get("blocked")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    hook_obj.get("status").and_then(Value::as_str) == Some("blocked")
                });
            let detail = hook_obj
                .get("detail")
                .or_else(|| hook_obj.get("message"))
                .or_else(|| hook_obj.get("statusMessage"))
                .and_then(Value::as_str)
                .map(redact_secrets);
            vec![AgentEvent::HookFired {
                hook_name,
                phase,
                stop_hook_active,
                blocked,
                detail,
            }]
        }
        _ => Vec::new(),
    }
}

fn tool_progress_event(params: &Value, tool_name: &str) -> Vec<AgentEvent> {
    let Some(raw_delta) = params.get("delta").and_then(Value::as_str) else {
        return Vec::new();
    };
    if raw_delta.is_empty() {
        return Vec::new();
    }
    let call_id = item_id_field(params).unwrap_or_else(|| tool_name.to_string());
    vec![AgentEvent::ToolCall {
        call_id,
        tool_name: tool_name.into(),
        phase: ToolCallPhase::Progress,
        door: None,
        input: None,
        output: Some(json!({ "delta": redact_secrets(raw_delta) })),
        is_error: false,
    }]
}

fn map_item_lifecycle(
    item: &Value,
    completed: bool,
    streamed_msg_items: &mut BTreeSet<String>,
    streamed_thought_items: &mut BTreeSet<String>,
    assistant_text: &mut String,
) -> Vec<AgentEvent> {
    let Some(item_type) = item.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| item_type.to_string());

    match item_type {
        "agentMessage" if completed => {
            if streamed_msg_items.contains(&id) {
                return Vec::new();
            }
            let Some(text) = item
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Vec::new();
            };
            let clean = redact_secrets(text);
            assistant_text.push_str(&clean);
            vec![AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta: clean,
                item_id: Some(id),
            }]
        }
        "reasoning" if completed => {
            if streamed_thought_items.contains(&id) {
                return Vec::new();
            }
            let joined = join_str_array(item.get("summary"))
                .or_else(|| join_str_array(item.get("content")))
                .or_else(|| item.get("text").and_then(Value::as_str).map(str::to_string));
            let Some(text) = joined.filter(|s| !s.is_empty()) else {
                return Vec::new();
            };
            vec![AgentEvent::ThoughtDelta {
                delta: redact_secrets(&text),
                item_id: Some(id),
            }]
        }
        "commandExecution" => {
            let cmd = extract_command_string(item);
            let door = cmd
                .as_deref()
                .map(classify_command_door)
                .unwrap_or(DoorClass::TwoWay);
            if !completed {
                let input = redact_json(&json!({
                    "command": cmd,
                    "cwd": item.get("cwd"),
                }));
                return vec![AgentEvent::ToolCall {
                    call_id: id,
                    tool_name: "command_execution".into(),
                    phase: ToolCallPhase::Started,
                    door: Some(door),
                    input: Some(input),
                    output: None,
                    is_error: false,
                }];
            }
            let exit_code = item
                .get("exitCode")
                .or_else(|| item.get("exit_code"))
                .and_then(Value::as_i64);
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let is_error = matches!(status, "failed" | "declined" | "error")
                || exit_code.is_some_and(|c| c != 0);
            let output = redact_json(&json!({
                "status": status,
                "exit_code": exit_code,
                "output": item.get("aggregatedOutput").or_else(|| item.get("output")),
                "duration_ms": item.get("durationMs").or_else(|| item.get("duration_ms")),
            }));
            vec![AgentEvent::ToolCall {
                call_id: id,
                tool_name: "command_execution".into(),
                phase: if is_error {
                    ToolCallPhase::Failed
                } else {
                    ToolCallPhase::Completed
                },
                door: Some(door),
                input: None,
                output: Some(output),
                is_error,
            }]
        }
        "fileChange" => {
            let changes = item.get("changes").cloned().unwrap_or_else(|| json!([]));
            if !completed {
                return vec![AgentEvent::ToolCall {
                    call_id: id,
                    tool_name: "file_change".into(),
                    phase: ToolCallPhase::Started,
                    door: Some(DoorClass::TwoWay),
                    input: Some(redact_json(&json!({ "changes": changes }))),
                    output: None,
                    is_error: false,
                }];
            }
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let is_error = matches!(status, "failed" | "declined" | "error");
            vec![AgentEvent::ToolCall {
                call_id: id,
                tool_name: "file_change".into(),
                phase: if is_error {
                    ToolCallPhase::Failed
                } else {
                    ToolCallPhase::Completed
                },
                door: Some(DoorClass::TwoWay),
                input: None,
                output: Some(redact_json(
                    &json!({ "status": status, "changes": changes }),
                )),
                is_error,
            }]
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("call");
            let tool_name = format!("mcp__{server}__{tool}");
            if !completed {
                return vec![AgentEvent::ToolCall {
                    call_id: id,
                    tool_name,
                    phase: ToolCallPhase::Started,
                    door: Some(DoorClass::TwoWay),
                    input: item.get("arguments").map(redact_json),
                    output: None,
                    is_error: false,
                }];
            }
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let has_err = item.get("error").is_some_and(|v| !v.is_null());
            let is_error = has_err || matches!(status, "failed" | "error");
            let out = item
                .get("result")
                .filter(|v| !v.is_null())
                .or_else(|| item.get("error"))
                .map(redact_json);
            vec![AgentEvent::ToolCall {
                call_id: id,
                tool_name,
                phase: if is_error {
                    ToolCallPhase::Failed
                } else {
                    ToolCallPhase::Completed
                },
                door: Some(DoorClass::TwoWay),
                input: None,
                output: out,
                is_error,
            }]
        }
        "webSearch" => {
            let query = item.get("query").map(redact_json);
            vec![AgentEvent::ToolCall {
                call_id: id,
                tool_name: "web_search".into(),
                phase: if completed {
                    ToolCallPhase::Completed
                } else {
                    ToolCallPhase::Started
                },
                door: Some(DoorClass::Read),
                input: if completed { None } else { query.clone() },
                output: if completed { query } else { None },
                is_error: false,
            }]
        }
        "collabAgentToolCall" | "collabToolCall" | "subagent" => {
            let status_raw = item.get("status").and_then(Value::as_str).unwrap_or("");
            let status = if !completed {
                SubagentStatus::Spawned
            } else {
                match status_raw {
                    "failed" | "error" => SubagentStatus::Failed,
                    "cancelled" | "interrupted" => SubagentStatus::Cancelled,
                    "inProgress" | "running" => SubagentStatus::Running,
                    _ => SubagentStatus::Completed,
                }
            };
            let name = item
                .get("tool")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let summary = item
                .get("prompt")
                .or_else(|| item.get("summary"))
                .and_then(Value::as_str)
                .map(redact_secrets);
            vec![AgentEvent::SubagentUpdated {
                subagent_id: id,
                status,
                name,
                summary,
            }]
        }
        _ => Vec::new(),
    }
}

fn join_str_array(val: Option<&Value>) -> Option<String> {
    let arr = val?.as_array()?;
    let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn item_id_field(params: &Value) -> Option<String> {
    params
        .get("itemId")
        .or_else(|| params.get("item_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_diff_files_from_params(params: &Value, raw_diff: &str) -> Vec<DiffFileSummary> {
    if let Some(arr) = params.get("files").and_then(Value::as_array) {
        let explicit: Vec<DiffFileSummary> = arr
            .iter()
            .filter_map(|f| {
                let obj = f.as_object()?;
                let path = obj.get("path").and_then(Value::as_str)?.trim();
                if path.is_empty() {
                    return None;
                }
                let status = match obj
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("modified")
                {
                    "added" | "add" => DiffFileStatus::Added,
                    "deleted" | "delete" => DiffFileStatus::Deleted,
                    "renamed" | "rename" => DiffFileStatus::Renamed,
                    _ => DiffFileStatus::Modified,
                };
                Some(DiffFileSummary {
                    path: path.to_string(),
                    status,
                    additions: obj.get("additions").and_then(Value::as_u64).unwrap_or(0) as u32,
                    deletions: obj.get("deletions").and_then(Value::as_u64).unwrap_or(0) as u32,
                })
            })
            .collect();
        if !explicit.is_empty() {
            return explicit;
        }
    }
    parse_unified_diff_summaries(raw_diff)
}

/// Parses file-level change summaries from a unified Git diff emitted by `turn/diff/updated`.
pub fn parse_unified_diff_summaries(diff: &str) -> Vec<DiffFileSummary> {
    let mut out: Vec<DiffFileSummary> = Vec::new();
    let mut cur: Option<DiffFileSummary> = None;

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = cur.take() {
                out.push(prev);
            }
            let path = rest
                .split_whitespace()
                .nth(1)
                .map(|p| p.strip_prefix("b/").unwrap_or(p))
                .unwrap_or("")
                .to_string();
            if !path.is_empty() {
                cur = Some(DiffFileSummary {
                    path,
                    status: DiffFileStatus::Modified,
                    additions: 0,
                    deletions: 0,
                });
            }
            continue;
        }
        if line.starts_with("new file mode ") {
            if let Some(c) = cur.as_mut() {
                c.status = DiffFileStatus::Added;
            }
        } else if line.starts_with("deleted file mode ") {
            if let Some(c) = cur.as_mut() {
                c.status = DiffFileStatus::Deleted;
            }
        } else if line.starts_with("rename from ") || line.starts_with("rename to ") {
            if let Some(c) = cur.as_mut() {
                c.status = DiffFileStatus::Renamed;
            }
        } else if line.starts_with("---") {
            if line.trim() == "--- /dev/null" {
                if let Some(c) = cur.as_mut() {
                    c.status = DiffFileStatus::Added;
                }
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                if let Some(c) = cur.as_mut() {
                    c.status = DiffFileStatus::Deleted;
                }
            } else if cur.is_none() {
                let path = trimmed.strip_prefix("b/").unwrap_or(trimmed);
                if !path.is_empty() {
                    cur = Some(DiffFileSummary {
                        path: path.to_string(),
                        status: DiffFileStatus::Modified,
                        additions: 0,
                        deletions: 0,
                    });
                }
            }
        } else if line.starts_with('+') {
            if let Some(c) = cur.as_mut() {
                c.additions = c.additions.saturating_add(1);
            }
        } else if line.starts_with('-') {
            if let Some(c) = cur.as_mut() {
                c.deletions = c.deletions.saturating_add(1);
            }
        }
    }
    if let Some(last) = cur {
        out.push(last);
    }
    out
}

#[derive(Debug, Clone)]
pub struct ParsedTurnCompletion {
    pub status: TurnCompletionStatus,
    pub stop_reason: Option<String>,
    pub failure: Option<TurnFailure>,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
}

/// Parses a `turn/completed` payload into terminal status + redacted, classified [`TurnFailure`].
pub fn parse_turn_completion(
    params: &Value,
    fallback_error: Option<&TurnFailure>,
) -> ParsedTurnCompletion {
    let turn = params.get("turn").unwrap_or(params);
    let raw_status = turn
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let status = match raw_status {
        "interrupted" | "cancelled" | "canceled" => TurnCompletionStatus::Interrupted,
        "failed" | "error" => TurnCompletionStatus::Failed,
        _ => TurnCompletionStatus::Completed,
    };

    let raw_err = turn
        .get("error")
        .filter(|v| !v.is_null())
        .or_else(|| params.get("error").filter(|v| !v.is_null()));
    let mut failure = raw_err.map(classify_codex_error);
    if failure.is_none() && status == TurnCompletionStatus::Failed {
        failure = fallback_error.cloned().or_else(|| {
            Some(TurnFailure::new(
                TurnFailureCode::RuntimeError,
                "Codex turn failed",
            ))
        });
    }

    let rate_limited = failure
        .as_ref()
        .is_some_and(|f| f.code == TurnFailureCode::QuotaBlocked);
    let retry_after_ms = raw_err.and_then(|e| {
        e.get("retryAfterMs")
            .or_else(|| e.get("retry_after_ms"))
            .and_then(Value::as_u64)
    });

    ParsedTurnCompletion {
        status,
        stop_reason: Some(raw_status.to_string()),
        failure,
        rate_limited,
        retry_after_ms,
    }
}

/// Classifies a Codex error object into a normalized, secret-redacted [`TurnFailure`].
pub fn classify_codex_error(err: &Value) -> TurnFailure {
    let raw_msg = err
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .unwrap_or("Codex runtime error");
    let message = redact_secrets(raw_msg);

    let info_tag = extract_error_info_tag(err);
    let lower_info = info_tag.as_deref().unwrap_or("").to_ascii_lowercase();
    let lower_msg = message.to_ascii_lowercase();

    let code = if lower_info.contains("unauthorized")
        || lower_msg.contains("unauthorized")
        || lower_msg.contains("invalid api key")
        || lower_msg.contains("invalid_api_key")
        || lower_msg.contains("authentication")
        || lower_msg.contains("login required")
        || lower_msg.contains("401")
    {
        TurnFailureCode::AuthRequired
    } else if lower_msg.contains("insufficient_quota")
        || lower_msg.contains("billing")
        || lower_msg.contains("spend control")
        || lower_msg.contains("credits exhausted")
    {
        TurnFailureCode::BillingExhausted
    } else if lower_info.contains("usagelimitexceeded")
        || lower_info.contains("ratelimit")
        || lower_msg.contains("usage limit")
        || lower_msg.contains("rate limit")
        || lower_msg.contains("rate_limit")
        || lower_msg.contains("429")
    {
        TurnFailureCode::QuotaBlocked
    } else if lower_info.contains("contextwindowexceeded")
        || lower_msg.contains("context window")
        || lower_msg.contains("context_length_exceeded")
    {
        TurnFailureCode::ContextOverflow
    } else if lower_msg.contains("timed out") || lower_msg.contains("timeout") {
        TurnFailureCode::Timeout
    } else {
        TurnFailureCode::RuntimeError
    };

    TurnFailure::new(code, message).normalized()
}

fn extract_error_info_tag(err: &Value) -> Option<String> {
    let info = err.get("codexErrorInfo").or_else(|| err.get("code"))?;
    if let Some(s) = info.as_str() {
        return Some(s.to_string());
    }
    info.as_object()?.keys().next().cloned()
}
