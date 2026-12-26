//! Native Claude Code peer agent runtime plugin (`plugins/claude/`, `impromptu_claude`,
//! `[contracts] agent_runtime = 1`) over bidirectional stdio `stream-json` and `core::rpc` v1.

pub mod auth;
pub mod config;
pub mod control;
pub mod protocol;
pub mod transport;
pub mod usage;

pub use auth::ClaudeAuthStatus;
pub use config::*;
pub use protocol::{
    classify_claude_tool_door, classify_failure_code, encode_control_interrupt,
    encode_control_response, encode_control_rewind_files, encode_control_set_model,
    encode_steer_message, encode_user_message, ClaudeStreamParser, ControlRequestKind,
    PendingControlRequest, ProtocolOutput, StreamParserConfig, MAX_NDJSON_LINE_BYTES,
    MAX_STDERR_TAIL_BYTES,
};
pub use transport::*;
pub use usage::*;

use impromptu_agents::wire::{
    agent_origin, AckResult, AgentEvent, AgentEventEnvelope, AgentSessionSpec, CancelReason,
    EmptyParams, InteractionDecision, RuntimeSessionCall, RuntimeSessionIdParams,
    SessionCheckpoint, SteerInput, TurnInput, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT, NOTIFY_AGENT_EVENT,
};
use impromptu_agents::{
    disconnect_sentinel_event, AgentCoordinator, AgentEventSink, AgentRuntime,
};
use impromptu_core::contracts::{
    ContextContractExt, EntityScope, PluginContractMeta, PluginGroupKind,
};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, PluginPeerSlot,
    PLUGIN_POLICY_KEYS,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Context, Plugin};
use impromptu_store::epoch_now_ms;
use impromptu_turn::plugin::PluginBuilder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const METHOD_RUNTIME_AUTH_STATUS: &str = "agent_runtime/auth_status";
pub const METHOD_RUNTIME_SCAN_USAGE: &str = "agent_runtime/scan_usage";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AuthStatusParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ScanUsageParams {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cursors: Vec<TranscriptCursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// In-process `core::Plugin` facade for `plugins/claude`.
#[derive(Clone)]
pub struct Claude {
    runtime: Arc<ClaudeRuntime>,
}

impl Claude {
    pub fn new(runtime: Arc<ClaudeRuntime>) -> Self {
        Self { runtime }
    }

    pub fn with_defaults() -> Result<Self, String> {
        Ok(Self {
            runtime: Arc::new(ClaudeRuntime::with_defaults()?),
        })
    }

    pub fn runtime(&self) -> &Arc<ClaudeRuntime> {
        &self.runtime
    }
}

impl Plugin for Claude {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if let Some(coord) = ctx.extensions.get::<Arc<AgentCoordinator>>() {
            coord
                .register_runtime(Arc::clone(&self.runtime) as Arc<dyn AgentRuntime>)
                .map_err(|e| e.to_string())?;
        }
        ctx.extensions.insert(Arc::clone(&self.runtime));
        ctx.declare_plugin_contract(
            PluginContractMeta::new(PLUGIN_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(CLAUDE_BIN_NAME)
                .description(
                    "Native Claude Code peer agent runtime ([contracts] agent_runtime = 1)",
                ),
        );
        Ok(())
    }
}

fn rerr(code: RpcErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg.into())
}

fn apply_rpc_runtime_config(
    runtime: &ClaudeRuntime,
    config: &Value,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<bool, RpcError> {
    let entry = group_configs.get(PLUGIN_NAME);
    let enabled = entry.is_none_or(|g| g.enabled);
    let mut merged = Map::new();
    let mut saw_layer = false;
    for (label, layer) in [
        ("plugins.claude", Some(config)),
        ("group_configs.claude.config", entry.map(|g| &g.config)),
    ] {
        match layer {
            None | Some(Value::Null) => {}
            Some(Value::Object(obj)) => {
                saw_layer = true;
                for (k, v) in obj {
                    if !PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
            Some(_) => {
                return Err(rerr(
                    RpcErrorCode::InvalidParams,
                    format!("{label}: expected object"),
                ));
            }
        }
    }
    if saw_layer {
        let next = ClaudeRuntimeConfig::default()
            .overlay_json("plugins.claude", &Value::Object(merged))
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
        runtime
            .update_config(next)
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
    }
    Ok(enabled)
}

fn make_rpc_event_sink(
    peer_slot: Arc<Mutex<Option<PluginPeerSlot>>>,
    session_id: String,
) -> AgentEventSink {
    let seq = Arc::new(AtomicU64::new(0));
    let seq_for_events = Arc::clone(&seq);
    let origin = agent_origin(PLUGIN_NAME);
    let origin_for_events = origin.clone();
    let sid_for_events = session_id.clone();
    let slot_for_events = Arc::clone(&peer_slot);
    let on_event = Arc::new(move |turn_id: Option<String>, event: AgentEvent| {
        let slot = lock_or_recover(&slot_for_events).clone();
        let next_seq = seq_for_events.fetch_add(1, Ordering::Relaxed) + 1;
        let env = AgentEventEnvelope {
            seq: next_seq,
            session_id: sid_for_events.clone(),
            runtime_id: PLUGIN_NAME.to_string(),
            origin: origin_for_events.clone(),
            turn_id,
            ts_ms: epoch_now_ms(),
            event,
        };
        Box::pin(async move {
            let Some(slot) = slot else {
                return Ok(());
            };
            let Some(peer) = slot.wait().await else {
                return Ok(());
            };
            let payload = serde_json::to_value(&env).map_err(|e| e.to_string())?;
            peer.notify(NOTIFY_AGENT_EVENT, payload)
                .await
                .map_err(|e| e.message)
        }) as impromptu_core::BoxFut<Result<(), String>>
    });
    let on_disconnect = Arc::new(move |reason: String| {
        let slot = lock_or_recover(&peer_slot).clone();
        let next_seq = seq.fetch_add(1, Ordering::Relaxed) + 1;
        let env = AgentEventEnvelope {
            seq: next_seq,
            session_id: session_id.clone(),
            runtime_id: PLUGIN_NAME.to_string(),
            origin: origin.clone(),
            turn_id: None,
            ts_ms: epoch_now_ms(),
            event: disconnect_sentinel_event(reason),
        };
        Box::pin(async move {
            if let Some(slot) = slot {
                if let (Some(peer), Ok(payload)) =
                    (slot.wait().await, serde_json::to_value(&env))
                {
                    let _ = peer.notify(NOTIFY_AGENT_EVENT, payload).await;
                }
            }
        }) as impromptu_core::BoxFut<()>
    });
    AgentEventSink::new(on_event, on_disconnect)
}

/// Builds the out-of-process `core::rpc` v1 [`PluginBuilder`] implementing the complete
/// `[contracts] agent_runtime = 1` RPC surface plus `agent.event` notification streaming.
pub fn plugin_builder_with(runtime: Arc<ClaudeRuntime>) -> PluginBuilder {
    let peer_slot: Arc<Mutex<Option<PluginPeerSlot>>> = Arc::new(Mutex::new(None));
    let cleanup_armed = Arc::new(Mutex::new(false));

    let rt_hello = Arc::clone(&runtime);
    let slot_hello = Arc::clone(&peer_slot);
    let armed_hello = Arc::clone(&cleanup_armed);
    let rt_reload = Arc::clone(&runtime);
    let rt_desc = Arc::clone(&runtime);
    let rt_auth = Arc::clone(&runtime);
    let rt_scan = Arc::clone(&runtime);
    let rt_open = Arc::clone(&runtime);
    let slot_open = Arc::clone(&peer_slot);
    let rt_start = Arc::clone(&runtime);
    let rt_steer = Arc::clone(&runtime);
    let rt_cancel = Arc::clone(&runtime);
    let rt_reply = Arc::clone(&runtime);
    let rt_revert = Arc::clone(&runtime);
    let rt_close = Arc::clone(&runtime);
    let rt_usage = Arc::clone(&runtime);

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<ClaudeRuntimeConfig>()
        .on_hello(move |p: HelloParams, _reply, slot| {
            apply_rpc_runtime_config(&rt_hello, &p.config, &p.group_configs)?;
            *lock_or_recover(&slot_hello) = Some(slot.clone());
            let mut armed = lock_or_recover(&armed_hello);
            if !*armed {
                *armed = true;
                let stop = slot.stop.clone();
                let rt_shutdown = Arc::clone(&rt_hello);
                tokio::spawn(async move {
                    stop.cancelled().await;
                    rt_shutdown.close_all_sessions().await;
                });
            }
            Ok(())
        })
        .on_config_reload(move |p: ConfigReloadParams| {
            let rt = Arc::clone(&rt_reload);
            async move {
                let enabled = apply_rpc_runtime_config(&rt, &p.config, &p.group_configs)?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: if enabled {
                        vec![PLUGIN_NAME.to_string()]
                    } else {
                        Vec::new()
                    },
                    tools: Vec::new(),
                    events: Vec::new(),
                })
            }
        })
        .rpc_method(METHOD_RUNTIME_DESCRIBE, move |_: EmptyParams| {
            let rt = Arc::clone(&rt_desc);
            async move {
                rt.current_descriptor()
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_RUNTIME_AUTH_STATUS, move |p: AuthStatusParams| {
            let rt = Arc::clone(&rt_auth);
            async move {
                rt.probe_auth_status(p.account_id.as_deref())
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_RUNTIME_SCAN_USAGE, move |p: ScanUsageParams| {
            let rt = Arc::clone(&rt_scan);
            async move {
                rt.scan_transcripts_async(&p.cursors, p.account_id.as_deref(), p.limit)
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(
            METHOD_RUNTIME_SESSION_OPEN,
            move |spec: AgentSessionSpec| {
                let rt = Arc::clone(&rt_open);
                let sink = make_rpc_event_sink(Arc::clone(&slot_open), spec.session_id.clone());
                async move {
                    rt.open_session(spec, sink)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_TURN_START,
            move |call: RuntimeSessionCall<TurnInput>| {
                let rt = Arc::clone(&rt_start);
                async move {
                    rt.start_turn(&call.runtime_session_id, call.payload)
                        .await
                        .map(|()| AckResult { ok: true })
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_TURN_STEER,
            move |call: RuntimeSessionCall<SteerInput>| {
                let rt = Arc::clone(&rt_steer);
                async move {
                    rt.steer_turn(&call.runtime_session_id, call.payload)
                        .await
                        .map(|()| AckResult { ok: true })
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_TURN_CANCEL,
            move |call: RuntimeSessionCall<CancelReason>| {
                let rt = Arc::clone(&rt_cancel);
                async move {
                    rt.cancel_turn(&call.runtime_session_id, call.payload)
                        .await
                        .map(|()| AckResult { ok: true })
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_INTERACTION_REPLY,
            move |call: RuntimeSessionCall<InteractionDecision>| {
                let rt = Arc::clone(&rt_reply);
                async move {
                    rt.reply_interaction(&call.runtime_session_id, call.payload)
                        .await
                        .map(|()| AckResult { ok: true })
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_SESSION_REVERT,
            move |call: RuntimeSessionCall<SessionCheckpoint>| {
                let rt = Arc::clone(&rt_revert);
                async move {
                    rt.revert_session(&call.runtime_session_id, &call.payload)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_SESSION_CLOSE,
            move |p: RuntimeSessionIdParams| {
                let rt = Arc::clone(&rt_close);
                async move {
                    rt.close_session(&p.runtime_session_id)
                        .await
                        .map(|()| AckResult { ok: true })
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_RUNTIME_USAGE_SNAPSHOT,
            move |p: RuntimeSessionIdParams| {
                let rt = Arc::clone(&rt_usage);
                async move {
                    rt.usage_snapshot(&p.runtime_session_id)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            },
        )
}

pub fn plugin_builder() -> Result<PluginBuilder, String> {
    Ok(plugin_builder_with(Arc::new(
        ClaudeRuntime::with_defaults()?
    )))
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime = Arc::new(ClaudeRuntime::with_defaults()?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_io(reader, writer)
        .await;
    runtime.close_all_sessions().await;
    res
}

/// Serves the `claude` `core::rpc` v1 runtime in-process using authoritative `SecretStore`-resolved
/// [`impromptu_core::child::ScopedSecretEnv`] bindings (identical to post-scrub OOP child env:
/// declared secrets come exclusively from `scoped_secrets`, never unscrubbed host `std::env`).
pub async fn run_plugin_io_with_scoped_secrets<R, W>(
    reader: R,
    writer: W,
    scoped_secrets: Vec<impromptu_core::child::ScopedSecretEnv>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let opts = ClaudeRuntimeOptions {
        secret_lookup: Arc::new(|_| None),
        ..ClaudeRuntimeOptions::default()
    };
    let runtime = Arc::new(ClaudeRuntime::new(opts)?.with_scoped_secrets(scoped_secrets));
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_io(reader, writer)
        .await;
    runtime.close_all_sessions().await;
    res
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let runtime = Arc::new(ClaudeRuntime::with_defaults()?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_stdio()
        .await;
    runtime.close_all_sessions().await;
    res
}
