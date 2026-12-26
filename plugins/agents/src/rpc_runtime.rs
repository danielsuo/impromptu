//! Vendor-free `core::rpc` v1 client bridge turning any enabled `[contracts] agent_runtime = 1`
//! plugin (in-process or out-of-process executable) into an [`AgentRuntime`] registered on
//! [`crate::coordinator::AgentCoordinator`], including live `agent.event` notification routing.

use crate::registry::{AgentEventSink, AgentRuntime};
use crate::wire::{
    AckResult, AgentEvent, AgentEventEnvelope, AgentRuntimeDescriptor, AgentSessionSpec,
    CancelReason, EmptyParams, InteractionDecision, RuntimeSessionCall, RuntimeSessionHandle,
    RuntimeSessionIdParams, RuntimeUsageSnapshot, SessionCheckpoint, SteerInput,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT,
};
use async_trait::async_trait;
use impromptu_core::lock_or_recover;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const CONTRACT_AGENT_RUNTIME: &str = "agent_runtime";
pub const CONTRACT_AGENT_RUNTIME_VERSION: u32 = 1;
pub const METHOD_RUNTIME_AUTH_STATUS: &str = "agent_runtime/auth_status";
pub const DISCONNECT_EVENT_TURN_ID: &str = "disconnect";
pub const DISCONNECT_EVENT_STOP_REASON: &str = "disconnected";

/// Builds the canonical `agent.event` payload used by `core::rpc` v1 runtime plugins to forward
/// [`AgentEventSink::notify_disconnected`] (emitted with `envelope.turn_id = None`) without
/// changing the `AgentEvent` wire enum.
pub fn disconnect_sentinel_event(reason: impl Into<String>) -> AgentEvent {
    AgentEvent::TurnCompleted {
        turn_id: DISCONNECT_EVENT_TURN_ID.into(),
        status: TurnCompletionStatus::Failed,
        message: None,
        stop_reason: Some(DISCONNECT_EVENT_STOP_REASON.into()),
        error: Some(TurnFailure::new(TurnFailureCode::Disconnected, reason)),
        usage: None,
        checkpoint: None,
    }
}

/// Extracts the disconnect reason when `envelope` carries a [`disconnect_sentinel_event`].
pub fn extract_disconnect_reason(envelope: &AgentEventEnvelope) -> Option<&str> {
    if envelope.turn_id.is_some() {
        return None;
    }
    match &envelope.event {
        AgentEvent::TurnCompleted {
            turn_id,
            status: TurnCompletionStatus::Failed,
            stop_reason: Some(sr),
            error: Some(err),
            ..
        } if turn_id == DISCONNECT_EVENT_TURN_ID
            && sr == DISCONNECT_EVENT_STOP_REASON
            && err.code == TurnFailureCode::Disconnected =>
        {
            Some(err.message.as_str())
        }
        _ => None,
    }
}

/// Host-provided transport for invoking `agent_runtime/*` JSON-RPC methods on a contract plugin.
#[async_trait]
pub trait RpcAgentRuntimeCaller: Send + Sync {
    async fn call_runtime_rpc(
        &self,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String>;
}

#[derive(Clone)]
struct BoundSink {
    token: u64,
    runtime_id: String,
    sink: AgentEventSink,
}

/// Routes incoming `agent.event` (`NOTIFY_AGENT_EVENT`) notifications from any `agent_runtime = 1`
/// plugin to the owning session's [`AgentEventSink`], rejecting cross-runtime `runtime_id`
/// mismatches so one runtime plugin cannot inject events into another runtime's session.
#[derive(Clone, Default)]
pub struct AgentEventRouter {
    next_token: Arc<AtomicU64>,
    sinks: Arc<Mutex<BTreeMap<String, BoundSink>>>,
}

impl AgentEventRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(&self, session_id: String, runtime_id: String, sink: AgentEventSink) {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed) + 1;
        lock_or_recover(&self.sinks).insert(
            session_id,
            BoundSink {
                token,
                runtime_id,
                sink,
            },
        );
    }

    pub fn unbind(&self, session_id: &str) {
        lock_or_recover(&self.sinks).remove(session_id);
    }

    fn unbind_if_token(&self, session_id: &str, token: u64) {
        let mut g = lock_or_recover(&self.sinks);
        if g.get(session_id).is_some_and(|b| b.token == token) {
            g.remove(session_id);
        }
    }

    fn is_bound(&self, session_id: &str) -> bool {
        lock_or_recover(&self.sinks).contains_key(session_id)
    }

    pub async fn dispatch_value(&self, params: Value) -> Result<bool, String> {
        let env: AgentEventEnvelope = serde_json::from_value(params)
            .map_err(|e| format!("decode agent.event notification: {e}"))?;
        self.dispatch(env).await
    }

    pub async fn dispatch(&self, envelope: AgentEventEnvelope) -> Result<bool, String> {
        let entry = lock_or_recover(&self.sinks)
            .get(&envelope.session_id)
            .cloned();
        let Some(bound) = entry else {
            return Ok(false);
        };
        if envelope.runtime_id != bound.runtime_id {
            return Err(format!(
                "rejected agent.event for session '{}': runtime_id '{}' does not match owning runtime '{}'",
                envelope.session_id, envelope.runtime_id, bound.runtime_id
            ));
        }
        if let Some(reason) = extract_disconnect_reason(&envelope) {
            self.unbind_if_token(&envelope.session_id, bound.token);
            bound.sink.notify_disconnected(reason.to_string()).await;
            return Ok(true);
        }
        bound
            .sink
            .emit(envelope.turn_id.as_deref(), envelope.event)
            .await?;
        Ok(true)
    }
}

/// Generic [`AgentRuntime`] implementation forwarding every lifecycle call over `core::rpc` v1.
pub struct RpcAgentRuntime {
    plugin_id: String,
    descriptor: AgentRuntimeDescriptor,
    caller: Arc<dyn RpcAgentRuntimeCaller>,
    router: AgentEventRouter,
    runtime_to_session: Mutex<BTreeMap<String, String>>,
}

impl RpcAgentRuntime {
    pub fn new(
        plugin_id: impl Into<String>,
        descriptor: AgentRuntimeDescriptor,
        caller: Arc<dyn RpcAgentRuntimeCaller>,
        router: AgentEventRouter,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            descriptor,
            caller,
            router,
            runtime_to_session: Mutex::new(BTreeMap::new()),
        }
    }

    pub async fn connect(
        plugin_id: impl Into<String>,
        caller: Arc<dyn RpcAgentRuntimeCaller>,
        router: AgentEventRouter,
    ) -> Result<Self, String> {
        let pid = plugin_id.into();
        let params = serde_json::to_value(EmptyParams::default())
            .map_err(|e| format!("encode describe params: {e}"))?;
        let raw = caller
            .call_runtime_rpc(&pid, METHOD_RUNTIME_DESCRIBE, params)
            .await?;
        let descriptor: AgentRuntimeDescriptor = serde_json::from_value(raw)
            .map_err(|e| format!("decode {METHOD_RUNTIME_DESCRIBE} from '{pid}': {e}"))?;
        if descriptor.runtime_id.trim().is_empty() {
            return Err(format!(
                "plugin '{pid}' returned empty runtime_id from {METHOD_RUNTIME_DESCRIBE}"
            ));
        }
        if descriptor.runtime_id != pid {
            return Err(format!(
                "plugin '{pid}' returned mismatched runtime_id '{}' from {METHOD_RUNTIME_DESCRIBE} (must match plugin id)",
                descriptor.runtime_id
            ));
        }
        Ok(Self::new(pid, descriptor, caller, router))
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    async fn call_typed<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, String> {
        let encoded = serde_json::to_value(params)
            .map_err(|e| format!("encode {method} params for '{}': {e}", self.plugin_id))?;
        let raw = self
            .caller
            .call_runtime_rpc(&self.plugin_id, method, encoded)
            .await?;
        serde_json::from_value(raw)
            .map_err(|e| format!("decode {method} response from '{}': {e}", self.plugin_id))
    }
}

#[async_trait]
impl AgentRuntime for RpcAgentRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        sink: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let sid = spec.session_id.clone();
        self.router
            .bind(sid.clone(), self.descriptor.runtime_id.clone(), sink);
        match self
            .call_typed::<AgentSessionSpec, RuntimeSessionHandle>(
                METHOD_RUNTIME_SESSION_OPEN,
                &spec,
            )
            .await
        {
            Ok(handle) => {
                let mut map = lock_or_recover(&self.runtime_to_session);
                map.retain(|_, existing_sid| self.router.is_bound(existing_sid));
                map.insert(handle.runtime_session_id.clone(), sid);
                Ok(handle)
            }
            Err(err) => {
                self.router.unbind(&sid);
                Err(err)
            }
        }
    }

    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String> {
        let call = RuntimeSessionCall {
            runtime_session_id: runtime_session_id.to_string(),
            payload: input,
        };
        let _: AckResult = self.call_typed(METHOD_RUNTIME_TURN_START, &call).await?;
        Ok(())
    }

    async fn steer_turn(&self, runtime_session_id: &str, steer: SteerInput) -> Result<(), String> {
        let call = RuntimeSessionCall {
            runtime_session_id: runtime_session_id.to_string(),
            payload: steer,
        };
        let _: AckResult = self.call_typed(METHOD_RUNTIME_TURN_STEER, &call).await?;
        Ok(())
    }

    async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        reason: CancelReason,
    ) -> Result<(), String> {
        let call = RuntimeSessionCall {
            runtime_session_id: runtime_session_id.to_string(),
            payload: reason,
        };
        let _: AckResult = self.call_typed(METHOD_RUNTIME_TURN_CANCEL, &call).await?;
        Ok(())
    }

    async fn reply_interaction(
        &self,
        runtime_session_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let call = RuntimeSessionCall {
            runtime_session_id: runtime_session_id.to_string(),
            payload: decision,
        };
        let _: AckResult = self
            .call_typed(METHOD_RUNTIME_INTERACTION_REPLY, &call)
            .await?;
        Ok(())
    }

    async fn revert_session(
        &self,
        runtime_session_id: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        let call = RuntimeSessionCall {
            runtime_session_id: runtime_session_id.to_string(),
            payload: checkpoint.clone(),
        };
        self.call_typed(METHOD_RUNTIME_SESSION_REVERT, &call).await
    }

    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        let params = RuntimeSessionIdParams {
            runtime_session_id: runtime_session_id.to_string(),
        };
        let res: Result<AckResult, String> =
            self.call_typed(METHOD_RUNTIME_SESSION_CLOSE, &params).await;
        if let Some(sid) = lock_or_recover(&self.runtime_to_session).remove(runtime_session_id) {
            self.router.unbind(&sid);
        }
        res.map(|_| ())
    }

    async fn usage_snapshot(
        &self,
        runtime_session_id: &str,
    ) -> Result<RuntimeUsageSnapshot, String> {
        let params = RuntimeSessionIdParams {
            runtime_session_id: runtime_session_id.to_string(),
        };
        self.call_typed(METHOD_RUNTIME_USAGE_SNAPSHOT, &params)
            .await
    }
}
