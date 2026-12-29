//! Host tool-bus contract and `core::rpc` client (`PeerToolClient` over `Capability::ToolsInvoke`)
//! for `packages/codemode/`.

use crate::contract::{is_reserved_tool, CodeModeError, ErrorCode, ToolDescriptor};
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
