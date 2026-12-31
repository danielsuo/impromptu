//! Host tool-bus contract and `core::rpc` client (`PeerToolClient` over `Capability::ToolsInvoke`)
//! for `packages/codemode/`.

use crate::callable::{
    AgentInvokeOutput, AgentInvokeRequest, AgentInvoker, CallError, CallErrorCode, CallResult,
    CallStatus,
};
use crate::contract::{
    is_reserved_tool, CodeModeError, ErrorCode, ToolDescriptor, TOOL_AGENT_INVOKE,
};
use crate::search::descriptor_from_decl;
use impromptu_core::plugin::{
    PluginPeerSlot,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Tool-bus client consumed by `tool_search` and `tool_execute`.
pub trait HostToolClient: Send + Sync + 'static {
    fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>>;
    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'_, Result<String, CodeModeError>>;
}

fn is_policy_denial(msg: &str) -> bool {
    let lc = msg.to_ascii_lowercase();
    lc.contains("blocked by")
        || lc.contains("tainted turn")
        || lc.contains("not allowed")
        || lc.contains("max_door")
        || lc.contains("one-way")
        || lc.contains("one_way")
        || lc.contains("denied")
        || lc.contains("forbidden")
        || lc.contains("veto")
}

fn map_rpc_error(tool: Option<&str>, err: RpcError) -> CodeModeError {
    let code = if err.code == RpcErrorCode::Forbidden.code()
        || err.code == RpcErrorCode::Unauthorized.code()
    {
        ErrorCode::Forbidden
    } else if err.code == RpcErrorCode::Cancelled.code() {
        ErrorCode::Cancelled
    } else if err.code == RpcErrorCode::Timeout.code() {
        ErrorCode::Timeout
    } else if err.code == RpcErrorCode::MethodNotFound.code()
        || err.message.starts_with("unknown tool '")
    {
        ErrorCode::UnknownTool
    } else if err.code == RpcErrorCode::InvalidParams.code() {
        ErrorCode::InvalidArguments
    } else if is_policy_denial(&err.message) {
        ErrorCode::Forbidden
    } else {
        ErrorCode::ToolError
    };
    match tool {
        Some(t) => CodeModeError::for_tool(code, t, err.message),
        None => CodeModeError::new(code, err.message),
    }
}

/// `core::rpc` [`HostToolClient`] forwarding `tools/list` and `tools/call` to the host
/// `ContextToolBridge` (gated by `Capability::ToolsInvoke`).
#[derive(Clone)]
pub struct PeerToolClient {
    slot: PluginPeerSlot,
}

impl PeerToolClient {
    pub fn new(slot: PluginPeerSlot) -> Self {
        Self { slot }
    }
}

impl HostToolClient for PeerToolClient {
    fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>> {
        let slot = self.slot.clone();
        Box::pin(async move {
            let peer = slot.wait().await.ok_or_else(|| {
                CodeModeError::new(
                    ErrorCode::InternalError,
                    "codemode host RPC peer unavailable",
                )
            })?;
            let res: ToolsListResult = peer
                .call_typed(
                    METHOD_TOOLS_LIST,
                    &ToolsListParams {},
                    None,
                    Some(slot.stop.clone()),
                )
                .await
                .map_err(|e| map_rpc_error(None, e))?;
            Ok(res.tools.iter().map(descriptor_from_decl).collect())
        })
    }

    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'_, Result<String, CodeModeError>> {
        let slot = self.slot.clone();
        Box::pin(async move {
            if is_reserved_tool(&name) {
                return Err(CodeModeError::for_tool(
                    ErrorCode::RecursiveCall,
                    &name,
                    format!("recursive call to '{name}' is forbidden"),
                ));
            }
            let peer = slot.wait().await.ok_or_else(|| {
                CodeModeError::for_tool(
                    ErrorCode::InternalError,
                    &name,
                    "codemode host RPC peer unavailable",
                )
            })?;
            let params = ToolCallParams {
                name: name.clone(),
                args,
                turn: 0,
            };
            let res: ToolCallResult = peer
                .call_typed(METHOD_TOOLS_CALL, &params, None, Some(slot.stop.clone()))
                .await
                .map_err(|e| map_rpc_error(Some(&name), e))?;
            Ok(res.text.unwrap_or_default())
        })
    }
}

/// `core::rpc` [`AgentInvoker`] forwarding `AgentInvokeSpec` (never a client-writable
/// `CallContext`) to the host `agent.invoke` tool over `tools/call`.
///
/// The host re-derives the child `CallContext` from its own `Context::trusted()["call_context"]`
/// so neither depth nor capabilities can be spoofed or double-decremented.
#[derive(Clone)]
pub struct PeerAgentInvoker {
    slot: PluginPeerSlot,
}

impl PeerAgentInvoker {
    pub fn new(slot: PluginPeerSlot) -> Self {
        Self { slot }
    }
}

impl AgentInvoker for PeerAgentInvoker {
    fn invoke(
        &self,
        req: AgentInvokeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentInvokeOutput, CallError>> {
        let slot = self.slot.clone();
        Box::pin(async move {
            let peer = slot.wait().await.ok_or_else(|| {
                CallError::new(
                    CallErrorCode::InvokerUnavailable,
                    "codemode host RPC peer unavailable for agent.invoke",
                )
            })?;
            let args = serde_json::to_value(&req.spec)
                .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e.to_string()))?;
            let params = ToolCallParams {
                name: TOOL_AGENT_INVOKE.to_string(),
                args,
                turn: 0,
            };
            let timeout = Duration::from_secs(req.context.timeout_s);
            let res: ToolCallResult = peer
                .call_typed(METHOD_TOOLS_CALL, &params, Some(timeout), Some(cancel))
                .await
                .map_err(|err| {
                    serde_json::from_str::<CallError>(&err.message)
                        .unwrap_or_else(|_| CallError::from(map_rpc_error(Some(TOOL_AGENT_INVOKE), err)))
                })?;
            let text = res.text.ok_or_else(|| {
                CallError::new(
                    CallErrorCode::SchemaValidationFailed,
                    "host agent.invoke returned empty response",
                )
            })?;
            let call_res: CallResult = serde_json::from_str(&text).map_err(|e| {
                CallError::new(
                    CallErrorCode::SchemaValidationFailed,
                    format!("host agent.invoke returned invalid CallResult JSON: {e}"),
                )
            })?;
            if call_res.status != CallStatus::Succeeded {
                let code = match call_res.status {
                    CallStatus::TimedOut => CallErrorCode::Timeout,
                    CallStatus::Cancelled => CallErrorCode::Cancelled,
                    _ => CallErrorCode::ExecutionFailed,
                };
                return Err(CallError::new(
                    code,
                    format!("host agent.invoke finished with status {:?}", call_res.status),
                ));
            }
            Ok(AgentInvokeOutput {
                output: call_res.output,
                evidence_blobs: call_res.evidence_blobs,
                usage: call_res.usage,
                children: call_res.children,
            })
        })
    }
}
