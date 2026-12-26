//! Universal Agent Client Protocol (ACP v1, JSON-RPC 2.0 over stdio) L2 runtime adapter plugin
//! (`plugins/acp/`, `impromptu_acp` / `impromptu-acp`).
//!
//! Covers all four Wave 1 ACP-native agent CLIs (`agy`, `gemini`, `opencode`, `muse`) plus
//! arbitrary user-defined `[plugins.acp.profiles.<name>]` entries over a single implementation of
//! `[contracts] agent_runtime = 1` ([`impromptu_agents::AgentRuntime`]) and an out-of-process
//! `core::rpc` v1 server binary (`impromptu-acp`).

pub mod auth;
pub mod config;
pub mod presets;
pub mod protocol;
pub mod runtime;
pub mod transport;

pub use auth::{AcpPresetAuthStatus, ACP_AUTH_PROBE_TIMEOUT};

pub use config::{
    ambient_present_secret_keys, default_runtime_config_value, default_search_dirs,
    manifest_setup_from_toml, runtime_config_schema_from_manifest, scoped_subscription_account,
    AcpClientCapabilitiesConfig, AcpClientCapabilitiesPatch, AcpCredentialMode, AcpRuntimeConfig,
    CustomAcpProfile, ResolvedAcpLaunch, DECLARED_SECRET_ENV_KEYS, DEFAULT_HANDSHAKE_TIMEOUT_MS,
    DEFAULT_INTERACTION_TIMEOUT_MS, DEFAULT_PRESET, DEFAULT_SHUTDOWN_GRACE_MS,
    DEFAULT_TURN_TIMEOUT_MS,
};
pub use presets::{
    ambient_path_dirs, builtin_agent_profiles, builtin_default_preset, evaluate_setup_readiness,
    find_executable_in_dirs, AcpPresetSpec, AcpPresetSummary, AcpSetupReport, AcpSetupState,
    BuiltinPreset, ALL_BUILTIN_PRESETS,
};
pub use protocol::ACP_PROTOCOL_VERSION;
pub use runtime::{acp_runtime_descriptor, AcpRuntime};

use crate::auth::default_auth_mode_none;
use impromptu_agents::wire::{
    agent_origin, AckResult, AgentEvent, AgentEventEnvelope, AgentSessionSpec, CancelReason,
    EmptyParams, InteractionDecision, RuntimeSessionCall, RuntimeSessionIdParams,
    SessionCheckpoint, SteerInput, TurnInput, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT, NOTIFY_AGENT_EVENT,
};
use impromptu_agents::{
    disconnect_sentinel_event, AgentCoordinator, AgentEventSink, AgentRuntime, ApiKeySource,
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
use impromptu_turn::plugin::PluginBuilder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "acp";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const ACP_BIN_NAME: &str = "impromptu-acp";
pub const ACP_PLUGIN_TOML: &str = include_str!("../plugin.toml");

// ACP-specific auxiliary `core::rpc` v1 methods complementing canonical
// `impromptu_agents::wire::{METHOD_RUNTIME_*, NOTIFY_AGENT_EVENT}`.
pub const METHOD_AGENT_RUNTIME_AUTH_STATUS: &str = "agent_runtime/auth_status";
pub const METHOD_ACP_PRESETS_LIST: &str = "acp/presets_list";
pub const METHOD_ACP_SETUP_STATUS: &str = "acp/setup_status";

/// Typed reply for `[setup.auth] probe_rpc = "agent_runtime/auth_status"` (`ok_json_path =
/// "authenticated"`). Never includes raw secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcpAuthStatus {
    pub authenticated: bool,
    pub state: AcpSetupState,
    #[serde(default = "default_auth_mode_none")]
    pub mode: String,
    #[serde(default)]
    pub credential_mode: AcpCredentialMode,
    #[serde(default)]
    pub cli_authenticated: bool,
    #[serde(default)]
    pub api_key_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<ApiKeySource>,
    pub installed_presets: Vec<String>,
    pub present_secret_keys: Vec<String>,
    #[serde(default)]
    pub presets: Vec<AcpPresetAuthStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Optional in-process wrapper declaring the `acp` plugin contract and registering [`AcpRuntime`]
/// into [`AgentCoordinator`] when hosted in the same process.
#[derive(Clone)]
pub struct Acp {
    runtime: Arc<AcpRuntime>,
}

impl Acp {
    pub fn new(runtime: Arc<AcpRuntime>) -> Self {
        Self { runtime }
    }

    pub fn try_default() -> Result<Self, String> {
        Ok(Self::new(Arc::new(AcpRuntime::new()?)))
    }

    pub fn runtime(&self) -> &Arc<AcpRuntime> {
        &self.runtime
    }
}

impl Plugin for Acp {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if let Some(coord) = ctx.extensions.get::<Arc<AgentCoordinator>>() {
            let rt: Arc<dyn AgentRuntime> = self.runtime.clone();
            coord.register_runtime(rt).map_err(|e| e.to_string())?;
        }
        ctx.extensions.insert(Arc::clone(&self.runtime));
        ctx.declare_plugin_contract(
            PluginContractMeta::new(PLUGIN_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(ACP_BIN_NAME)
                .description(
                    "Universal Agent Client Protocol (ACP v1) JSON-RPC 2.0 stdio runtime (agy, gemini, opencode, muse, custom profiles)",
                ),
        );
        Ok(())
    }
}

fn rerr(code: RpcErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg.into())
}

fn apply_rpc_acp_config(
    runtime: &AcpRuntime,
    config: &Value,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<bool, RpcError> {
    let entry = group_configs.get(PLUGIN_NAME);
    let enabled = entry.is_none_or(|g| g.enabled);
    let mut merged = Map::new();
    let mut saw_layer = false;
    for (label, layer) in [
        ("plugins.acp", Some(config)),
        ("group_configs.acp.config", entry.map(|g| &g.config)),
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
        runtime
            .apply_config_value(&Value::Object(merged), "plugins.acp")
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
    }
    Ok(enabled)
}

fn epoch_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn peer_event_sink(
    peer_slot: Arc<Mutex<Option<PluginPeerSlot>>>,
    session_id: String,
) -> AgentEventSink {
    use std::sync::atomic::{AtomicU64, Ordering};

    let seq = Arc::new(AtomicU64::new(1));
    let seq_ev = Arc::clone(&seq);
    let origin = agent_origin(PLUGIN_NAME);
    let origin_ev = origin.clone();
    let peer_ev = Arc::clone(&peer_slot);
    let sid_ev = session_id.clone();
    let on_event = Arc::new(move |turn_id: Option<String>, event: AgentEvent| {
        let slot = lock_or_recover(&peer_ev).clone();
        let envelope = AgentEventEnvelope {
            seq: seq_ev.fetch_add(1, Ordering::Relaxed),
            session_id: sid_ev.clone(),
            runtime_id: PLUGIN_NAME.into(),
            origin: origin_ev.clone(),
            turn_id,
            ts_ms: epoch_now_ms(),
            event,
        };
        let fut: impromptu_core::BoxFut<Result<(), String>> = Box::pin(async move {
            let Some(slot) = slot else {
                return Ok(());
            };
            let Some(peer) = slot.wait().await else {
                return Ok(());
            };
            let payload = serde_json::to_value(envelope).map_err(|e| e.to_string())?;
            peer.notify(NOTIFY_AGENT_EVENT, payload)
                .await
                .map_err(|e| e.message)
        });
        fut
    });
    let on_disconnect = Arc::new(move |reason: String| {
        let slot = lock_or_recover(&peer_slot).clone();
        let envelope = AgentEventEnvelope {
            seq: seq.fetch_add(1, Ordering::Relaxed),
            session_id: session_id.clone(),
            runtime_id: PLUGIN_NAME.into(),
            origin: origin.clone(),
            turn_id: None,
            ts_ms: epoch_now_ms(),
            event: disconnect_sentinel_event(reason),
        };
        let fut: impromptu_core::BoxFut<()> = Box::pin(async move {
            if let Some(slot) = slot {
                if let (Some(peer), Ok(payload)) =
                    (slot.wait().await, serde_json::to_value(envelope))
                {
                    let _ = peer.notify(NOTIFY_AGENT_EVENT, payload).await;
                }
            }
        });
        fut
    });
    AgentEventSink::new(on_event, on_disconnect)
}

/// Constructs the out-of-process `core::rpc` v1 [`PluginBuilder`] serving the full canonical
/// `[contracts] agent_runtime = 1` RPC & `agent.event` notification surface.
pub fn plugin_builder_with(runtime: Arc<AcpRuntime>) -> PluginBuilder {
    let peer_slot: Arc<Mutex<Option<PluginPeerSlot>>> = Arc::new(Mutex::new(None));
    let cleanup_armed = Arc::new(Mutex::new(false));
    let peer_hello = Arc::clone(&peer_slot);
    let peer_open = Arc::clone(&peer_slot);

    let rt_hello = Arc::clone(&runtime);
    let rt_reload = Arc::clone(&runtime);
    let rt_desc = Arc::clone(&runtime);
    let rt_presets = Arc::clone(&runtime);
    let rt_setup = Arc::clone(&runtime);
    let rt_open = Arc::clone(&runtime);
    let rt_turn = Arc::clone(&runtime);
    let rt_steer = Arc::clone(&runtime);
    let rt_cancel = Arc::clone(&runtime);
    let rt_reply = Arc::clone(&runtime);
    let rt_revert = Arc::clone(&runtime);
    let rt_close = Arc::clone(&runtime);
    let rt_usage = runtime;

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<AcpRuntimeConfig>()
        .on_hello(move |p: HelloParams, _reply, peer| {
            apply_rpc_acp_config(&rt_hello, &p.config, &p.group_configs)?;
            *lock_or_recover(&peer_hello) = Some(peer.clone());
            let mut armed = lock_or_recover(&cleanup_armed);
            if !*armed {
                *armed = true;
                let stop = peer.stop.clone();
                let rt_shutdown = Arc::clone(&rt_hello);
                tokio::spawn(async move {
                    stop.cancelled().await;
                    let _ = tokio::task::spawn_blocking(move || rt_shutdown.shutdown_all()).await;
                });
            }
            Ok(())
        })
        .on_config_reload(move |p: ConfigReloadParams| {
            let rt = Arc::clone(&rt_reload);
            async move {
                let enabled = apply_rpc_acp_config(&rt, &p.config, &p.group_configs)?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: if enabled {
                        vec![PLUGIN_NAME.into()]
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
            async move { Ok(rt.current_descriptor()) }
        })
        .rpc_method(METHOD_AGENT_RUNTIME_AUTH_STATUS, {
            let rt = Arc::clone(&rt_setup);
            move |_: EmptyParams| {
                let rt = Arc::clone(&rt);
                async move {
                    let report = current_setup_report_async(rt).await?;
                    Ok(AcpAuthStatus {
                        authenticated: report.state == AcpSetupState::Ready,
                        state: report.state,
                        mode: report.mode,
                        credential_mode: report.credential_mode,
                        cli_authenticated: report.cli_authenticated,
                        api_key_present: report.api_key_present,
                        api_key_source: report.api_key_source,
                        installed_presets: report.installed_presets,
                        present_secret_keys: report.present_secret_keys,
                        presets: report.presets,
                        detail: report.detail,
                    })
                }
            }
        })
        .rpc_method(METHOD_ACP_PRESETS_LIST, move |_: EmptyParams| {
            let rt = Arc::clone(&rt_presets);
            async move { Ok(rt.config().list_presets(&rt.search_dirs())) }
        })
        .rpc_method(METHOD_ACP_SETUP_STATUS, move |_: EmptyParams| {
            let rt = Arc::clone(&rt_setup);
            async move { current_setup_report_async(rt).await }
        })
        .rpc_method(
            METHOD_RUNTIME_SESSION_OPEN,
            move |spec: AgentSessionSpec| {
                let rt = Arc::clone(&rt_open);
                let sink = peer_event_sink(Arc::clone(&peer_open), spec.session_id.clone());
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
                let rt = Arc::clone(&rt_turn);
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
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))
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
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))
                }
            },
        )
}

pub fn plugin_builder() -> Result<PluginBuilder, String> {
    Ok(plugin_builder_with(Arc::new(AcpRuntime::new()?)))
}

pub async fn run_plugin_io_with<R, W>(
    runtime: Arc<AcpRuntime>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_io(reader, writer)
        .await;
    // Deterministically reap every supervised ACP child PGID when the RPC loop exits (shutdown or EOF).
    tokio::task::spawn_blocking(move || runtime.shutdown_all())
        .await
        .map_err(|e| format!("ACP shutdown join failed: {e}"))?;
    res
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with(Arc::new(AcpRuntime::new()?), reader, writer).await
}

/// Serves the `acp` `core::rpc` v1 runtime in-process using authoritative `SecretStore`-resolved
/// [`impromptu_core::child::ScopedSecretEnv`] bindings (identical to post-scrub OOP child env).
pub async fn run_plugin_io_with_scoped_secrets<R, W>(
    reader: R,
    writer: W,
    scoped_secrets: Vec<impromptu_core::child::ScopedSecretEnv>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime = Arc::new(AcpRuntime::new()?.with_scoped_secrets(scoped_secrets)?);
    run_plugin_io_with(runtime, reader, writer).await
}

async fn current_setup_report_async(rt: Arc<AcpRuntime>) -> Result<AcpSetupReport, RpcError> {
    let setup = manifest_setup_from_toml(ACP_PLUGIN_TOML)
        .map_err(|e| rerr(RpcErrorCode::InternalError, e))?;
    tokio::task::spawn_blocking(move || rt.setup_report(&setup, &rt.search_dirs()))
        .await
        .map_err(|e| {
            rerr(
                RpcErrorCode::InternalError,
                format!("ACP setup probe join failed: {e}"),
            )
        })
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let runtime = Arc::new(AcpRuntime::new()?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_stdio()
        .await;
    tokio::task::spawn_blocking(move || runtime.shutdown_all())
        .await
        .map_err(|e| format!("ACP shutdown join failed: {e}"))?;
    res
}
