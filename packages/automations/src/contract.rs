//! Single typed `core::rpc` contract, event constants, tool descriptors, and collected
//! [`MethodSpec`] catalog for `packages/automations/`.

use crate::automation::automation_rpc_methods;
pub use crate::automation::{
    EVENT_CRON_AUTOMATION_ALERT, RPC_AUTOMATION_CREATE, RPC_AUTOMATION_DELETE, RPC_AUTOMATION_GET,
    RPC_AUTOMATION_LIST, RPC_AUTOMATION_PAUSE, RPC_AUTOMATION_RESUME, RPC_AUTOMATION_RUNS,
    RPC_AUTOMATION_RUN_NOW, RPC_AUTOMATION_UPDATE, TOOL_AUTOMATION_CREATE, TOOL_AUTOMATION_DELETE,
    TOOL_AUTOMATION_GET, TOOL_AUTOMATION_LIST, TOOL_AUTOMATION_PAUSE, TOOL_AUTOMATION_RESUME,
    TOOL_AUTOMATION_RUN_NOW, TOOL_AUTOMATION_UPDATE,
};
use crate::filter::CronFilter;
use crate::trigger::trigger_node_id;
pub use impromptu_core::plugin::{
    core_contract_methods, EmitMsg, EventHandleResult, EventParams, HelloParams, HelloReply,
    ShutdownParams, ToolCallParams, ToolCallResult, ToolsListResult, CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{
    find_contract_method, CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};

pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    find_contract_method(&core_contract_methods(), method).cloned()
}
use impromptu_core::state::CommitProvenance;
use impromptu_core::types::TrustClass;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PLUGIN_NAME: &str = "automations";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

// ── Event & state namespace constants matching `plugin.toml` ─────────────────────────────────────

pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_CRON_FIRE: &str = "cron._fire";
pub const EVENT_CRON_SIGNAL: &str = "cron.signal";
pub const EVENT_CRON_TICK: &str = "cron.tick";

pub const CONSUMED_EVENTS: &[&str] = &[EVENT_CRON_SIGNAL];
pub const EMITTED_EVENTS: &[&str] = &[
    EVENT_CRON_FIRE,
    EVENT_CRON_TICK,
    EVENT_CRON_SIGNAL,
    EVENT_CRON_AUTOMATION_ALERT,
];
pub const CALLBACK_EVENTS: &[&str] = &[EVENT_TURN_START, EVENT_CRON_FIRE, EVENT_CRON_SIGNAL];

// ── Typed `cron/*` RPC & `cron_trigger_*` tool identifiers ────────────────────────────────────────

pub const RPC_TRIGGER_UPSERT: &str = "cron/trigger_upsert";
pub const RPC_TRIGGER_PAUSE: &str = "cron/trigger_pause";
pub const RPC_TRIGGER_RESUME: &str = "cron/trigger_resume";
pub const RPC_TRIGGER_DELETE: &str = "cron/trigger_delete";
pub const RPC_TRIGGER_GET: &str = "cron/trigger_get";
pub const RPC_TRIGGER_LIST: &str = "cron/trigger_list";
pub const RPC_SIGNAL_INGEST: &str = "cron/signal_ingest";

pub const TOOL_CRON_TRIGGER_UPSERT: &str = "cron_trigger_upsert";
pub const TOOL_CRON_TRIGGER_PAUSE: &str = "cron_trigger_pause";
pub const TOOL_CRON_TRIGGER_RESUME: &str = "cron_trigger_resume";
pub const TOOL_CRON_TRIGGER_DELETE: &str = "cron_trigger_delete";
pub const TOOL_CRON_TRIGGER_GET: &str = "cron_trigger_get";
pub const TOOL_CRON_TRIGGER_LIST: &str = "cron_trigger_list";

// ── Null-safe deserialization & schema helpers ───────────────────────────────────────────────────

/// Deserializes `T` while defaulting explicit JSON `null` to `T::default()`.
pub fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_false(v: &bool) -> bool {
    !*v
}

// ── Wire structs & payloads ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CronTickPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub job: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tick: u64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub text: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<ListenerKind>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Typed `StoreEvent.payload` persisted via `CommitOp::EmitEvent` when `emit_to_store = true`.
///
/// Inbound `cron/signal_ingest` bodies stay nested under `payload` (never flattened) so untrusted
/// callers cannot overwrite `scope_id`, `dedupe_key`, `provenance`, or `trust_class`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CronStoreEventPayload {
    pub trigger_id: String,
    pub node_id: String,
    pub job: String,
    pub tenant_id: String,
    pub scope_id: String,
    pub source_kind: ListenerKind,
    pub dedupe_key: String,
    pub provenance: CommitProvenance,
    pub trust_class: TrustClass,
    pub text: String,
    pub turn: bool,
    pub occurred_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fencing_token: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CronState {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub ticks_seen: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_job: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub job_counts: BTreeMap<String, u64>,
}

impl CronState {
    pub const KEY: &'static str = "automations";
    pub const PRESENCE_KEY: &'static str = "automations.presence";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CronJobConfig {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<ListenerKind>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub source_config: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TriggerStatus>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub every_secs: u64,
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    pub prompt: Option<String>,
    pub cmd: Option<String>,
    #[schemars(range(min = 1))]
    pub max_ticks: Option<u64>,
    pub filter: Option<CronFilter>,
    pub dedup_key: Option<String>,
    #[schemars(range(min = 1))]
    pub digest_window_ms: Option<u64>,
    #[schemars(range(min = 1))]
    pub max_digest_items: Option<usize>,
    #[schemars(range(min = 1))]
    pub max_digest_bytes: Option<usize>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub signal_only: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub presence_aware: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub urgent: bool,
    #[schemars(range(min = 1))]
    pub idle_backoff_multiplier: Option<u64>,
    #[schemars(range(min = 1))]
    pub max_idle_backoff_secs: Option<u64>,
    #[schemars(range(min = 1))]
    pub stale_presence_ms: Option<u64>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub auto_title: bool,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub emit_to_store: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerStatus {
    #[default]
    Active,
    Paused,
}

impl TriggerStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListenerKind {
    #[default]
    Schedule,
    Webhook,
    Queue,
    Websocket,
    Mail,
    Cdc,
    Signal,
    QuotaReset,
}

impl ListenerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Webhook => "webhook",
            Self::Queue => "queue",
            Self::Websocket => "websocket",
            Self::Mail => "mail",
            Self::Cdc => "cdc",
            Self::Signal => "signal",
            Self::QuotaReset => "quota_reset",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "schedule" => Ok(Self::Schedule),
            "webhook" => Ok(Self::Webhook),
            "queue" => Ok(Self::Queue),
            "websocket" => Ok(Self::Websocket),
            "mail" => Ok(Self::Mail),
            "cdc" => Ok(Self::Cdc),
            "signal" => Ok(Self::Signal),
            "quota_reset" => Ok(Self::QuotaReset),
            other => Err(format!(
                "invalid cron trigger source_kind '{other}' (expected one of schedule, webhook, queue, websocket, mail, cdc, signal, quota_reset)"
            )),
        }
    }

    pub const fn is_passive_source(self) -> bool {
        !matches!(self, Self::Schedule)
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct TriggerScopeKey {
    pub tenant_id: String,
    pub name: String,
}

impl TriggerScopeKey {
    pub fn new(tenant_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            name: name.into(),
        }
    }

    pub fn node_id(&self) -> String {
        trigger_node_id(&self.tenant_id, &self.name)
    }

    pub fn scope_label(&self) -> String {
        format!("{}:{}", self.tenant_id, self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CronTriggerNode {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub source_kind: ListenerKind,
    pub status: TriggerStatus,
    pub version: u64,
    pub updated_at_ms: i64,
    pub tags: Vec<String>,
    pub job: CronJobConfig,
}

impl CronTriggerNode {
    pub fn scope_key(&self) -> TriggerScopeKey {
        TriggerScopeKey::new(self.tenant_id.clone(), self.name.clone())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerUpsertReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tenant_id: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    pub source_kind: Option<ListenerKind>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub source_config: BTreeMap<String, Value>,
    pub status: Option<TriggerStatus>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub every_secs: u64,
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    pub prompt: Option<String>,
    pub cmd: Option<String>,
    #[schemars(range(min = 1))]
    pub max_ticks: Option<u64>,
    pub filter: Option<CronFilter>,
    pub dedup_key: Option<String>,
    #[schemars(range(min = 1))]
    pub digest_window_ms: Option<u64>,
    #[schemars(range(min = 1))]
    pub max_digest_items: Option<usize>,
    #[schemars(range(min = 1))]
    pub max_digest_bytes: Option<usize>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub signal_only: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub presence_aware: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub urgent: bool,
    #[schemars(range(min = 1))]
    pub idle_backoff_multiplier: Option<u64>,
    #[schemars(range(min = 1))]
    pub max_idle_backoff_secs: Option<u64>,
    #[schemars(range(min = 1))]
    pub stale_presence_ms: Option<u64>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub auto_title: bool,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub emit_to_store: bool,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerKeyReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tenant_id: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerDeleteReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tenant_id: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerDeleteRes {
    pub deleted: bool,
    pub id: String,
    pub tenant_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerGetReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tenant_id: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerListReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tenant_id: Option<String>,
    pub source_kind: Option<ListenerKind>,
    pub status: Option<TriggerStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerListRes {
    pub triggers: Vec<CronTriggerNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SignalIngestReq {
    pub tenant_id: Option<String>,
    pub trigger_id: Option<String>,
    pub job: Option<String>,
    pub text: Option<String>,
    pub payload: Option<Value>,
    pub dedup_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SignalIngestRes {
    pub accepted: bool,
    pub filtered_out: bool,
    pub paused: bool,
    pub queued_digest: bool,
    pub tenant_id: String,
    pub trigger_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<CronTickPayload>,
}

// ── Collected `MethodSpec` Catalog (kn-020037) ───────────────────────────────────────────────────

/// Typed `cron/*` RPC methods served by `impromptu-cron`.
pub fn cron_rpc_methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        MethodSpec::rpc::<TriggerUpsertReq, CronTriggerNode>(RPC_TRIGGER_UPSERT),
        MethodSpec::rpc::<TriggerKeyReq, CronTriggerNode>(RPC_TRIGGER_PAUSE),
        MethodSpec::rpc::<TriggerKeyReq, CronTriggerNode>(RPC_TRIGGER_RESUME),
        MethodSpec::rpc::<TriggerDeleteReq, TriggerDeleteRes>(RPC_TRIGGER_DELETE),
        MethodSpec::rpc::<TriggerGetReq, Option<CronTriggerNode>>(RPC_TRIGGER_GET),
        MethodSpec::rpc::<Option<TriggerListReq>, TriggerListRes>(RPC_TRIGGER_LIST),
        MethodSpec::rpc::<SignalIngestReq, SignalIngestRes>(RPC_SIGNAL_INGEST),
    ];
    specs.extend(automation_rpc_methods());
    specs
}

/// Complete plugin-side `core::rpc` surface served by [`crate::plugin_builder`].
pub fn cron_plugin_methods() -> Vec<MethodSpec> {
    let mut specs = vec![
        contract_method_spec(METHOD_PLUGIN_HELLO)
            .expect("core plugin contract missing METHOD_PLUGIN_HELLO"),
        contract_method_spec(METHOD_PLUGIN_SHUTDOWN)
            .expect("core plugin contract missing METHOD_PLUGIN_SHUTDOWN"),
        contract_method_spec(METHOD_TOOLS_LIST)
            .expect("core plugin contract missing METHOD_TOOLS_LIST"),
        contract_method_spec(METHOD_TOOLS_CALL)
            .expect("core plugin contract missing METHOD_TOOLS_CALL"),
        contract_method_spec(METHOD_EVENT_HANDLE)
            .expect("core plugin contract missing METHOD_EVENT_HANDLE"),
        contract_method_spec(METHOD_EVENT_OBSERVE)
            .expect("core plugin contract missing METHOD_EVENT_OBSERVE"),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
    ];
    specs.extend(cron_rpc_methods());
    specs
}

/// Host-side `core::rpc` notifications invoked by `cron` (`event/emit`).
pub fn cron_host_methods() -> Vec<MethodSpec> {
    vec![contract_method_spec(METHOD_EVENT_EMIT)
        .expect("core plugin contract missing METHOD_EVENT_EMIT")]
}

/// Complete `MethodSpec` contract catalog for `packages/automations/` (`plugin` + `host` sides).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = cron_plugin_methods();
    specs.extend(cron_host_methods());
    specs
}
