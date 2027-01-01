//! Thin, `reqwest`-free L1 peer-agent runtime coordinator (`agent/`, `impromptu_agents`)
//! and pure-data `[contracts] agent_runtime = 1` wire module ([`wire`]).

// Only `shell_sandbox` uses `unsafe` on Linux (for Landlock syscalls and
// `CommandExt::pre_exec`); every sibling module stays `forbid(unsafe_code)`
// without introducing lint suppressions.
#![cfg_attr(not(target_os = "linux"), forbid(unsafe_code))]

#[forbid(unsafe_code)]
pub mod checkpoints;
#[forbid(unsafe_code)]
pub mod command_approval;
#[forbid(unsafe_code)]
pub mod command_loop;
#[forbid(unsafe_code)]
pub mod config;
#[forbid(unsafe_code)]
pub mod coordinator;
#[forbid(unsafe_code)]
pub mod hook_bridge;
#[forbid(unsafe_code)]
pub mod inbox_broker;
#[forbid(unsafe_code)]
mod inbox_decision;
#[forbid(unsafe_code)]
pub mod maintenance_drain;
#[forbid(unsafe_code)]
pub mod mcp_bridge;
#[forbid(unsafe_code)]
pub mod mcp_external;
#[forbid(unsafe_code)]
pub mod permission_policy;
#[forbid(unsafe_code)]
pub mod queued_inputs;
#[forbid(unsafe_code)]
pub mod quota_wake;
#[forbid(unsafe_code)]
pub mod registry;
#[forbid(unsafe_code)]
pub mod rpc_runtime;
#[forbid(unsafe_code)]
pub mod session_commands;
pub mod shell_sandbox;
#[forbid(unsafe_code)]
pub mod standing;
#[forbid(unsafe_code)]
pub mod usage_bridge;
#[forbid(unsafe_code)]
pub mod wire;

pub use checkpoints::*;
pub use command_loop::*;
pub use config::*;
pub use coordinator::*;
pub use hook_bridge::*;
pub use inbox_broker::*;
pub use maintenance_drain::*;
pub use mcp_bridge::*;
pub use permission_policy::*;
pub use queued_inputs::*;
pub use quota_wake::*;
pub use registry::*;
pub use rpc_runtime::*;
pub use session_commands::*;
pub use standing::*;
pub use usage_bridge::*;

use impromptu_core::contracts::{
    ContextContractExt, EntityScope, PluginContractMeta, PluginGroupKind,
};
use impromptu_core::plugin::{
    Capability, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams,
    PluginBuilder, PluginEmitter, PluginPeerSlot, PLUGIN_POLICY_KEYS,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    epoch_now_ms, host_protected_writes_rules, is_agent_principal, is_human_principal,
    is_memory_target, is_noop_target, normalize_tag, redact_uri_passwords_in_text,
    BridgeCommitParams, BridgeStoreBackend, Caller, CommitOp, PluginStoreHost, StoreBackend,
    StoreTarget, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
    BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
    BRIDGE_METHOD_STORE_TRY_READ_TABLE, DEFAULT_AUTH_SCOPE, PERMISSION_DENIED_PREFIX,
    STORE_DELEGATED_TAG_SCOPE_PREFIX, STORE_PRINCIPAL, STORE_SOCKET_ENV,
};
use impromptu_core::{lock_or_recover, Context, Plugin};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use wire::{
    wire_schema_bundle, AgentRuntimeDescriptor, AgentUsageEvent, CancelReason, EmptyParams,
    InteractionDecision, SteerInput, TurnInput,
};

pub const PLUGIN_NAME: &str = "agents";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const AGENTS_BIN_NAME: &str = "impromptu-agents";
pub const AGENTS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

const HMAC_BLOCK_LEN: usize = 64;
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Reads 32 cryptographically strong random bytes from `/dev/urandom`, failing closed on error.
pub(crate) fn generate_random_secret() -> Result<[u8; 32], String> {
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("open /dev/urandom for CSPRNG failed: {e}"))?;
    let mut buf = [0u8; 32];
    f.read_exact(&mut buf)
        .map_err(|e| format!("read /dev/urandom for CSPRNG failed: {e}"))?;
    Ok(buf)
}

/// Generates a 128-bit (32 lowercase hex char) CSPRNG identifier, failing closed on error.
pub(crate) fn generate_random_uid() -> Result<String, String> {
    let bytes = generate_random_secret()?;
    Ok(hex::encode(&bytes[..16]))
}

/// Standard RFC 2104 HMAC-SHA256 over concatenated `parts` using `sha2::Sha256`.
pub(crate) fn hmac_sha256(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_LEN];
    if secret.len() > HMAC_BLOCK_LEN {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for p in parts {
        inner.update(p);
    }
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

/// Mints a host-authorized delegated tag token (`"<tag>.<hex_hmac_sha256>"`) bound to
/// `(STORE_DELEGATED_TAG_SCOPE_PREFIX, scope, agent_principal, tag)` against
/// [`host_protected_writes_rules`].
pub(crate) fn mint_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
) -> Result<String, String> {
    let rules = host_protected_writes_rules();
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token requires canonical 'agent:<id>', got '{ap}'"
        ));
    }
    let rt = normalize_tag(tag)?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
    {
        return Err(format!(
            "delegated tag token requires delegable tag, got '{rt}'"
        ));
    }
    if rules
        .non_delegable_tags
        .iter()
        .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token cannot grant non-delegable tag '{rt}'"
        ));
    }
    let sc = scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_SCOPE);
    let mac = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    Ok(format!("{rt}.{}", hex::encode(mac)))
}

pub(crate) async fn run_store_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("agents store task failed: {e}"))?
}

async fn run_rpc_store_blocking<T, F>(code: RpcErrorCode, f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    run_store_blocking(f).await.map_err(|e| {
        if e.starts_with(PERMISSION_DENIED_PREFIX) {
            rerr(RpcErrorCode::Forbidden, e)
        } else {
            rerr(code, e)
        }
    })
}

#[derive(Debug, Clone, Default)]
struct AgentsBridgeState {
    hello_received: bool,
    target_is_noop: bool,
    can_read: bool,
    can_write: bool,
    can_emit: bool,
}

impl AgentsBridgeState {
    fn from_hello(params: &HelloParams, env_target_is_noop: bool) -> Result<Self, RpcError> {
        let hello_target = params
            .host
            .store_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_is_noop = match hello_target {
            Some(raw) => {
                let _ = StoreTarget::parse(raw).map_err(|e| {
                    rerr(
                        RpcErrorCode::InvalidParams,
                        format!(
                            "invalid host.store_target: {}",
                            redact_uri_passwords_in_text(&e)
                        ),
                    )
                })?;
                is_noop_target(raw)
            }
            None => env_target_is_noop,
        };
        Ok(Self {
            hello_received: true,
            target_is_noop,
            can_read: params
                .granted
                .iter()
                .any(|c| c == Capability::GraphRead.as_str()),
            can_write: params
                .granted
                .iter()
                .any(|c| c == Capability::GraphWrite.as_str()),
            can_emit: params
                .granted
                .iter()
                .any(|c| c == Capability::EventsEmit.as_str()),
        })
    }

    fn authorize(&self, method: &str, params: &Value) -> Result<(), RpcError> {
        let deny = |msg: String| {
            rerr(
                RpcErrorCode::Forbidden,
                format!("{PERMISSION_DENIED_PREFIX}{msg}"),
            )
        };
        if !self.hello_received {
            return Err(deny(
                "agents Store bridge requires completed plugin.hello handshake".into(),
            ));
        }
        if self.target_is_noop {
            return Err(deny(
                "agents Store bridge disabled for noop store_target".into(),
            ));
        }
        match method {
            BRIDGE_METHOD_STORE_READ | BRIDGE_METHOD_STORE_TRY_READ_TABLE => {
                if !self.can_read {
                    return Err(deny(format!(
                        "agents Store bridge requires granted capability '{}'",
                        Capability::GraphRead.as_str()
                    )));
                }
            }
            BRIDGE_METHOD_STORE_COMMIT => {
                let parsed: BridgeCommitParams = serde_json::from_value(params.clone())
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
                let mut needs_write = !parsed.preconditions.is_empty();
                let mut needs_emit = false;
                for op in &parsed.ops {
                    if matches!(op, CommitOp::EmitEvent { .. }) {
                        needs_emit = true;
                    } else {
                        needs_write = true;
                    }
                }
                if needs_write && !self.can_write {
                    return Err(deny(format!(
                        "agents Store bridge requires granted capability '{}'",
                        Capability::GraphWrite.as_str()
                    )));
                }
                if needs_emit && !self.can_emit {
                    return Err(deny(format!(
                        "agents Store bridge requires granted capability '{}'",
                        Capability::EventsEmit.as_str()
                    )));
                }
            }
            BRIDGE_METHOD_STORE_ENSURE_TABLE | BRIDGE_METHOD_STORE_OPEN_SIBLING => {
                if !self.can_write {
                    return Err(deny(format!(
                        "agents Store bridge requires granted capability '{}'",
                        Capability::GraphWrite.as_str()
                    )));
                }
            }
            other => {
                return Err(deny(format!(
                    "unsupported agents Store bridge method '{other}'"
                )));
            }
        }
        Ok(())
    }
}

struct BridgeRuntimeCtx {
    peer_slot: PluginPeerSlot,
    state: Arc<Mutex<AgentsBridgeState>>,
    handle_slot: Arc<Mutex<Option<tokio::runtime::Handle>>>,
    env_target_is_noop: bool,
}

struct BridgeCloseGuard(Arc<AtomicBool>);

impl Drop for BridgeCloseGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn new_bridge_store(env_target_is_noop: bool) -> (Arc<dyn StoreBackend>, BridgeRuntimeCtx, Arc<AtomicBool>) {
    let peer_slot = PluginPeerSlot::new();
    let state = Arc::new(Mutex::new(AgentsBridgeState::default()));
    let closed = Arc::new(AtomicBool::new(false));
    let handle_slot = Arc::new(Mutex::new(tokio::runtime::Handle::try_current().ok()));
    let call_peer = peer_slot.clone();
    let call_state = Arc::clone(&state);
    let call_closed = Arc::clone(&closed);
    let call_handle = Arc::clone(&handle_slot);
    let backend: Arc<dyn StoreBackend> = Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            if call_closed.load(Ordering::Acquire) {
                return Err(rerr(
                    RpcErrorCode::InternalError,
                    "agents Store bridge is closed",
                ));
            }
            lock_or_recover(&call_state).authorize(method, &params)?;
            let handle = lock_or_recover(&call_handle)
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok())
                .ok_or_else(|| {
                    rerr(
                        RpcErrorCode::InternalError,
                        "agents Store bridge Tokio runtime unavailable",
                    )
                })?;
            let slot = call_peer.clone();
            let cancel = slot.stop.clone();
            let method_owned = method.to_string();
            handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        rerr(
                            RpcErrorCode::InternalError,
                            "timed out waiting for agents Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        rerr(
                            RpcErrorCode::InternalError,
                            "agents Store bridge peer disconnected",
                        )
                    })?
                    .clone();
                peer.call(&method_owned, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                    .await
            })
        },
    )));
    let ctx = BridgeRuntimeCtx {
        peer_slot,
        state,
        handle_slot,
        env_target_is_noop,
    };
    (backend, ctx, closed)
}

pub const METHOD_AGENTS_WIRE_SCHEMAS: &str = "agents/wire_schemas";
pub const METHOD_AGENTS_SANDBOX_STATUS: &str = "agents/sandbox_status";
pub const METHOD_AGENTS_DASHBOARD: &str = "agents/dashboard";
pub const METHOD_AGENTS_RUNTIMES_LIST: &str = "agents/runtimes_list";
pub const METHOD_AGENTS_PROFILES_LIST: &str = "agents/profiles_list";
pub const METHOD_AGENTS_SESSIONS_LIST: &str = "agents/sessions_list";
pub const METHOD_AGENTS_SESSION_GET: &str = "agents/session_get";
pub const METHOD_AGENTS_SESSION_CREATE: &str = "agents/session_create";
pub const METHOD_AGENTS_SESSION_RESUME: &str = "agents/session_resume";
pub const METHOD_AGENTS_SESSION_FORK: &str = "agents/session_fork";
pub const METHOD_AGENTS_SESSION_REVERT: &str = "agents/session_revert";
pub const METHOD_AGENTS_SESSION_CLOSE: &str = "agents/session_close";
pub const METHOD_AGENTS_TURN_START: &str = "agents/turn_start";
pub const METHOD_AGENTS_TURN_STEER: &str = "agents/turn_steer";
pub const METHOD_AGENTS_TURN_CANCEL: &str = "agents/turn_cancel";
pub const METHOD_AGENTS_TAPE_READ: &str = "agents/tape_read";
pub const METHOD_AGENTS_CHECKPOINTS_LIST: &str = "agents/checkpoints_list";
pub const METHOD_AGENTS_INTERACTIONS_LIST: &str = "agents/interactions_list";
pub const METHOD_AGENTS_INTERACTION_RESOLVE: &str = "agents/interaction_resolve";
pub const METHOD_AGENTS_USAGE_SNAPSHOT: &str = "agents/usage_snapshot";
pub const METHOD_AGENTS_USAGE_SUMMARY: &str = "agents/usage_summary";
pub const METHOD_AGENTS_QUOTA_WAKES_LIST: &str = "agents/quota_wakes_list";
pub const METHOD_AGENTS_QUOTA_WAKE_CANCEL: &str = "agents/quota_wake_cancel";
pub const METHOD_AGENTS_QUOTA_WAKES_TICK: &str = "agents/quota_wakes_tick";
pub const METHOD_AGENTS_QUOTA_OVERVIEW: &str = "agents/quota_overview";
pub const METHOD_AGENTS_SYNC_RUNTIMES: &str = "agents/sync_runtimes";
pub const METHOD_AGENTS_EVENT_INGEST: &str = "agents/event_ingest";
pub const METHOD_HOST_AGENT_RUNTIME_CALL: &str = "host/agent_runtime_call";
pub const METHOD_HOST_AGENT_WAITING: &str = "host/agent_waiting";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellSandboxStatus {
    pub available: bool,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landlock_abi: Option<u32>,
    pub network_isolation: shell_sandbox::NetworkIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<shell_sandbox::SandboxAvailability> for ShellSandboxStatus {
    fn from(availability: shell_sandbox::SandboxAvailability) -> Self {
        match availability {
            shell_sandbox::SandboxAvailability::Available {
                backend,
                fallback,
                network_isolation,
            } => {
                let landlock_abi = match &backend {
                    shell_sandbox::SandboxBackend::Landlock { abi } => Some(*abi),
                    _ => None,
                };
                Self {
                    available: true,
                    backend: backend.label().to_string(),
                    fallback: fallback.as_ref().map(|fb| fb.label().to_string()),
                    landlock_abi,
                    network_isolation,
                    reason: None,
                }
            }
            shell_sandbox::SandboxAvailability::Unavailable { reason } => {
                let backend = shell_sandbox::SandboxBackend::Unavailable {
                    reason: String::new(),
                }
                .label()
                .to_string();
                Self {
                    available: false,
                    backend,
                    fallback: None,
                    landlock_abi: None,
                    network_isolation: shell_sandbox::NetworkIsolation::None,
                    reason: Some(reason),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SyncRuntimesParams {
    pub plugin_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_root: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_generations: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncRuntimesResult {
    pub coordinator: AgentsCoordinatorConfig,
    pub runtimes: Vec<AgentRuntimeDescriptor>,
    pub profiles: Vec<ComposedAgentProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaOverviewParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventIngestResult {
    pub delivered: bool,
}

async fn call_host_rpc(
    slot: &std::sync::Mutex<Option<PluginEmitter>>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let emitter = impromptu_core::lock_or_recover(slot)
        .clone()
        .ok_or_else(|| "agents host RPC channel not yet initialized".to_string())?;
    let peer = emitter
        .peer_slot()
        .wait()
        .await
        .ok_or_else(|| format!("plugin RPC peer closed before calling '{method}'"))?;
    peer.call(
        method,
        params,
        Some(std::time::Duration::from_secs(30)),
        None,
    )
    .await
    .map_err(|e| e.message)
}

struct HostPeerRuntimeCaller(Arc<std::sync::Mutex<Option<PluginEmitter>>>);

#[async_trait::async_trait]
impl RpcAgentRuntimeCaller for HostPeerRuntimeCaller {
    async fn call_runtime_rpc(
        &self,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        call_host_rpc(
            &self.0,
            METHOD_HOST_AGENT_RUNTIME_CALL,
            serde_json::json!({
                "plugin_id": plugin_id,
                "method": method,
                "params": params,
            }),
        )
        .await
    }
}

struct HostWaitingHandler(Arc<std::sync::Mutex<Option<PluginEmitter>>>);

#[async_trait::async_trait]
impl McpWaitingHandler for HostWaitingHandler {
    async fn plan_initial_waits(
        &self,
        caller: &Caller,
        node_id: &str,
        targets: &[String],
    ) -> Result<PlannedWaitOps, String> {
        let val = call_host_rpc(
            &self.0,
            METHOD_HOST_AGENT_WAITING,
            serde_json::json!({
                "op": "plan_initial",
                "caller": caller.principal,
                "node_id": node_id,
                "targets": targets,
            }),
        )
        .await?;
        serde_json::from_value(val)
            .map_err(|e| format!("invalid {METHOD_HOST_AGENT_WAITING} plan_initial response: {e}"))
    }

    async fn set_waiting_on(
        &self,
        _store: &Arc<dyn StoreBackend>,
        caller: &Caller,
        request: Value,
    ) -> Result<Value, String> {
        call_host_rpc(
            &self.0,
            METHOD_HOST_AGENT_WAITING,
            serde_json::json!({
                "op": "set",
                "caller": caller.principal,
                "request": request,
            }),
        )
        .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionGetParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionRevertParams {
    pub session_id: String,
    pub checkpoint_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnStartParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<wire::ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnStartResult {
    pub session_id: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TurnOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnSteerParams {
    pub session_id: String,
    pub turn_id: String,
    pub prompt: String,
    #[serde(default)]
    pub scope_id: Option<String>,
    #[serde(default)]
    pub steered_by: Option<String>,
    #[serde(default)]
    pub partial_text: Option<String>,
    #[serde(default)]
    pub last_trace_seq: Option<u64>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnCancelParams {
    pub session_id: String,
    #[serde(default)]
    pub reason: Option<CancelReason>,
    #[serde(default)]
    pub scope_id: Option<String>,
    #[serde(default)]
    pub aborted_by: Option<String>,
    #[serde(default)]
    pub partial_text: Option<String>,
    #[serde(default)]
    pub last_trace_seq: Option<u64>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionFilterParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub active_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaWakesTickParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaWakeCancelResult {
    pub session_id: String,
    pub cancelled: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsUsageSummary {
    pub total_events: usize,
    pub billed_usd: f64,
    pub shadow_usd: f64,
    pub buckets: Vec<BucketUsageSummary>,
    pub events: Vec<AgentUsageEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsDashboardSnapshot {
    pub coordinator: AgentsCoordinatorConfig,
    pub runtimes: Vec<AgentRuntimeDescriptor>,
    pub profiles: Vec<ComposedAgentProfile>,
    pub sessions: Vec<AgentSessionRecord>,
    pub pending_interactions: Vec<PendingInteractionInfo>,
    pub quota_wakes: Vec<QuotaAutoResumeRecord>,
    pub usage: AgentsUsageSummary,
    pub generated_at_ms: i64,
}

pub fn build_usage_summary(coord: &AgentCoordinator) -> AgentsUsageSummary {
    let ub = coord.usage_bridge();
    let buckets = ub.all_bucket_summaries();
    let events = ub.events();
    let mut billed_usd = 0.0_f64;
    let mut shadow_usd = 0.0_f64;
    for b in &buckets {
        billed_usd += b.billed_usd;
        shadow_usd += b.shadow_usd;
    }
    AgentsUsageSummary {
        total_events: events.len(),
        billed_usd,
        shadow_usd,
        buckets,
        events,
    }
}

pub fn build_dashboard_snapshot(coord: &AgentCoordinator) -> Result<AgentsDashboardSnapshot, String> {
    let sessions = coord.list_sessions()?;
    let mut pending_interactions = Vec::new();
    for s in &sessions {
        pending_interactions.extend(coord.inbox_broker().pending_for_session(&s.session_id));
    }
    pending_interactions.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.interaction_id.cmp(&b.interaction_id))
    });
    Ok(AgentsDashboardSnapshot {
        coordinator: coord.registry().coordinator_config(),
        runtimes: coord.registry().list_runtimes(),
        profiles: coord.registry().list_profiles(),
        sessions,
        pending_interactions,
        quota_wakes: coord.list_quota_auto_resumes(None, false)?,
        usage: build_usage_summary(coord),
        generated_at_ms: epoch_now_ms(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapeReadParams {
    pub session_id: String,
    #[serde(default)]
    pub after_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionResolveParams {
    pub interaction_id: String,
    pub decision: InteractionDecision,
    /// Verified `human:<id>` principal forwarded by a trusted host (`ui-plugin-host` or `store`).
    /// Non-trusted or agent-bound RPC hosts cannot assert a different principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_principal: Option<String>,
}

#[derive(Clone)]
pub struct Agents {
    coordinator: Arc<AgentCoordinator>,
}

impl Agents {
    pub fn new(coordinator: Arc<AgentCoordinator>) -> Self {
        Self { coordinator }
    }
    pub fn with_store(store: Arc<dyn StoreBackend>) -> Result<Self, String> {
        Ok(Self {
            coordinator: Arc::new(AgentCoordinator::new(store, Caller::agent(PLUGIN_NAME)?)?),
        })
    }
    pub fn from_host(store_host: &dyn PluginStoreHost) -> Result<Self, String> {
        Self::with_store(store_host.in_memory_backend())
    }
    pub fn coordinator(&self) -> &Arc<AgentCoordinator> {
        &self.coordinator
    }
}

impl Plugin for Agents {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }
    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.extensions.insert(Arc::clone(&self.coordinator));
        ctx.declare_plugin_contract(
            PluginContractMeta::new(PLUGIN_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(AGENTS_BIN_NAME)
                .description(
                    "Thin L1 peer-agent coordinator and [contracts] agent_runtime = 1 seam",
                ),
        );
        Ok(())
    }
}

fn rerr(code: RpcErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg.into())
}

fn apply_rpc_coordinator_config(
    coord: &AgentCoordinator,
    config: &Value,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<bool, RpcError> {
    let entry = group_configs.get(PLUGIN_NAME);
    let enabled = entry.is_none_or(|g| g.enabled);
    let mut merged = serde_json::Map::new();
    let mut saw_layer = false;
    for (label, layer) in [
        ("plugins.agents", Some(config)),
        ("group_configs.agents.config", entry.map(|g| &g.config)),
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
        // The host merges top-level `[agents.<id>]` profile tables into `config` and
        // `group_configs.agents.config` alongside `[plugins.agents]` (same plugin name).
        // `AgentsCoordinatorConfig` has no object-valued fields, so peel off unknown object
        // entries into a synthetic `[agents]` map and validate peer profiles fail-closed via
        // `AgentsConfigSet::from_root_value` (while keeping wrong-typed known fields and unknown
        // scalar/array keys in `merged` so `deny_unknown_fields` still rejects them, and
        // `[plugins.agents]` itself is validated directly from `config_root` at boot and sync).
        let schema_val = serde_json::to_value(schemars::schema_for!(AgentsCoordinatorConfig))
            .map_err(|e| rerr(RpcErrorCode::InternalError, e.to_string()))?;
        let Some(known_props) = schema_val.get("properties").and_then(Value::as_object) else {
            return Err(rerr(
                RpcErrorCode::InternalError,
                "AgentsCoordinatorConfig schema must expose object properties",
            ));
        };
        let mut agent_tables = serde_json::Map::new();
        merged.retain(|k, v| {
            if !known_props.contains_key(k) && v.is_object() {
                agent_tables.insert(k.clone(), v.clone());
                false
            } else {
                true
            }
        });
        if !agent_tables.is_empty() {
            AgentsConfigSet::from_root_value(&serde_json::json!({ "agents": agent_tables }))
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
        }
        let mut coordinator =
            serde_json::from_value::<AgentsCoordinatorConfig>(Value::Object(merged))
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?
                .validated()
                .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
        let mut next = coord.registry().config();
        // Defer `default_agent` until `agents/sync_runtimes` binds peer runtimes and profiles so
        // registering runtimes one by one (e.g. `acp` before `claude`) or reloading while a preset
        // runtime is disabled does not fail mid-sync.
        if let Some(def) = coordinator.default_agent.as_deref() {
            let no_runtimes = coord.registry().list_runtimes().is_empty();
            let pending_profile = agent_tables.contains_key(def)
                && !coord
                    .registry()
                    .list_profiles()
                    .iter()
                    .any(|p| p.agent_id == def);
            let disabled_preset = coordinator.auto_register_default_presets
                && !agent_tables.contains_key(def)
                && !next.agents.contains_key(def)
                && next.plugin_enabled.get(def).copied() == Some(false);
            if no_runtimes || pending_profile || disabled_preset {
                coordinator.default_agent = None;
            }
        }
        next.coordinator = coordinator;
        coord
            .apply_config(next)
            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e.to_string()))?;
    }
    Ok(enabled)
}

const UI_PLUGIN_HOST_AGENT_ID: &str = "ui-plugin-host";

#[derive(Clone, Debug, Default)]
struct RpcHostIdentity {
    is_trusted_host: bool,
    host_caller: Option<Caller>,
}

impl RpcHostIdentity {
    fn from_hello(params: &HelloParams, env_principal: Option<&str>) -> Self {
        let explicit_principal = params
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| env_principal.map(str::trim).filter(|s| !s.is_empty()));
        let agent_id = params.agent_id.trim();
        let principal_raw = explicit_principal.or((!agent_id.is_empty()).then_some(agent_id));
        let is_store_host = principal_raw.is_some_and(|s| s.eq_ignore_ascii_case(STORE_PRINCIPAL));
        let explicit_is_human =
            explicit_principal.is_some_and(|p| is_human_principal(&p.to_ascii_lowercase()));
        let is_ui_host = agent_id == UI_PLUGIN_HOST_AGENT_ID
            && (explicit_principal.is_none() || explicit_is_human);
        let is_trusted_host = is_store_host || is_ui_host;
        let host_caller = if is_trusted_host {
            None
        } else {
            principal_raw.and_then(|raw| Caller::from_external(raw).ok())
        };
        Self {
            is_trusted_host,
            host_caller,
        }
    }

    fn resolve_human_caller(&self, caller_principal: Option<&str>) -> Result<Caller, RpcError> {
        let forbid = |msg: String| rerr(RpcErrorCode::Forbidden, format!("[forbidden] {msg}"));
        let requested = caller_principal.map(str::trim).filter(|s| !s.is_empty());
        if self.is_trusted_host {
            let Some(raw) = requested else {
                return Err(forbid(
                    "permission denied: trusted-host agents/interaction_resolve requires an explicit 'human:<id>' caller_principal"
                        .into(),
                ));
            };
            let caller = Caller::from_external(raw).map_err(|e| {
                forbid(format!(
                    "permission denied: invalid caller_principal '{raw}': {e}"
                ))
            })?;
            if !caller.is_human() {
                return Err(forbid(format!(
                    "permission denied: caller_principal '{}' must be 'human:<id>'",
                    caller.principal
                )));
            }
            return Ok(caller);
        }
        let Some(ref hc) = self.host_caller else {
            return Err(forbid(
                "permission denied: only verified human callers may resolve agent interactions"
                    .into(),
            ));
        };
        if !hc.is_human() {
            return Err(forbid(format!(
                "permission denied: principal '{}' is not human; only human principals may resolve agent interactions",
                hc.principal
            )));
        }
        if let Some(raw) = requested {
            let req_caller = Caller::from_external(raw).map_err(|e| {
                forbid(format!(
                    "permission denied: invalid caller_principal '{raw}': {e}"
                ))
            })?;
            if !req_caller.principal.eq_ignore_ascii_case(&hc.principal) {
                return Err(forbid(format!(
                    "permission denied: caller '{}' cannot assert mismatched caller_principal '{raw}'",
                    hc.principal
                )));
            }
        }
        Ok(hc.clone())
    }
}

pub fn plugin_builder_with(coord: Arc<AgentCoordinator>) -> PluginBuilder {
    let standing = StandingSupervisor::new(Arc::clone(&coord), StandingSupervisorConfig::default());
    plugin_builder_with_standing(coord, standing)
}

pub fn plugin_builder_with_standing(
    coord: Arc<AgentCoordinator>,
    standing: StandingSupervisor,
) -> PluginBuilder {
    plugin_builder_with_standing_and_env(coord, standing, None, None)
}

fn plugin_builder_with_standing_and_env(
    coord: Arc<AgentCoordinator>,
    standing: StandingSupervisor,
    env_principal: Option<String>,
    bridge_ctx: Option<BridgeRuntimeCtx>,
) -> PluginBuilder {
    let (c0, c1, c2, c3, c4, c5, c6, c7, c8) = (
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord.clone(),
        coord,
    );
    let host_identity: Arc<Mutex<Option<RpcHostIdentity>>> = Arc::new(Mutex::new(None));
    let hello_host = Arc::clone(&host_identity);
    let resolve_host = Arc::clone(&host_identity);
    let (peer_slot, hello_bridge) = match bridge_ctx {
        Some(ctx) => (
            Some(ctx.peer_slot),
            Some((ctx.state, ctx.handle_slot, ctx.env_target_is_noop)),
        ),
        None => (None, None),
    };
    let mut base_builder = PluginBuilder::new(PLUGIN_NAME).version(PLUGIN_VERSION);
    if let Some(slot) = peer_slot {
        base_builder = base_builder.with_slot(slot);
    }
    let builder = base_builder
        .config::<AgentsCoordinatorConfig>()
        .on_hello(move |p: HelloParams, _reply, _peer| {
            if let Some((ref st, ref hslot, env_noop)) = hello_bridge {
                let next = AgentsBridgeState::from_hello(&p, env_noop)?;
                *lock_or_recover(st) = next;
                let mut h = lock_or_recover(hslot);
                if h.is_none() {
                    *h = tokio::runtime::Handle::try_current().ok();
                }
            }
            {
                let mut slot = lock_or_recover(&hello_host);
                if slot.is_none() {
                    *slot = Some(RpcHostIdentity::from_hello(&p, env_principal.as_deref()));
                }
            }
            apply_rpc_coordinator_config(&c0, &p.config, &p.group_configs).map(|_| ())
        })
        .on_config_reload(move |p: ConfigReloadParams| {
            let c = c8.clone();
            async move {
                let enabled = apply_rpc_coordinator_config(&c, &p.config, &p.group_configs)?;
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
        .rpc_method(METHOD_AGENTS_WIRE_SCHEMAS, |_: EmptyParams| async move {
            Ok(wire_schema_bundle())
        })
        .rpc_method(METHOD_AGENTS_SANDBOX_STATUS, |_: EmptyParams| async move {
            tokio::task::spawn_blocking(|| {
                ShellSandboxStatus::from(shell_sandbox::probe_availability())
            })
            .await
            .map_err(|e| rerr(RpcErrorCode::InternalError, format!("sandbox probe task failed: {e}")))
        })
        .rpc_method(METHOD_AGENTS_RUNTIMES_LIST, move |_: EmptyParams| {
            let c = c1.clone();
            async move { Ok(c.registry().list_runtimes()) }
        })
        .rpc_method(METHOD_AGENTS_PROFILES_LIST, move |_: EmptyParams| {
            let c = c2.clone();
            async move { Ok(c.registry().list_profiles()) }
        })
        .rpc_method(METHOD_AGENTS_SESSIONS_LIST, move |_: EmptyParams| {
            let c = c3.clone();
            async move { run_rpc_store_blocking(RpcErrorCode::InternalError, move || c.list_sessions()).await }
        })
        .rpc_method(METHOD_AGENTS_SESSION_GET, move |p: SessionGetParams| {
            let c = c4.clone();
            async move {
                run_rpc_store_blocking(RpcErrorCode::InternalError, move || {
                    c.get_session(&p.session_id)
                })
                .await
            }
        })
        .rpc_method(METHOD_AGENTS_TAPE_READ, move |p: TapeReadParams| {
            let c = c5.clone();
            async move {
                run_rpc_store_blocking(RpcErrorCode::InternalError, move || {
                    c.read_tape(&p.session_id, p.after_seq, p.limit)
                })
                .await
            }
        })
        .rpc_method(
            METHOD_AGENTS_INTERACTION_RESOLVE,
            move |p: InteractionResolveParams| {
                let c = c6.clone();
                let host = lock_or_recover(&resolve_host).clone().unwrap_or_default();
                async move {
                    let caller = host.resolve_human_caller(p.caller_principal.as_deref())?;
                    let mut decision = p.decision;
                    decision.decided_by = Some(caller.principal.clone());
                    let iid = p.interaction_id;
                    tokio::task::spawn_blocking(move || {
                        c.resolve_interaction_as(&caller, &iid, decision)
                    })
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InternalError, e.to_string()))?
                    .map_err(|e| {
                        if e.starts_with(PERMISSION_DENIED_PREFIX) {
                            rerr(RpcErrorCode::Forbidden, format!("[forbidden] {e}"))
                        } else {
                            rerr(RpcErrorCode::InvalidParams, e)
                        }
                    })
                }
            },
        )
        .rpc_method(METHOD_AGENTS_USAGE_SNAPSHOT, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    c.usage_snapshot(&p.session_id)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_DASHBOARD, {
            let c = c7.clone();
            move |_: EmptyParams| {
                let c = c.clone();
                async move {
                    run_rpc_store_blocking(RpcErrorCode::InternalError, move || {
                        build_dashboard_snapshot(&c)
                    })
                    .await
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_CREATE, {
            let c = c7.clone();
            move |req: CreateSessionRequest| {
                let c = c.clone();
                async move {
                    c.create_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_RESUME, {
            let c = c7.clone();
            move |req: ResumeSessionRequest| {
                let c = c.clone();
                async move {
                    c.resume_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_FORK, {
            let c = c7.clone();
            move |req: ForkSessionRequest| {
                let c = c.clone();
                async move {
                    c.fork_session(req)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_REVERT, {
            let c = c7.clone();
            move |p: SessionRevertParams| {
                let c = c.clone();
                async move {
                    c.revert_session_detailed(&p.session_id, &p.checkpoint_id)
                        .await
                        .map_err(|e| {
                            RpcError::with_data(
                                RpcErrorCode::InvalidParams,
                                e.to_string(),
                                serde_json::json!({
                                    "code": e.code.as_str(),
                                    "message": e.message,
                                }),
                            )
                        })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_SESSION_CLOSE, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    c.close_session(&p.session_id)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_START, {
            let c = c7.clone();
            move |p: TurnStartParams| {
                let c = c.clone();
                async move {
                    let turn_id = match p.turn_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        Some(id) => id.to_string(),
                        None => {
                            let uid = generate_random_uid()
                                .map_err(|e| rerr(RpcErrorCode::InternalError, e))?;
                            format!("turn-{}", &uid[..12])
                        }
                    };
                    let mut input = TurnInput::new(turn_id.clone(), p.prompt);
                    input.attachments = p.attachments;
                    input.model_override = p.model_override;
                    input.effort_override = p.effort_override;
                    let handle = c
                        .start_turn(&p.session_id, input)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    let outcome = if p.wait {
                        Some(
                            handle
                                .wait()
                                .await
                                .map_err(|e| rerr(RpcErrorCode::InternalError, e))?,
                        )
                    } else {
                        None
                    };
                    Ok(TurnStartResult {
                        session_id: p.session_id,
                        turn_id,
                        outcome,
                    })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_STEER, {
            let c = c7.clone();
            move |p: TurnSteerParams| {
                let c = c.clone();
                async move {
                    let pre_session = {
                        let pre_c = c.clone();
                        let pre_sid = p.session_id.clone();
                        tokio::task::spawn_blocking(move || pre_c.get_session(&pre_sid))
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                    };
                    c.steer_turn(
                        &p.session_id,
                        SteerInput {
                            turn_id: p.turn_id.clone(),
                            prompt: p.prompt,
                        },
                    )
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    if let Some(rec) = pre_session {
                        let scope_id = p.scope_id.unwrap_or_else(|| {
                            queued_inputs::scope_id_for_session(
                                &rec.session_id,
                                p.thread_id.as_deref().or(rec.thread_id.as_deref()),
                            )
                        });
                        let partial = p.partial_text.and_then(|text| {
                            let seq = p.last_trace_seq.unwrap_or(0);
                            (seq > 0 && !text.is_empty()).then(|| queued_inputs::AbortedPartialOutput {
                                message_id: None,
                                text,
                                last_trace_seq: seq,
                                thread_id: p.thread_id.or_else(|| rec.thread_id.clone()),
                                channel: p.channel,
                                author: p.author,
                            })
                        });
                        let exec = rec.effective_principal().to_string();
                        let abort_params = queued_inputs::AbortTurnParams {
                            turn_id: p.turn_id,
                            scope_id,
                            target_agent: Some(exec.clone()),
                            aborted_by: p.steered_by.unwrap_or_else(|| exec.clone()),
                            abort_reason: "steer".to_string(),
                            partial,
                            lease_precondition: None,
                            update_turn_checkpoint: true,
                            now_ms: None,
                        };
                        let _ = tokio::task::spawn_blocking(move || {
                            queued_inputs::abort_turn_atomically(c.store().as_ref(), &exec, abort_params)
                        })
                        .await;
                    }
                    Ok(wire::AckResult { ok: true })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_TURN_CANCEL, {
            let c = c7.clone();
            move |p: TurnCancelParams| {
                let c = c.clone();
                async move {
                    let pre_session = {
                        let pre_c = c.clone();
                        let pre_sid = p.session_id.clone();
                        tokio::task::spawn_blocking(move || pre_c.get_session(&pre_sid))
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                    };
                    let reason = p.reason.unwrap_or(CancelReason::UserRequested);
                    let updated = c
                        .cancel_turn(&p.session_id, reason)
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    if let Some(rec) = pre_session {
                        if let Some(tid) = rec.active_turn_id.as_deref().filter(|s| !s.is_empty()) {
                            let scope_id = p.scope_id.unwrap_or_else(|| {
                                queued_inputs::scope_id_for_session(
                                    &rec.session_id,
                                    p.thread_id.as_deref().or(rec.thread_id.as_deref()),
                                )
                            });
                            let partial = p.partial_text.and_then(|text| {
                                let seq = p.last_trace_seq.unwrap_or(0);
                                (seq > 0 && !text.is_empty()).then(|| {
                                    queued_inputs::AbortedPartialOutput {
                                        message_id: None,
                                        text,
                                        last_trace_seq: seq,
                                        thread_id: p.thread_id.or_else(|| rec.thread_id.clone()),
                                        channel: p.channel,
                                        author: p.author,
                                    }
                                })
                            });
                            let exec = rec.effective_principal().to_string();
                            let abort_params = queued_inputs::AbortTurnParams {
                                turn_id: tid.to_string(),
                                scope_id,
                                target_agent: Some(exec.clone()),
                                aborted_by: p.aborted_by.unwrap_or_else(|| exec.clone()),
                                abort_reason: reason.as_str().to_string(),
                                partial,
                                lease_precondition: None,
                                update_turn_checkpoint: true,
                                now_ms: None,
                            };
                            let _ = tokio::task::spawn_blocking(move || {
                                queued_inputs::abort_turn_atomically(c.store().as_ref(), &exec, abort_params)
                            })
                            .await;
                        }
                    }
                    Ok(updated)
                }
            }
        })
        .rpc_method(METHOD_AGENTS_CHECKPOINTS_LIST, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    run_rpc_store_blocking(RpcErrorCode::InvalidParams, move || {
                        c.list_file_checkpoints(&p.session_id)
                            .map_err(|e| e.to_string())
                    })
                    .await
                }
            }
        })
        .rpc_method(METHOD_AGENTS_INTERACTIONS_LIST, {
            let c = c7.clone();
            move |p: SessionFilterParams| {
                let c = c.clone();
                async move {
                    let mut out = Vec::new();
                    match p.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(sid) => out.extend(c.inbox_broker().pending_for_session(sid)),
                        None => {
                            let list_c = c.clone();
                            let sessions = run_rpc_store_blocking(
                                RpcErrorCode::InternalError,
                                move || list_c.list_sessions(),
                            )
                            .await?;
                            for s in sessions {
                                out.extend(c.inbox_broker().pending_for_session(&s.session_id));
                            }
                        }
                    }
                    Ok(out)
                }
            }
        })
        .rpc_method(METHOD_AGENTS_USAGE_SUMMARY, {
            let c = c7.clone();
            move |_: EmptyParams| {
                let c = c.clone();
                async move { Ok(build_usage_summary(&c)) }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKES_LIST, {
            let c = c7.clone();
            move |p: SessionFilterParams| {
                let c = c.clone();
                async move {
                    run_rpc_store_blocking(RpcErrorCode::InternalError, move || {
                        c.list_quota_auto_resumes(p.session_id.as_deref(), p.active_only)
                    })
                    .await
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKE_CANCEL, {
            let c = c7.clone();
            move |p: SessionGetParams| {
                let c = c.clone();
                async move {
                    let sid = p.session_id.clone();
                    let cancelled = run_rpc_store_blocking(RpcErrorCode::InvalidParams, move || {
                        c.cancel_quota_auto_resume(&sid)
                    })
                    .await?;
                    Ok(QuotaWakeCancelResult {
                        session_id: p.session_id,
                        cancelled,
                    })
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_WAKES_TICK, {
            let c = c7.clone();
            move |p: QuotaWakesTickParams| {
                let c = c.clone();
                async move {
                    let outcomes = c
                        .tick_due_cron_triggers(p.now_ms.unwrap_or_else(epoch_now_ms))
                        .await
                        .map_err(|e| rerr(RpcErrorCode::InternalError, e))?;
                    let encoded: Vec<Value> = outcomes
                        .into_iter()
                        .map(|r| match r {
                            Ok(o) => serde_json::json!({
                                "ok": true,
                                "trigger_id": o.trigger_id,
                                "session_id": o.session_id,
                                "resumed": o.resumed,
                                "turn_id": o.turn_id,
                                "fire_count": o.fire_count,
                                "next_fire_at_ms": o.next_fire_at_ms,
                                "status": o.status.as_str(),
                            }),
                            Err(err) => serde_json::json!({ "ok": false, "error": err }),
                        })
                        .collect();
                    Ok(encoded)
                }
            }
        })
        .rpc_method(METHOD_AGENTS_QUOTA_OVERVIEW, {
            let c = c7.clone();
            move |p: QuotaOverviewParams| {
                let c = c.clone();
                async move {
                    let sid = p
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let bk = p
                        .bucket_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    if let Some(ref s) = sid {
                        c.usage_snapshot(s)
                            .await
                            .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                    }
                    let summary = build_usage_summary(&c);
                    let buckets: Vec<_> = summary
                        .buckets
                        .into_iter()
                        .filter(|b| bk.as_deref().is_none_or(|f| b.effective_bucket_key == f))
                        .collect();
                    let quota_profiles: Vec<_> = c
                        .usage_bridge()
                        .quota_profiles()
                        .into_iter()
                        .filter(|x| bk.as_deref().is_none_or(|f| x.bucket_key == f))
                        .collect();
                    let quota_snapshots: Vec<_> = c
                        .usage_bridge()
                        .quota_snapshots()
                        .into_iter()
                        .filter(|x| bk.as_deref().is_none_or(|f| x.bucket_key == f))
                        .collect();
                    let raw_wakes = {
                        let qw_c = c.clone();
                        let qw_sid = sid.clone();
                        run_rpc_store_blocking(RpcErrorCode::InternalError, move || {
                            qw_c.list_quota_auto_resumes(qw_sid.as_deref(), false)
                        })
                        .await?
                    };
                    let quota_wakes: Vec<_> = raw_wakes
                        .into_iter()
                        .filter(|w| bk.as_deref().is_none_or(|f| w.effective_bucket_key == f))
                        .collect();
                    let session_usage = sid.as_deref().map(|s| c.usage_bridge().session_snapshot(s));
                    Ok(serde_json::json!({
                        "now_ms": epoch_now_ms(),
                        "total_events": summary.total_events,
                        "billed_usd": summary.billed_usd,
                        "shadow_usd": summary.shadow_usd,
                        "buckets": buckets,
                        "quota_profiles": quota_profiles,
                        "quota_snapshots": quota_snapshots,
                        "quota_wakes": quota_wakes,
                        "session_usage": session_usage,
                        "auto_resume_policy": c.quota_auto_resume_policy(),
                    }))
                }
            }
        });
    let emitter_slot: Arc<std::sync::Mutex<Option<PluginEmitter>>> =
        Arc::new(std::sync::Mutex::new(None));
    c7.set_waiting_handler_if_unset(Arc::new(HostWaitingHandler(Arc::clone(&emitter_slot))));
    let sync_slot = Arc::clone(&emitter_slot);
    let source_slot = Arc::clone(&emitter_slot);
    let sync_coord = c7.clone();
    let sync_standing = standing.clone();
    let ingest_coord = c7.clone();
    let source_coord = c7;
    let source_standing = standing;
    builder
        .rpc_method(METHOD_AGENTS_SYNC_RUNTIMES, move |p: SyncRuntimesParams| {
            let c = sync_coord.clone();
            let sup = sync_standing.clone();
            let slot = Arc::clone(&sync_slot);
            async move {
                let caller: Arc<dyn RpcAgentRuntimeCaller> = Arc::new(HostPeerRuntimeCaller(slot));
                let mut warnings = c
                    .sync_rpc_runtimes_with_generations(
                        &p.plugin_ids,
                        p.runtime_generations.as_ref(),
                        caller,
                    )
                    .await;
                if let Some(root) = p.config_root {
                    match AgentsConfigSet::from_root_value(&root) {
                        Ok(mut cfg) => {
                            let reg = c.registry();
                            let mut deferred = Vec::new();
                            let plugin_enabled = &cfg.plugin_enabled;
                            cfg.agents.retain(|aid, prof| {
                                let rt_enabled =
                                    plugin_enabled.get(&prof.runtime).copied().unwrap_or(true);
                                if !prof.enabled || (rt_enabled && reg.runtime(&prof.runtime).is_some())
                                {
                                    true
                                } else {
                                    deferred.push((aid.clone(), prof.runtime.clone()));
                                    false
                                }
                            });
                            for (aid, rid) in &deferred {
                                warnings.push(format!(
                                    "agents.{aid}.runtime: deferred because runtime '{rid}' is not currently registered or running"
                                ));
                            }
                            if let Some(def) = cfg.coordinator.default_agent.as_deref() {
                                let deferred_profile = deferred.iter().any(|(aid, _)| aid == def);
                                let disabled_preset =
                                    cfg.plugin_enabled.get(def).copied() == Some(false);
                                let deferred_preset =
                                    cfg.coordinator.auto_register_default_presets
                                        && !cfg.agents.contains_key(def)
                                        && (disabled_preset
                                            || (p.plugin_ids.iter().any(|id| id.trim() == def)
                                                && reg.runtime(def).is_none()));
                                if deferred_profile || deferred_preset {
                                    warnings.push(format!(
                                        "plugins.agents.default_agent: deferred '{def}' until its runtime is registered"
                                    ));
                                    cfg.coordinator.default_agent = None;
                                }
                            }
                            if let Err(err) = c.apply_config(cfg) {
                                warnings.push(err.to_string());
                            }
                        }
                        Err(err) => warnings.push(err.to_string()),
                    }
                }
                let deployments = c.registry().config().deployments;
                warnings.extend(sup.reconcile(&deployments).await);
                Ok(SyncRuntimesResult {
                    coordinator: c.registry().coordinator_config(),
                    runtimes: c.registry().list_runtimes(),
                    profiles: c.registry().list_profiles(),
                    warnings,
                })
            }
        })
        .rpc_method(METHOD_AGENTS_EVENT_INGEST, move |p: Value| {
            let router = ingest_coord.event_router().clone();
            async move {
                let delivered = router
                    .dispatch_value(p)
                    .await
                    .map_err(|e| rerr(RpcErrorCode::InvalidParams, e))?;
                Ok(EventIngestResult { delivered })
            }
        })
        .source(move |_host, emitter, stop| {
            *impromptu_core::lock_or_recover(&source_slot) = Some(emitter.clone());
            let c = source_coord.clone();
            let sup = source_standing.clone();
            async move {
                let mut rx = c.subscribe_events();
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        msg = rx.recv() => match msg {
                            Ok(env) => {
                                if let Ok(v) = serde_json::to_value(&env) {
                                    if let Some(peer) = emitter.peer_slot().wait().await {
                                        let _ = peer.notify(wire::NOTIFY_AGENT_EVENT, v).await;
                                    }
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        },
                    }
                }
                sup.shutdown().await;
            }
        })
}

pub fn plugin_builder() -> Result<PluginBuilder, String> {
    let (store, bridge_ctx, _closed) = new_bridge_store(false);
    let coord = Arc::new(AgentCoordinator::new(store, Caller::agent(PLUGIN_NAME)?)?);
    let standing = StandingSupervisor::new(Arc::clone(&coord), StandingSupervisorConfig::default());
    Ok(plugin_builder_with_standing_and_env(
        coord,
        standing,
        None,
        Some(bridge_ctx),
    ))
}

pub fn plugin_builder_from_host(store_host: &dyn PluginStoreHost) -> Result<PluginBuilder, String> {
    Ok(plugin_builder_with(Arc::clone(
        Agents::from_host(store_host)?.coordinator(),
    )))
}

pub async fn run_plugin_io_with_coordinator<R, W>(
    coordinator: Arc<AgentCoordinator>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let standing =
        StandingSupervisor::new(Arc::clone(&coordinator), StandingSupervisorConfig::default());
    let res = plugin_builder_with_standing(coordinator, standing.clone())
        .serve_io(reader, writer)
        .await;
    standing.shutdown().await;
    res
}

struct StoreReconnectCancelGuard(Arc<dyn StoreBackend>);

impl Drop for StoreReconnectCancelGuard {
    fn drop(&mut self) {
        self.0.cancel_reconnect();
    }
}

fn env_lookup(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

async fn run_plugin_io_inner<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let cfg_path = env_lookup(env, "IMP_CONFIG_PATH")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file());
    let raw_target =
        env_lookup(env, "IMP_STORE_TARGET").or_else(|| env_lookup(env, "IMP_STORE_PATH"));
    let (shared, bridge_ctx, _bridge_guard): (
        Arc<dyn StoreBackend>,
        Option<BridgeRuntimeCtx>,
        Option<BridgeCloseGuard>,
    ) = match store_host {
        Some(host) => {
            let backend = if let Some(raw) = raw_target {
                let store_sock =
                    env_lookup(env, STORE_SOCKET_ENV).map(std::path::PathBuf::from);
                if store_sock.is_none() && is_memory_target(&raw) {
                    host.in_memory_backend()
                } else {
                    let target = StoreTarget::parse(&raw).map_err(|e| {
                        format!(
                            "impromptu-agents: failed to open store: {}",
                            redact_uri_passwords_in_text(&e)
                        )
                    })?;
                    let redacted_raw = redact_uri_passwords_in_text(&raw);
                    let open_cfg = cfg_path.clone();
                    tokio::task::spawn_blocking(
                        move || -> Result<Arc<dyn StoreBackend>, String> {
                            host.open_from_config_with_socket(
                                &target,
                                open_cfg.as_deref(),
                                store_sock.as_deref(),
                            )
                        },
                    )
                    .await
                    .map_err(|e| {
                        format!(
                            "impromptu-agents: store open task failed for '{redacted_raw}': {e}"
                        )
                    })?
                    .map_err(|e| {
                        format!(
                            "impromptu-agents: failed to open store '{redacted_raw}': {}",
                            redact_uri_passwords_in_text(&e)
                        )
                    })?
                }
            } else {
                host.in_memory_backend()
            };
            (backend, None, None)
        }
        None => {
            let env_noop = match raw_target {
                Some(ref raw) => {
                    let _ = StoreTarget::parse(raw).map_err(|e| {
                        format!(
                            "impromptu-agents: invalid store target: {}",
                            redact_uri_passwords_in_text(&e)
                        )
                    })?;
                    is_noop_target(raw)
                }
                None => false,
            };
            let (backend, ctx, closed) = new_bridge_store(env_noop);
            (backend, Some(ctx), Some(BridgeCloseGuard(closed)))
        }
    };
    let _reconnect_guard = StoreReconnectCancelGuard(Arc::clone(&shared));
    let mut cfg = match cfg_path {
        Some(ref p) => {
            let root = load_config_json(p).map_err(|e| {
                format!("impromptu-agents: config read error in {}: {e}", p.display())
            })?;
            AgentsConfigSet::from_root_value(&root)
                .map_err(|e| format!("impromptu-agents: config error in {}: {e}", p.display()))?
        }
        None => AgentsConfigSet::default(),
    };
    // `from_root_value` already validated peer `[agents.<id>]` shapes and slugs fail-closed;
    // defer binding them (and `default_agent`) to runtimes until `agents/sync_runtimes` registers
    // enabled peer runtime plugins and applies `config_root`, since zero runtimes are registered
    // at plugin boot and `sync_rpc_runtimes` registers runtimes incrementally.
    cfg.agents.clear();
    cfg.deployments.clear();
    cfg.coordinator.default_agent = None;
    let coord = Arc::new(AgentCoordinator::with_config(
        Arc::clone(&shared),
        Caller::agent(PLUGIN_NAME)?,
        cfg,
    )?);
    let standing = StandingSupervisor::new(
        Arc::clone(&coord),
        StandingSupervisorConfig {
            config_dir: cfg_path
                .as_deref()
                .and_then(std::path::Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(std::path::Path::to_path_buf),
            ..Default::default()
        },
    );
    let env_principal = env_lookup(env, "IMP_PRINCIPAL");
    let wake_loop = coord.spawn_cron_wake_loop(Duration::from_secs(2));
    let res =
        plugin_builder_with_standing_and_env(coord, standing.clone(), env_principal, bridge_ctx)
            .serve_io(reader, writer)
            .await;
    if let Some(ref guard) = _bridge_guard {
        guard.0.store(true, Ordering::Release);
    }
    shared.cancel_reconnect();
    standing.shutdown().await;
    wake_loop.shutdown().await;
    res
}

pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    store_host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_inner(reader, writer, env, Some(store_host)).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_inner(reader, writer, env, None).await
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_env(reader, writer, &BTreeMap::new()).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    run_plugin_io_with_env(tokio::io::stdin(), tokio::io::stdout(), &BTreeMap::new()).await
}

fn format_config_parse_err(path: &std::path::Path, err: String) -> String {
    for prefix in ["invalid TOML: ", "invalid JSON5: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            let kind = prefix.trim_end_matches(": ");
            return format!("{kind} in {}: {rest}", path.display());
        }
    }
    if err == "config root must be a table/object" {
        return format!("config root in {} must be a table/object", path.display());
    }
    format!("{}: {err}", path.display())
}

fn load_config_json(path: &std::path::Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = impromptu_core::pkg::runtime::ConfigFormat::from_path(path);
    impromptu_core::pkg::runtime::parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format_config_parse_err(path, e))
}

/// Registers built-in `agent.ping` and `session.*` `agent_command` handlers into a
/// [`DefaultCommandHandlerRegistry`] for host (`imp agent`) wiring.
pub fn register_agents_command_handlers(
    registry: &mut DefaultCommandHandlerRegistry,
    coordinator: Arc<AgentCoordinator>,
    standing: Option<StandingSupervisor>,
) -> Result<(), String> {
    register_builtin_agent_command_handlers(registry)?;
    session_commands::register_session_command_handlers(registry, coordinator, standing)?;
    Ok(())
}

#[cfg(all(test, unix))]
#[forbid(unsafe_code)]
mod shutdown_reconnect_tests {
    use super::*;
    use impromptu_store::{RpcStoreOpener, SharedStoreServer, StoreOpener as _, StoreTarget};
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_plugin_io_cancels_store_reconnect_on_exit_and_abort() {
        for abort_mode in [false, true] {
            let dir = tempfile::Builder::new()
                .prefix("ag-rc-")
                .tempdir_in("/tmp")
                .expect("short tempdir for unix socket");
            let sock_path = dir.path().join("s.sock");
            let db_path = dir.path().join("a.db");
            let cfg_path = dir.path().join("cfg.toml");
            std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write cfg");

            let store_srv = {
                let cp = cfg_path.clone();
                let sp = sock_path.clone();
                tokio::task::spawn_blocking(move || {
                    SharedStoreServer::spawn(None, Some(&cp), &sp).expect("spawn store server")
                })
                .await
                .expect("join spawn store server")
            };

            let mut env = BTreeMap::new();
            env.insert("IMP_CONFIG_PATH".into(), cfg_path.display().to_string());
            env.insert("IMP_STORE_TARGET".into(), db_path.display().to_string());
            env.insert(
                impromptu_store::STORE_SOCKET_ENV.into(),
                sock_path.display().to_string(),
            );

            let (client_io, server_io) = tokio::io::duplex(4096);
            let (server_r, server_w) = tokio::io::split(server_io);
            let plugin_task = tokio::spawn(async move {
                run_plugin_io_with_env_and_host(
                    server_r,
                    server_w,
                    &env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            });

            // Open a sibling pooled handle to confirm the plugin opened its shared Unix driver
            // lease, then verify the plugin's own in-flight `spawn_blocking` cron-wake RPC unblocks
            // promptly on normal exit or future abort.
            let peer_store = {
                let sp = sock_path.clone();
                let dp = db_path.clone();
                tokio::task::spawn_blocking(move || {
                    RpcStoreOpener::default()
                        .with_store_socket(&sp)
                        .open(&StoreTarget::Sqlite(dp))
                        .expect("open peer pooled store")
                })
                .await
                .expect("join peer open")
            };
            let dl = Instant::now() + Duration::from_secs(3);
            while Instant::now() < dl {
                let st = peer_store.clone();
                let ready = tokio::task::spawn_blocking(move || st.sync_meta().is_ok())
                    .await
                    .unwrap_or(false);
                if ready {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // Wait until the plugin has entered `serve_io` and registered its pooled lease.
            tokio::time::sleep(Duration::from_millis(120)).await;

            // Kill the shared store server and cancel the peer's own lease; start a blocking RPC on
            // the peer handle BEFORE cancelling so it enters reconnect backoff, then verify plugin
            // exit/abort cancels the plugin's lease (unblocking the driver immediately) and also
            // test that a live-socket Store stays usable after `cancel_reconnect()`.
            tokio::task::spawn_blocking(move || drop(store_srv))
                .await
                .expect("join drop store server");

            let probe_store = peer_store.clone();
            let probe = tokio::task::spawn_blocking(move || probe_store.sync_meta());
            tokio::time::sleep(Duration::from_millis(60)).await;
            peer_store.cancel_reconnect();

            let started = Instant::now();
            if abort_mode {
                plugin_task.abort();
                let _ = plugin_task.await;
                drop(client_io);
            } else {
                drop(client_io);
                let _ = tokio::time::timeout(Duration::from_secs(3), plugin_task)
                    .await
                    .expect("run_plugin_io_with_env did not exit promptly after transport EOF");
            }
            let probe_res = tokio::time::timeout(Duration::from_secs(3), probe)
                .await
                .expect("pooled store probe stalled in reconnect backoff after plugin exit")
                .expect("join probe");
            assert!(
                probe_res.is_err(),
                "probe must fail once store server stops (abort_mode={abort_mode})"
            );
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "agents plugin shutdown + reconnect cancel took {:?} (abort_mode={abort_mode})",
                started.elapsed()
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_plugin_io_cancels_reconnect_even_when_detached_store_clone_holds_rpc() {
        // Directly exercises the `StoreReconnectCancelGuard` + explicit `shared.cancel_reconnect()`
        // path when a background `spawn_blocking` task still holds an `Arc<Store>` clone mid-RPC
        // (so `Arc<Store>` does NOT drop when `run_plugin_io_with_env` exits or is aborted).
        for abort_mode in [false, true] {
            let dir = tempfile::Builder::new()
                .prefix("ag-rc-hold-")
                .tempdir_in("/tmp")
                .expect("short tempdir for unix socket");
            let sock_path = dir.path().join("s.sock");
            let db_path = dir.path().join("a.db");
            let cfg_path = dir.path().join("cfg.toml");
            std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write cfg");

            let store_srv = {
                let cp = cfg_path.clone();
                let sp = sock_path.clone();
                tokio::task::spawn_blocking(move || {
                    SharedStoreServer::spawn(None, Some(&cp), &sp).expect("spawn store server")
                })
                .await
                .expect("join spawn store server")
            };
            let shared = {
                let sp = sock_path.clone();
                let dp = db_path.clone();
                Arc::new(
                    tokio::task::spawn_blocking(move || {
                        RpcStoreOpener::default()
                            .with_store_socket(&sp)
                            .open(&StoreTarget::Sqlite(dp))
                            .expect("open pooled store")
                    })
                    .await
                    .expect("join open"),
                )
            };
            // Verify live-socket RPCs stay intact after `cancel_reconnect()` on a separate handle.
            let live_check = {
                let sp = sock_path.clone();
                let dp = db_path.clone();
                tokio::task::spawn_blocking(move || {
                    let s = RpcStoreOpener::default()
                        .with_store_socket(&sp)
                        .open(&StoreTarget::Sqlite(dp))
                        .expect("open live check store");
                    s.cancel_reconnect();
                    s.sync_meta()
                })
                .await
                .expect("join live check")
            };
            assert!(live_check.is_ok(), "live-socket RPC must stay intact after cancel_reconnect");

            // Drop the server so the held clone's RPC enters reconnect backoff while still holding
            // an `Arc<Store>` clone alive across guard drop.
            tokio::task::spawn_blocking(move || drop(store_srv))
                .await
                .expect("join drop store server");

            let held_clone = Arc::clone(&shared);
            let probe = tokio::task::spawn_blocking(move || held_clone.sync_meta());
            tokio::time::sleep(Duration::from_millis(60)).await;

            let started = Instant::now();
            if abort_mode {
                let guarded: Arc<dyn StoreBackend> = shared.as_hooked_backend();
                let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
                let fut = tokio::spawn(async move {
                    let _guard = StoreReconnectCancelGuard(guarded);
                    let _ = entered_tx.send(());
                    std::future::pending::<()>().await;
                });
                entered_rx.await.expect("task entered before abort");
                fut.abort();
                let _ = fut.await;
            } else {
                shared.cancel_reconnect();
            }
            let res = tokio::time::timeout(Duration::from_secs(3), probe)
                .await
                .expect("held Arc<Store> clone stalled in reconnect backoff")
                .expect("join probe");
            assert!(res.is_err(), "probe must fail promptly once server is gone");
            assert!(started.elapsed() < Duration::from_secs(3));
        }
    }

    #[test]
    fn delegated_tag_token_matches_store_verifier_and_rejects_tampering() {
        let secret = generate_random_secret().expect("CSPRNG secret");
        let other_secret = generate_random_secret().expect("distinct CSPRNG secret");
        assert_ne!(secret, other_secret);
        let uid = generate_random_uid().expect("CSPRNG uid");
        assert_eq!(uid.len(), 32);
        assert!(uid.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        for (scope, principal, tag) in [
            (None, "agent:lead", "role:lead"),
            (Some("   "), "agent:reviewer", "role:reviewer"),
            (Some("store:/tmp/a.db"), "agent:worker1", "role:worker"),
        ] {
            let local = mint_delegated_tag_token(&secret, scope, principal, tag)
                .expect("local mint");
            let store_tok =
                impromptu_store::mint_delegated_tag_token(&secret, scope, principal, tag)
                    .expect("store mint");
            assert_eq!(local, store_tok, "exact HMAC framing parity for ({scope:?}, {principal}, {tag})");
            let verified =
                impromptu_store::verify_delegated_tag_token(&secret, scope, principal, &local)
                    .expect("store verify accepts local token");
            assert_eq!(verified, tag);

            // Tampered principal, scope, tag prefix, or wrong secret must all fail closed.
            assert!(impromptu_store::verify_delegated_tag_token(
                &secret,
                scope,
                "agent:mallory",
                &local,
            )
            .is_err());
            assert!(impromptu_store::verify_delegated_tag_token(
                &secret,
                Some("store:/tmp/other.db"),
                principal,
                &local,
            )
            .is_err());
            assert!(impromptu_store::verify_delegated_tag_token(
                &other_secret,
                scope,
                principal,
                &local,
            )
            .is_err());
            let (_, mac_hex) = local.rsplit_once('.').expect("tag.mac format");
            let swapped_tag = format!("role:owner.{mac_hex}");
            assert!(impromptu_store::verify_delegated_tag_token(
                &secret,
                scope,
                principal,
                &swapped_tag,
            )
            .is_err());
        }

        // Non-agent callers, non-delegable tags, and arbitrary tags fail closed at mint time.
        assert!(mint_delegated_tag_token(&secret, None, "human:alice", "role:lead").is_err());
        assert!(mint_delegated_tag_token(&secret, None, "store", "role:lead").is_err());
        assert!(mint_delegated_tag_token(&secret, None, "agent:lead", "role:owner").is_err());
        assert!(mint_delegated_tag_token(&secret, None, "agent:lead", "role:admin").is_err());
        assert!(mint_delegated_tag_token(&secret, None, "agent:lead", "task").is_err());
    }

    #[test]
    fn bridge_state_enforces_pre_hello_noop_read_write_and_events_emit_capabilities() {
        let read_params = serde_json::json!({
            "req": { "NodeGet": { "id": "sess-1" } }
        });
        let put_params = serde_json::to_value(BridgeCommitParams {
            store: None,
            file: None,
            preconditions: vec![],
            ops: vec![CommitOp::PutNode {
                id: Some("sess-1".into()),
                tags: vec!["agent_session".into()],
                owner: "agent:agents".into(),
                body: serde_json::json!({}),
            }],
            caller: Some("agent:agents".into()),
            client_op_id: None,
        })
        .unwrap();
        let emit_only_params = serde_json::to_value(BridgeCommitParams {
            store: None,
            file: None,
            preconditions: vec![],
            ops: vec![CommitOp::EmitEvent {
                kind: "message".into(),
                actor: "agent:agents".into(),
                target: "human:default".into(),
                payload: serde_json::json!({}),
            }],
            caller: Some("agent:agents".into()),
            client_op_id: None,
        })
        .unwrap();

        // Pre-hello: fails closed even before any capability inspection.
        let pre_hello = AgentsBridgeState::default();
        assert_eq!(
            pre_hello
                .authorize(BRIDGE_METHOD_STORE_READ, &read_params)
                .unwrap_err()
                .code,
            RpcErrorCode::Forbidden.code()
        );

        // graph.read + graph.write WITHOUT events.emit: PutNode allowed, EmitEvent denied.
        let rw_no_emit = AgentsBridgeState {
            hello_received: true,
            target_is_noop: false,
            can_read: true,
            can_write: true,
            can_emit: false,
        };
        assert!(rw_no_emit
            .authorize(BRIDGE_METHOD_STORE_READ, &read_params)
            .is_ok());
        assert!(rw_no_emit
            .authorize(BRIDGE_METHOD_STORE_COMMIT, &put_params)
            .is_ok());
        let emit_err = rw_no_emit
            .authorize(BRIDGE_METHOD_STORE_COMMIT, &emit_only_params)
            .expect_err("EmitEvent without events.emit must fail closed");
        assert_eq!(emit_err.code, RpcErrorCode::Forbidden.code());
        assert!(emit_err.message.starts_with(PERMISSION_DENIED_PREFIX));
        assert!(emit_err.message.contains(Capability::EventsEmit.as_str()));

        // events.emit WITHOUT graph.write: EmitEvent-only allowed, PutNode/EnsureTable/OpenSibling denied.
        let emit_no_write = AgentsBridgeState {
            hello_received: true,
            target_is_noop: false,
            can_read: false,
            can_write: false,
            can_emit: true,
        };
        assert!(emit_no_write
            .authorize(BRIDGE_METHOD_STORE_COMMIT, &emit_only_params)
            .is_ok());
        for (m, p) in [
            (BRIDGE_METHOD_STORE_COMMIT, &put_params),
            (BRIDGE_METHOD_STORE_ENSURE_TABLE, &serde_json::json!({})),
            (BRIDGE_METHOD_STORE_OPEN_SIBLING, &serde_json::json!({})),
            (BRIDGE_METHOD_STORE_TRY_READ_TABLE, &serde_json::json!({})),
            ("plugin.store.unknown", &serde_json::json!({})),
        ] {
            let err = emit_no_write.authorize(m, p).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{m}: {err:?}");
            assert!(err.message.starts_with(PERMISSION_DENIED_PREFIX));
        }
    }
}
