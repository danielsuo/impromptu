//! Single typed `core::rpc` contract, config/event/payload structs, and collected
//! [`MethodSpec`] catalog for `plugins/net/` (honoring `verifiers/doctor.sh:1205`).

use crate::placement::{
    HostEndpoint, HostRoutingPolicy, NetPlaceEmitParams, NetPlaceEmitResult, PlacementSnapshot,
    WorkspaceLeaseLock,
};
use crate::watchdog::{SourceStreamState, WatchdogSnapshot};
pub use impromptu_core::plugin::{
    ConfigReloadParams,
    ConfigReloadResult,
    EventParams,
    HelloParams,
    HelloReply,
    ShutdownParams,
    ToolCallParams,
    ToolsListResult,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
pub use impromptu_turn::plugin::{contract_method_spec, EventHandleResult, ToolCallResult};
pub use impromptu_core::rpc::{CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_turn::{JsonSchema, Part};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub const PLUGIN_NAME: &str = "net";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

// ── Event & source constants matching `plugin.toml` ──────────────────────────────────────────────

pub const EVENT_EXTERNAL: &str = "external";
pub const SOURCE_LISTENER: &str = "listener";
pub const SOURCE_WATCHDOG: &str = "net.watchdog";
pub const WATCHDOG_EVENT_STALLED: &str = "source.stalled";
pub const WATCHDOG_EVENT_RECOVERED: &str = "source.recovered";

pub const EMITTED_EVENTS: &[&str] = &[EVENT_EXTERNAL, crate::policy::EVENT_NET_REQUEST_BEFORE];
pub const DECLARED_SOURCES: &[&str] = &[SOURCE_LISTENER];
pub const HOST_CAPABILITIES: &[&str] = &["events.blocking", "events.emit"];

// ── Typed `net/*` RPC method names ───────────────────────────────────────────────────────────────

pub const RPC_NET_SERVE: &str = "net/serve";
pub const RPC_NET_WATCHDOG: &str = "net/watchdog";
pub const RPC_NET_RECONCILE: &str = "net/reconcile";
pub const RPC_NET_HEARTBEAT: &str = "net/heartbeat";
pub const RPC_NET_EMIT: &str = "net/emit";
pub const RPC_NET_PROBE: &str = "net/probe";
pub const RPC_NET_HOST_HEARTBEAT: &str = "net/host_heartbeat";
pub const RPC_NET_PLACEMENT_POLICY: &str = "net/placement_policy";
pub const RPC_NET_PLACEMENT_SNAPSHOT: &str = "net/placement_snapshot";
pub const RPC_NET_WORKSPACE_LOCK: &str = "net/workspace_lock";
pub const RPC_NET_WORKSPACE_UNLOCK: &str = "net/workspace_unlock";
pub const RPC_NET_PLACE_EMIT: &str = "net/place_emit";

// ── Null-safe deserialization helpers ────────────────────────────────────────────────────────────

/// Deserializes `T` while defaulting explicit JSON `null` to `T::default()`.
pub fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Parses a `serde_json::Value` into `T`, mapping top-level `Value::Null` to `T::default()`.
pub fn parse_null_default<T: DeserializeOwned + Default>(value: Value) -> Result<T, String> {
    if value.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

fn validate_non_empty_opt(field: &str, val: Option<&str>) -> Result<(), String> {
    if let Some(s) = val {
        if s.trim().is_empty() {
            return Err(format!("invalid net config '{field}': must not be empty"));
        }
    }
    Ok(())
}

// ── Plugin config & wire structs ─────────────────────────────────────────────────────────────────

/// `[net-events]` / `plugin/hello` configuration for `impromptu-net`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NetPluginConfig {
    #[schemars(length(min = 1))]
    pub unix_listen: Option<String>,
    #[schemars(length(min = 1))]
    pub http_listen: Option<String>,
    #[schemars(length(min = 1))]
    pub bearer_token: Option<String>,
    #[schemars(length(min = 1))]
    pub outbound_bearer_token: Option<String>,
    #[serde(alias = "expose_tool", deserialize_with = "deserialize_null_default")]
    pub emit_tool: bool,
    #[schemars(range(min = 1))]
    pub timeout_secs: Option<u64>,
    #[schemars(range(min = 1))]
    pub stall_threshold_ms: Option<u64>,
    #[schemars(range(min = 1))]
    pub reconcile_interval_ms: Option<u64>,
    #[schemars(range(min = 1))]
    pub fallback_cache_cap: Option<usize>,
}

impl NetPluginConfig {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_opt("unix_listen", self.unix_listen.as_deref())?;
        validate_non_empty_opt("http_listen", self.http_listen.as_deref())?;
        validate_non_empty_opt("bearer_token", self.bearer_token.as_deref())?;
        validate_non_empty_opt(
            "outbound_bearer_token",
            self.outbound_bearer_token.as_deref(),
        )?;
        for (field, val) in [
            ("timeout_secs", self.timeout_secs),
            ("stall_threshold_ms", self.stall_threshold_ms),
            ("reconcile_interval_ms", self.reconcile_interval_ms),
            (
                "fallback_cache_cap",
                self.fallback_cache_cap.map(|v| v as u64),
            ),
        ] {
            if val == Some(0) {
                return Err(format!("invalid net config '{field}': must be >= 1"));
            }
        }
        Ok(())
    }
}

/// Empty parameter object for zero-argument RPCs (`net/watchdog`, `net/placement_snapshot`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetEmptyParams {}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetServeParams {
    #[schemars(length(min = 1))]
    pub http_listen: Option<String>,
    #[schemars(length(min = 1))]
    pub unix_listen: Option<String>,
    #[schemars(length(min = 1))]
    pub bearer_token: Option<String>,
}

impl NetServeParams {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_opt("http_listen", self.http_listen.as_deref())?;
        validate_non_empty_opt("unix_listen", self.unix_listen.as_deref())?;
        validate_non_empty_opt("bearer_token", self.bearer_token.as_deref())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetServeResult {
    pub http_addr: Option<String>,
    pub unix_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NetEmitParams {
    #[schemars(length(min = 1))]
    pub target: String,
    #[schemars(length(min = 1))]
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<Part>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    #[serde(default)]
    #[schemars(length(min = 1))]
    pub bearer_token: Option<String>,
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub timeout_secs: Option<u64>,
}

impl NetEmitParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.target.trim().is_empty() {
            return Err("invalid net/emit 'target': must not be empty".into());
        }
        if self.kind.trim().is_empty() {
            return Err("invalid net/emit 'kind': must not be empty".into());
        }
        validate_non_empty_opt("bearer_token", self.bearer_token.as_deref())?;
        if self.timeout_secs == Some(0) {
            return Err("invalid net/emit 'timeout_secs': must be >= 1".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetProbeParams {
    #[schemars(length(min = 1))]
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub timeout_ms: u64,
}

impl NetProbeParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err("invalid net/probe 'url': must not be empty".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetReconcileParams {
    #[schemars(length(min = 1))]
    pub source_id: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub reopen: bool,
    #[serde(default)]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetReconcileResult {
    pub state: SourceStreamState,
    pub replayed: usize,
    pub rebuffered: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetHeartbeatParams {
    #[schemars(length(min = 1))]
    pub source_id: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub had_event: bool,
    #[serde(default)]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetHeartbeatResult {
    pub ok: bool,
    pub recovered: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetOkResult {
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetWorkspaceLockParams {
    #[schemars(length(min = 1))]
    pub host_id: String,
    #[schemars(length(min = 1))]
    pub workspace_path: String,
    #[schemars(length(min = 1))]
    pub holder_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub ttl_ms: u64,
    #[serde(default)]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetWorkspaceUnlockParams {
    #[schemars(length(min = 1))]
    pub host_id: String,
    #[schemars(length(min = 1))]
    pub workspace_path: String,
    #[schemars(length(min = 1))]
    pub holder_id: String,
    #[serde(default)]
    pub lease_token: Option<String>,
    #[serde(default)]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetUnlockResult {
    pub released: bool,
}

/// Typed payload emitted inside `EVENT_EXTERNAL` for watchdog stall/recovery transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetWatchdogEventPayload {
    pub source: String,
    pub event: String,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_ms: Option<u64>,
    pub stall_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconcile_count: Option<u64>,
    pub turn: bool,
}

// ── Collected `MethodSpec` Catalog (kn-020037) ───────────────────────────────────────────────────

/// Typed `net/*` RPC methods served by `impromptu-net`.
pub fn net_rpc_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<NetServeParams, NetServeResult>(RPC_NET_SERVE),
        MethodSpec::rpc::<Option<NetEmptyParams>, WatchdogSnapshot>(RPC_NET_WATCHDOG),
        MethodSpec::rpc::<NetReconcileParams, NetReconcileResult>(RPC_NET_RECONCILE),
        MethodSpec::rpc::<NetHeartbeatParams, NetHeartbeatResult>(RPC_NET_HEARTBEAT),
        MethodSpec::rpc::<NetEmitParams, NetOkResult>(RPC_NET_EMIT),
        MethodSpec::rpc::<NetProbeParams, NetOkResult>(RPC_NET_PROBE),
        MethodSpec::rpc::<HostEndpoint, HostEndpoint>(RPC_NET_HOST_HEARTBEAT),
        MethodSpec::rpc::<HostRoutingPolicy, HostRoutingPolicy>(RPC_NET_PLACEMENT_POLICY),
        MethodSpec::rpc::<Option<NetEmptyParams>, PlacementSnapshot>(RPC_NET_PLACEMENT_SNAPSHOT),
        MethodSpec::rpc::<NetWorkspaceLockParams, WorkspaceLeaseLock>(RPC_NET_WORKSPACE_LOCK),
        MethodSpec::rpc::<NetWorkspaceUnlockParams, NetUnlockResult>(RPC_NET_WORKSPACE_UNLOCK),
        MethodSpec::rpc::<NetPlaceEmitParams, NetPlaceEmitResult>(RPC_NET_PLACE_EMIT),
    ]
}

/// Complete plugin-side `core::rpc` surface served by [`crate::plugin_builder`].
pub fn net_plugin_methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        contract_method_spec(METHOD_PLUGIN_HELLO)
            .expect("core plugin contract missing METHOD_PLUGIN_HELLO"),
        contract_method_spec(METHOD_PLUGIN_SHUTDOWN)
            .expect("core plugin contract missing METHOD_PLUGIN_SHUTDOWN"),
        contract_method_spec(METHOD_TOOLS_LIST)
            .expect("core plugin contract missing METHOD_TOOLS_LIST"),
        contract_method_spec(METHOD_EVENT_HANDLE)
            .expect("core plugin contract missing METHOD_EVENT_HANDLE"),
        contract_method_spec(METHOD_CONFIG_RELOAD)
            .expect("core plugin contract missing METHOD_CONFIG_RELOAD"),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
    ];
    specs.extend(net_rpc_methods());
    specs
}

/// Host-side `core::rpc` methods invoked by `net` (`event/emit`).
pub fn net_host_methods() -> Vec<MethodSpec> {
    vec![contract_method_spec(METHOD_EVENT_EMIT)
        .expect("core plugin contract missing METHOD_EVENT_EMIT")]
}

/// Complete `MethodSpec` contract catalog for `plugins/net/` (`plugin` + `host` sides).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = net_plugin_methods();
    specs.extend(net_host_methods());
    specs
}
