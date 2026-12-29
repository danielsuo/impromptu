//! Native OpenAI Codex peer agent runtime plugin (`packages/codex/`, `impromptu_codex`) implementing
//! `[contracts] agent_runtime = 1` over pooled `codex app-server` JSON-RPC 2.0 stdio.

pub mod app_server;
pub mod auth;
pub mod bridge;
mod child;
pub mod config;
pub mod protocol;
pub mod usage;

pub use app_server::{codex_capabilities, CodexRuntime};
pub use auth::{CodexAuthStatus, CodexCredentials};
pub use bridge::{AgentEventSink, ApiKeySource};
pub use config::{
    build_app_server_args, build_mcp_cli_overrides, build_session_config_overrides,
    codex_config_schema, default_codex_preset, prepare_codex_home_env, validate_mcp_server_name,
    CodexApprovalPolicy, CodexAuthMode, CodexCredentialMode, CodexHomeEnv, CodexReasoningEffort,
    CodexRuntimeConfig, CodexSandboxMode, CodexWebSearchMode, DEFAULT_CODEX_BINARY,
    DEFAULT_CODEX_MCP_CAPABILITIES, DEFAULT_CODEX_MODEL, MCP_BEARER_TOKEN_ENV, OPENAI_API_KEY_ENV,
};
pub use usage::{
    build_session_usage_event, build_turn_usage_report, codex_effective_bucket_keys,
    codex_turn_dedup_key, derive_openai_key_fp8, map_rate_limits_to_quota, normalize_account_slug,
    normalize_limit_slug, parse_codex_account, parse_codex_rate_limits, parse_codex_token_usage,
    resolve_codex_credential, CodexAccountInfo, CodexAuthKind, CodexCreditsSnapshot,
    CodexRateLimitBucket, CodexRateLimitWindow, CodexRateLimitsEnvelope, CredentialResolveInput,
    MappedCodexQuota, ParsedCodexTokenUsage, TurnUsageInput, CODEX_LONG_CONTEXT_CLIFF_TOKENS,
    CODEX_RUNTIME_ID, OPENAI_PROVIDER_FAMILY,
};

use crate::bridge::disconnect_sentinel_event;
use impromptu_core::agent::wire::{
    agent_origin, AckResult, AgentEvent, AgentEventEnvelope, AgentSessionSpec, CancelReason,
    EmptyParams, InteractionDecision, RuntimeSessionCall, RuntimeSessionIdParams,
    SessionCheckpoint, SteerInput, TurnInput, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT, NOTIFY_AGENT_EVENT,
};
use impromptu_core::contracts::{
    ContextContractExt, EntityScope, PluginContractMeta, PluginGroupKind,
};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, PluginBuilder,
    PluginPeerSlot, PLUGIN_POLICY_KEYS,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Context, Plugin};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) fn epoch_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub const PLUGIN_NAME: &str = "codex";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const CODEX_BIN_NAME: &str = "impromptu-codex";
pub const CODEX_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const METHOD_RUNTIME_AUTH_STATUS: &str = "agent_runtime/auth_status";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AuthStatusParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// In-process `impromptu_core::Plugin` facade for the OpenAI Codex peer agent runtime.
#[derive(Clone)]
pub struct Codex {
    runtime: Arc<CodexRuntime>,
}

impl Codex {
    pub fn new(runtime: Arc<CodexRuntime>) -> Self {
        Self { runtime }
    }

    pub fn try_new(config: CodexRuntimeConfig) -> Result<Self, String> {
        Ok(Self {
            runtime: Arc::new(CodexRuntime::new(config)?),
        })
    }

    pub fn runtime(&self) -> &Arc<CodexRuntime> {
        &self.runtime
    }
}

impl Default for Codex {
    fn default() -> Self {
        Self::try_new(CodexRuntimeConfig::default()).expect("default CodexRuntimeConfig is valid")
    }
}

impl Plugin for Codex {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.extensions.insert(Arc::clone(&self.runtime));
        ctx.declare_plugin_contract(
            PluginContractMeta::new(PLUGIN_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(CODEX_BIN_NAME)
                .description(
                    "OpenAI Codex peer agent runtime ([contracts] agent_runtime = 1) over pooled codex app-server JSON-RPC 2.0",
                ),
        );
        Ok(())
    }
}

fn rerr(code: RpcErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg.into())
}

fn apply_rpc_runtime_config(
    runtime: &CodexRuntime,
    config: &Value,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<bool, RpcError> {
    let entry = group_configs.get(PLUGIN_NAME);
    let enabled = entry.is_none_or(|g| g.enabled);
    let mut merged = Map::new();
    let mut saw_layer = false;
    for (label, layer) in [
        ("plugins.codex", Some(config)),
        ("group_configs.codex.config", entry.map(|g| &g.config)),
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
        let next = CodexRuntimeConfig::from_json_value(&Value::Object(merged))
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
        runtime
            .update_default_config(next)
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
    }
    Ok(enabled)
}

fn build_rpc_event_sink(
    peer_holder: Arc<Mutex<Option<PluginPeerSlot>>>,
    session_id: String,
) -> AgentEventSink {
    let seq = Arc::new(AtomicU64::new(1));
    let origin = agent_origin(PLUGIN_NAME);
    let peer_ev = Arc::clone(&peer_holder);
    let sid_ev = session_id.clone();
    let origin_ev = origin.clone();
    let seq_ev = Arc::clone(&seq);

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
        Box::pin(async move {
            let Some(slot) = slot else {
                return Ok(());
            };
            let payload = serde_json::to_value(&envelope)
                .map_err(|e| format!("serialize agent.event: {e}"))?;
            if let Some(peer) = slot.wait().await {
                peer.notify(NOTIFY_AGENT_EVENT, payload)
                    .await
                    .map_err(|e| format!("notify agent.event: {e}"))?;
            }
            Ok(())
        }) as impromptu_core::BoxFut<Result<(), String>>
    });

    let on_disconnect = Arc::new(move |reason: String| {
        let slot = lock_or_recover(&peer_holder).clone();
        let envelope = AgentEventEnvelope {
            seq: seq.fetch_add(1, Ordering::Relaxed),
            session_id: session_id.clone(),
            runtime_id: PLUGIN_NAME.into(),
            origin: origin.clone(),
            turn_id: None,
            ts_ms: epoch_now_ms(),
            event: disconnect_sentinel_event(reason),
        };
        Box::pin(async move {
            if let Some(slot) = slot {
                if let (Some(peer), Ok(payload)) =
                    (slot.wait().await, serde_json::to_value(&envelope))
                {
                    let _ = peer.notify(NOTIFY_AGENT_EVENT, payload).await;
                }
            }
        }) as impromptu_core::BoxFut<()>
    });

    AgentEventSink::new(on_event, on_disconnect)
}

/// Constructs the out-of-process / in-process-duplex `core::rpc` v1 [`PluginBuilder`] serving the
/// full `[contracts] agent_runtime = 1` RPC & `agent.event` notification surface.
pub fn plugin_builder_with(runtime: Arc<CodexRuntime>) -> PluginBuilder {
    let peer_holder: Arc<Mutex<Option<PluginPeerSlot>>> = Arc::new(Mutex::new(None));
    let cleanup_armed = Arc::new(Mutex::new(false));
    let peer_hello = Arc::clone(&peer_holder);
    let peer_open = Arc::clone(&peer_holder);

    let rt_hello = Arc::clone(&runtime);
    let rt_reload = Arc::clone(&runtime);
    let rt_desc = Arc::clone(&runtime);
    let rt_auth = Arc::clone(&runtime);
    let rt_open = Arc::clone(&runtime);
    let rt_start = Arc::clone(&runtime);
    let rt_steer = Arc::clone(&runtime);
    let rt_cancel = Arc::clone(&runtime);
    let rt_reply = Arc::clone(&runtime);
    let rt_revert = Arc::clone(&runtime);
    let rt_close = Arc::clone(&runtime);
    let rt_usage = runtime;

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config_schema(codex_config_schema().clone())
        .on_hello(move |p: HelloParams, _reply, peer| {
            apply_rpc_runtime_config(&rt_hello, &p.config, &p.group_configs)?;
            *lock_or_recover(&peer_hello) = Some(peer.clone());
            let mut armed = lock_or_recover(&cleanup_armed);
            if !*armed {
                *armed = true;
                let stop = peer.stop.clone();
                let rt_shutdown = Arc::clone(&rt_hello);
                tokio::spawn(async move {
                    stop.cancelled().await;
                    rt_shutdown.shutdown().await;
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
                        vec![PLUGIN_NAME.into()]
                    } else {
                        vec![]
                    },
                    tools: vec![],
                    events: vec![],
                })
            }
        })
        .rpc_method(METHOD_RUNTIME_DESCRIBE, move |_: EmptyParams| {
            let rt = Arc::clone(&rt_desc);
            async move { Ok(rt.current_descriptor()) }
        })
        .rpc_method(METHOD_RUNTIME_AUTH_STATUS, move |p: AuthStatusParams| {
            let rt = Arc::clone(&rt_auth);
            async move {
                rt.auth_status(p.account_id.as_deref())
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(
            METHOD_RUNTIME_SESSION_OPEN,
            move |spec: AgentSessionSpec| {
                let rt = Arc::clone(&rt_open);
                let sink = build_rpc_event_sink(Arc::clone(&peer_open), spec.session_id.clone());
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
    Ok(plugin_builder_with(Arc::new(CodexRuntime::new(
        CodexRuntimeConfig::default(),
    )?)))
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime = Arc::new(CodexRuntime::new(CodexRuntimeConfig::default())?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_io(reader, writer)
        .await;
    runtime.shutdown().await;
    res
}

/// Serves the `codex` `core::rpc` v1 runtime in-process using authoritative `SecretStore`-resolved
/// [`impromptu_core::redact::ScopedSecretEnv`] bindings (identical to post-scrub OOP child env:
/// declared secrets come exclusively from `scoped_secrets`, never unscrubbed host `std::env`).
pub async fn run_plugin_io_with_scoped_secrets<R, W>(
    reader: R,
    writer: W,
    scoped_secrets: Vec<impromptu_core::redact::ScopedSecretEnv>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let creds = CodexCredentials::from_scoped_secrets(&scoped_secrets);
    drop(scoped_secrets);
    let runtime = Arc::new(CodexRuntime::with_credentials(
        CodexRuntimeConfig::default(),
        creds,
        None,
    )?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_io(reader, writer)
        .await;
    runtime.shutdown().await;
    res
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let runtime = Arc::new(CodexRuntime::new(CodexRuntimeConfig::default())?);
    let res = plugin_builder_with(Arc::clone(&runtime))
        .serve_stdio()
        .await;
    runtime.shutdown().await;
    res
}
