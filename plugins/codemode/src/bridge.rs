//! Host tool-bus adapters for `plugins/codemode/`: OOP (`PluginPeerSlot` over `tools.invoke`) and
//! in-process (`Context::invoke_tool_checked` with immediate `NestedSideEffects` flushing).

use crate::contract::{is_reserved_tool, CodeModeError, ErrorCode, ToolDescriptor};
use crate::search::{descriptor_from_decl, descriptor_from_func};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Output};
use impromptu_core::plugin::{
    PluginPeerSlot,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::ToolCallResult;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_turn::{
    ContextToolExt,
    ContextTurnExt,
    FuncToolExt,
    NestedSideEffects,
    OutputTurnExt,
    StatePatch,
    ToolCall,
    TurnDirective,
    TurnMutation,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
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

fn classify_tool_error(tool: &str, msg: String) -> CodeModeError {
    let code = if msg.starts_with("unknown tool '") {
        ErrorCode::UnknownTool
    } else if is_policy_denial(&msg) {
        ErrorCode::Forbidden
    } else {
        ErrorCode::ToolError
    };
    CodeModeError::for_tool(code, tool, msg)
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

/// Out-of-process [`HostToolClient`] forwarding `tools/list` and `tools/call` to the host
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

/// In-process [`HostToolClient`] routing every sub-call through [`ContextToolExt::invoke_tool_checked`]
/// on a snapshot of the caller's [`Context`], immediately flushing monotonic `tainted`,
/// `plugin_state` diffs, and emitted events into [`NestedSideEffects`].
pub struct InprocToolClient {
    ctx: AsyncMutex<Context>,
    queue: EventQueue,
    stop: CancellationToken,
    turn: u64,
    next_step: AtomicU64,
    was_tainted: bool,
    baseline_state: Mutex<BTreeMap<String, Value>>,
    parent_effects: Option<Arc<NestedSideEffects>>,
}

impl InprocToolClient {
    pub fn from_parent(parent: &Context, turn: u64) -> Self {
        let mut child = parent.clone();
        let parent_effects = child.take_nested_effects();
        child
            .funcs
            .retain(|f| !f.is_tool() || !is_reserved_tool(&f.name));
        child.sync_turn_state_from_kv();
        let mut child_state = child.turn_state();
        child_state
            .tool_specs
            .retain(|v| v["name"].as_str().is_none_or(|n| !is_reserved_tool(n)));
        let was_tainted = child_state.tainted;
        let baseline_state = child_state.plugin_state.clone();
        child.set_turn_state(child_state);
        let stop = child.cancel.child_token();
        Self {
            ctx: AsyncMutex::new(child),
            queue: EventQueue::default(),
            stop,
            turn,
            next_step: AtomicU64::new(0),
            was_tainted,
            baseline_state: Mutex::new(baseline_state),
            parent_effects,
        }
    }

    pub fn stop_token(&self) -> CancellationToken {
        self.stop.clone()
    }

    fn drain_side_effects(
        &self,
        child: &mut Context,
    ) -> (bool, BTreeMap<String, Option<Value>>, Vec<Event>) {
        child.sync_turn_state_from_kv();
        let child_state = child.turn_state();
        let tainted = child_state.tainted;
        let mut baseline = lock_or_recover(&self.baseline_state);
        let mut state_patch = BTreeMap::new();
        for (k, v) in &child_state.plugin_state {
            if baseline.get(k) != Some(v) {
                state_patch.insert(k.clone(), Some(v.clone()));
                baseline.insert(k.clone(), v.clone());
            }
        }
        let removed: Vec<String> = baseline
            .keys()
            .filter(|k| !child_state.plugin_state.contains_key(*k))
            .cloned()
            .collect();
        for k in removed {
            baseline.remove(&k);
            state_patch.insert(k, None);
        }
        let mut emit = Vec::new();
        while let Some(ev) = self.queue.try_pop() {
            if !matches!(ev.kind.as_str(), "model.call" | "tool.exec") {
                emit.push(ev);
            }
        }
        (tainted, state_patch, emit)
    }

    fn flush_to_parent(&self, child: &mut Context) {
        if let Some(ref effects) = self.parent_effects {
            let (tainted, state_patch, emit) = self.drain_side_effects(child);
            if tainted || !state_patch.is_empty() || !emit.is_empty() {
                effects.record(tainted, state_patch, emit);
            }
        }
    }

    /// Flushes any remaining side effects into `parent_effects`, or attaches them directly to `out`
    /// when invoked outside [`ContextToolExt::invoke_tools_checked`].
    pub async fn finish(&self, res: Result<Output, String>) -> Result<Output, String> {
        self.stop.cancel();
        let mut child = self.ctx.lock().await;
        if self.parent_effects.is_some() {
            self.flush_to_parent(&mut child);
            return res;
        }
        let mut out = res?;
        let (tainted, state_patch, emit) = self.drain_side_effects(&mut child);
        if tainted && !self.was_tainted {
            out = out.with_patch(StatePatch {
                tainted: Some(true),
                ..Default::default()
            });
        }
        if !state_patch.is_empty() {
            out = out.with_directive(TurnDirective {
                mutations: vec![TurnMutation::StatePatch(state_patch.clone())],
                ..Default::default()
            });
            out.state_patch.extend(state_patch);
        }
        out.emit.extend(emit);
        Ok(out)
    }
}

impl HostToolClient for InprocToolClient {
    fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().await;
            let allowed = ctx.authorized_tool_names();
            let ordered: std::collections::BTreeMap<String, ToolDescriptor> = ctx
                .funcs
                .iter()
                .filter(|f| f.is_tool() && !f.name.is_empty() && !is_reserved_tool(&f.name))
                .filter(|f| {
                    allowed
                        .as_ref()
                        .is_none_or(|names| names.iter().any(|n| n == &f.name))
                })
                .map(|f| (f.name.clone(), descriptor_from_func(f)))
                .collect();
            let tools = ordered.into_values().collect();
            Ok(tools)
        })
    }

    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'_, Result<String, CodeModeError>> {
        Box::pin(async move {
            let tname = name.trim().to_string();
            if is_reserved_tool(&tname) {
                return Err(CodeModeError::for_tool(
                    ErrorCode::RecursiveCall,
                    &tname,
                    format!("recursive call to '{tname}' is forbidden"),
                ));
            }
            let step = self.next_step.fetch_add(1, Ordering::Relaxed) + 1;
            let call = ToolCall {
                id: format!("codemode-{step}"),
                name: tname.clone(),
                args,
                signature: None,
            };
            let mut ctx = self.ctx.lock().await;
            let invoke_res = ctx
                .invoke_tool_checked(call, self.turn, step, &self.queue, &self.stop)
                .await;
            self.flush_to_parent(&mut ctx);
            let res = invoke_res.map_err(|p| {
                CodeModeError::for_tool(
                    ErrorCode::Cancelled,
                    &tname,
                    p.reason.halt_error().unwrap_or("tool invocation preempted"),
                )
            })?;
            res.output.map_err(|msg| classify_tool_error(&tname, msg))
        })
    }
}
