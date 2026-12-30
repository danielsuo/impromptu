//! Single typed `core::rpc` contract, config/event/payload structs, and collected
//! [`MethodSpec`] catalog for `packages/telemetry/` (honoring `tools/verify/doctor.sh:1205`).

use crate::events::{QuotaProfile, QuotaSnapshot, UsageEvent};
use crate::quota_types::{SummaryReport, UsageRow};
use crate::rollups_store::{UsageRollup1dRecord, UsageRollup1hRecord, UsageRollup1mRecord};
use crate::usage_cursors::UsageSourceCursor;
use crate::usage_events_store::{QuotaProfileRecord, QuotaSnapshotRecord, UsageEventRecord};
pub use impromptu_core::agent::models_wire::{
    UsageEventsFilter, UsageGroupBy, METHOD_TELEMETRY_ENSURE_TABLES,
    METHOD_TELEMETRY_HYDRATE_PROFILES, METHOD_TELEMETRY_INGEST_QUOTA,
    METHOD_TELEMETRY_INGEST_USAGE, METHOD_TELEMETRY_QUOTA_PROFILES,
    METHOD_TELEMETRY_QUOTA_SNAPSHOTS, METHOD_TELEMETRY_ROLLUPS,
    METHOD_TELEMETRY_ROLLUP_BACKFILL, METHOD_TELEMETRY_USAGE_EVENTS, METHOD_TELEMETRY_USAGE_QUERY,
};
pub use impromptu_core::plugin::{
    core_contract_methods,
    CallbackDecl,
    CallbackDelivery,
    CallbackMode,
    EventHandleResult,
    EventParams,
    HelloParams,
    HelloReply,
    ShutdownParams,
    StateView,
    TableColDecl,
    TableDecl,
    TableIndexDecl,
    ToolsListResult,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{
    find_contract_method, CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    BridgeCommitParams, BridgeEnsureTableParams, BridgeOpenSiblingParams, BridgeOpenSiblingResult,
    BridgeReadParams, BridgeTryReadTableParams, BridgeTryReadTableResult, ColType, CommitResult,
    StoreReadResult, StoreRecord, STORE_MEMBERS_TABLE,
};
pub use impromptu_core::state::{
    BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE, BRIDGE_METHOD_STORE_OPEN_SIBLING,
    BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_TRY_READ_TABLE,
};
use schemars::JsonSchema;

pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    find_contract_method(&core_contract_methods(), method).cloned()
}
pub use impromptu_core::tool::parse_null_default;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub const PLUGIN_NAME: &str = "telemetry";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const CONFIG_SECTION: &str = "telemetry";

// ── Event, table & capability constants matching `plugin.toml` ──────────────────────────────────

pub const EVENT_APP_START: &str = "app.start";
pub const EVENT_APP_SHUTDOWN: &str = "app.shutdown";
pub const EVENT_WILDCARD: &str = "*";
pub const EVENT_IO_STDOUT: &str = "io.stdout";
pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_STEP_DONE: &str = "step.done";
pub const EVENT_MODEL_ERROR: &str = "model.error";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_TURN_DENIED: &str = "turn.denied";
pub const EVENT_MODEL_THOUGHT: &str = "model.thought";
pub const EVENT_MODEL_CHUNK: &str = "model.chunk";
pub const EVENT_MODEL_JUDGE_COMPLETED: &str = "model.judge.completed";
pub const EVENT_MODEL_ADVISOR_COMPLETED: &str = "model.advisor.completed";

pub const TABLE_MODELS: &str = "models";
pub const TABLE_USAGE_EVENTS: &str = "usage_events";
pub const TABLE_USAGE_ROLLUP_1M: &str = "usage_rollup_1m";
pub const TABLE_USAGE_ROLLUP_1H: &str = "usage_rollup_1h";
pub const TABLE_USAGE_ROLLUP_1D: &str = "usage_rollup_1d";
pub const TABLE_QUOTA_PROFILES: &str = "quota_profiles";
pub const TABLE_QUOTA_SNAPSHOTS: &str = "quota_snapshots";
pub const TABLE_USAGE_SOURCE_CURSORS: &str = "usage_source_cursors";

pub const CONSUMED_EVENTS: &[&str] = &["app.*", "turn.*", "step.*", "tool.*", "model.*"];
pub const EMITTED_EVENTS: &[&str] = &[EVENT_IO_STDOUT];
pub const CALLBACK_EVENTS: &[&str] = &[EVENT_APP_SHUTDOWN, EVENT_WILDCARD];
pub const READ_TABLES: &[&str] = &[TABLE_MODELS, STORE_MEMBERS_TABLE];
pub const WRITE_TABLES: &[&str] = &[
    TABLE_USAGE_EVENTS,
    TABLE_USAGE_ROLLUP_1M,
    TABLE_USAGE_ROLLUP_1H,
    TABLE_USAGE_ROLLUP_1D,
    TABLE_QUOTA_PROFILES,
    TABLE_QUOTA_SNAPSHOTS,
    TABLE_USAGE_SOURCE_CURSORS,
];
pub const HOST_CAPABILITIES: &[&str] =
    &["events.blocking", "events.observe", "events.emit", "tables", "graph.read"];

// ── Null-safe deserialization & validation helpers ──────────────────────────────────────────────

/// Deserializes `T` while defaulting explicit JSON `null` to `T::default()`.
pub fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn validate_non_empty_opt(field: &str, val: Option<&str>) -> Result<(), String> {
    if let Some(s) = val {
        if s.trim().is_empty() {
            return Err(format!("invalid telemetry config '{field}': must not be empty"));
        }
    }
    Ok(())
}

// ── Typed config & wire payload structs ─────────────────────────────────────────────────────────

/// `[telemetry]` / `plugin/hello` configuration for `impromptu-telemetry`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryPluginConfig {
    pub enabled: Option<bool>,
    #[schemars(length(min = 1))]
    pub path: Option<String>,
    pub console: Option<bool>,
    #[schemars(length(min = 1))]
    pub console_prefix: Option<String>,
    pub verbose: Option<bool>,
    pub jsonl: Option<bool>,
    #[schemars(length(min = 1))]
    pub trace_id: Option<String>,
    #[schemars(length(min = 1))]
    pub default_path: Option<String>,
    pub default_console: Option<bool>,
    #[schemars(length(min = 1))]
    pub default_prefix: Option<String>,
}

impl TelemetryPluginConfig {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_opt("path", self.path.as_deref())?;
        validate_non_empty_opt("console_prefix", self.console_prefix.as_deref())?;
        validate_non_empty_opt("trace_id", self.trace_id.as_deref())?;
        validate_non_empty_opt("default_path", self.default_path.as_deref())?;
        validate_non_empty_opt("default_prefix", self.default_prefix.as_deref())?;
        Ok(())
    }
}

/// Typed `io.stdout` emission payload sent to the host event bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TelemetryIoStdoutPayload {
    #[schemars(length(min = 1))]
    pub text: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub newline: bool,
}

/// Typed JSONL event line emitted by [`crate::JsonlOutput`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TelemetryJsonlEvent {
    #[schemars(length(min = 1))]
    pub event: String,
    pub turn: u64,
    pub step: u32,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// Typed `telemetry.ingest_usage` request payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IngestUsageParams {
    pub events: Vec<UsageEvent>,
}

/// Typed `telemetry.ingest_usage` response payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IngestUsageResult {
    pub inserted: usize,
    pub upgraded: usize,
    pub deduped: usize,
}

/// Typed `telemetry.ingest_quota` request payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IngestQuotaParams {
    #[serde(default)]
    pub profiles: Vec<QuotaProfile>,
    #[serde(default)]
    pub snapshots: Vec<QuotaSnapshot>,
}

/// Typed `telemetry.ingest_quota` response payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IngestQuotaResult {
    pub profiles_upserted: usize,
    pub snapshots_upserted: usize,
}

/// Typed `telemetry.quota_profiles` request payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaProfilesParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

/// Typed `telemetry.quota_profiles` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaProfilesResult {
    pub now_ms: i64,
    pub profiles: Vec<QuotaProfile>,
}

/// Typed `telemetry.quota_snapshots` request payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaSnapshotsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Typed `telemetry.quota_snapshots` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaSnapshotsResult {
    pub snapshots: Vec<QuotaSnapshot>,
}

/// Typed `telemetry.ensure_tables` request payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EnsureTablesParams {
    /// Optional local filesystem store path (remote URIs must come from `host.store_target`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
}

/// Typed `telemetry.ensure_tables` response payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnsureTablesResult {
    pub ok: bool,
}

/// Optional snapshot-series fetch & downsampling request attached to [`HydrateProfilesParams`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SeriesSnapshotsRequest {
    pub since_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    pub slots_only: bool,
}

/// Typed `telemetry.hydrate_profiles` request payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HydrateProfilesParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub profiles: Vec<QuotaProfile>,
    pub now_ms: i64,
    pub prefer_derived: bool,
    pub snapshots_known_empty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_snapshots: Option<SeriesSnapshotsRequest>,
}

/// Typed `telemetry.hydrate_profiles` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HydrateProfilesResult {
    pub profiles: Vec<QuotaProfile>,
    pub quota_snapshots: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earliest_sample_ms: Option<i64>,
}

/// Optional bundled rollup computation attached to [`UsageQueryParams`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageQueryRollupsRequest {
    pub include_models: bool,
    pub profiles: Vec<QuotaProfile>,
}

/// Typed `telemetry.usage_query` request payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageQueryParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub include_series: bool,
    pub since_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    pub now_ms: i64,
    pub is_all: bool,
    pub is_peak_hour: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed_step_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<UsageGroupBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_focus: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_earliest_ms: Option<i64>,
    pub agent_models: std::collections::BTreeMap<String, String>,
    pub models: Vec<Value>,
    pub quota_profiles: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollups: Option<UsageQueryRollupsRequest>,
}

/// Typed `telemetry.rollups` request payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RollupsParams {
    pub models: Vec<Value>,
    pub usage_summary: Value,
    pub quota_profiles: Vec<QuotaProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// Typed `telemetry.rollups` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RollupsResult {
    pub slot_rollups: Vec<Value>,
    pub endpoint_rollups: Vec<Value>,
    pub mine_usage_summary: Value,
}

/// Typed `telemetry.usage_query` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UsageQueryResult {
    pub summary: Value,
    pub summary_report: SummaryReport,
    pub rows: Vec<UsageRow>,
    pub trace_buckets: Vec<Value>,
    pub by_agent_series: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grouped_series: Option<Vec<Value>>,
    pub window_ms: i64,
    pub step_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    pub rollup_tier: String,
    pub partial_data: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_cursor_watermark: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollups: Option<RollupsResult>,
}

/// Typed `telemetry.usage_events` request payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageEventsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub filter: UsageEventsFilter,
}

/// Typed `telemetry.usage_events` response payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UsageEventsResult {
    pub events: Vec<UsageEvent>,
}

/// Action selector for `telemetry.rollup_backfill`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RollupBackfillAction {
    #[default]
    Frontier,
    Step,
}

/// Typed `telemetry.rollup_backfill` request payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RollupBackfillParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub action: RollupBackfillAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_pause_ms: Option<u64>,
}

/// Typed `telemetry.rollup_backfill` response payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RollupBackfillResult {
    Frontier {
        #[serde(skip_serializing_if = "Option::is_none")]
        frontier_ts_ms: Option<i64>,
    },
    Complete,
    Advanced {
        frontier_ts_ms: i64,
        rows_written: usize,
    },
    Busy,
    Cancelled,
}

// ── Manifest-synced callback & table declarations ───────────────────────────────────────────────

/// Canonical callback declarations matching `packages/telemetry/plugin.toml`.
pub fn declared_callbacks() -> Vec<CallbackDecl> {
    vec![
        CallbackDecl {
            pattern: EVENT_APP_SHUTDOWN.into(),
            mode: CallbackMode::Blocking,
            delivery: CallbackDelivery::Default,
            state: StateView::None,
            ..CallbackDecl::default()
        },
        CallbackDecl {
            pattern: EVENT_WILDCARD.into(),
            mode: CallbackMode::Observe,
            delivery: CallbackDelivery::Reliable,
            non_lossy: true,
            state: StateView::None,
            ..CallbackDecl::default()
        },
    ]
}

fn table_decl_from_schema<T: StoreRecord>() -> TableDecl {
    let schema = T::SCHEMA;
    TableDecl {
        name: schema.name.to_string(),
        primary_key: schema.primary_key.to_string(),
        versioned: schema.versioned,
        columns: schema
            .columns
            .iter()
            .map(|c| TableColDecl {
                name: c.name.to_string(),
                ty: match c.ty {
                    ColType::Text => "text".into(),
                    ColType::Int => "int".into(),
                    ColType::Real => "real".into(),
                    ColType::Bool => "bool".into(),
                    ColType::Blob => "blob".into(),
                    ColType::Json => "json".into(),
                },
                nullable: c.nullable,
            })
            .collect(),
        indexes: schema
            .indexes
            .iter()
            .map(|idx| TableIndexDecl {
                name: idx.name.to_string(),
                columns: idx.columns.iter().map(|c| (*c).to_string()).collect(),
                unique: idx.unique,
            })
            .collect(),
        file: Some(crate::TELEMETRY_DB_FILENAME.into()),
    }
}

/// Canonical write-table declarations registered by `impromptu-telemetry` matching `plugin.toml`.
pub fn declared_tables() -> Vec<TableDecl> {
    vec![
        table_decl_from_schema::<UsageEventRecord>(),
        table_decl_from_schema::<UsageRollup1mRecord>(),
        table_decl_from_schema::<UsageRollup1hRecord>(),
        table_decl_from_schema::<UsageRollup1dRecord>(),
        table_decl_from_schema::<QuotaProfileRecord>(),
        table_decl_from_schema::<QuotaSnapshotRecord>(),
        table_decl_from_schema::<UsageSourceCursor>(),
    ]
}

// ── Collected `MethodSpec` Catalog ──────────────────────────────────────────────────────────────

/// Complete plugin-side `core::rpc` surface served by [`crate::plugin_builder`].
pub fn telemetry_plugin_methods() -> Vec<MethodSpec> {
    vec![
        contract_method_spec(METHOD_PLUGIN_HELLO)
            .expect("core plugin contract missing METHOD_PLUGIN_HELLO"),
        contract_method_spec(METHOD_PLUGIN_SHUTDOWN)
            .expect("core plugin contract missing METHOD_PLUGIN_SHUTDOWN"),
        contract_method_spec(METHOD_TOOLS_LIST)
            .expect("core plugin contract missing METHOD_TOOLS_LIST"),
        contract_method_spec(METHOD_EVENT_HANDLE)
            .expect("core plugin contract missing METHOD_EVENT_HANDLE"),
        contract_method_spec(METHOD_EVENT_OBSERVE)
            .expect("core plugin contract missing METHOD_EVENT_OBSERVE"),
        MethodSpec::rpc::<IngestUsageParams, IngestUsageResult>(METHOD_TELEMETRY_INGEST_USAGE),
        MethodSpec::rpc::<IngestQuotaParams, IngestQuotaResult>(METHOD_TELEMETRY_INGEST_QUOTA),
        MethodSpec::rpc::<QuotaProfilesParams, QuotaProfilesResult>(
            METHOD_TELEMETRY_QUOTA_PROFILES,
        ),
        MethodSpec::rpc::<QuotaSnapshotsParams, QuotaSnapshotsResult>(
            METHOD_TELEMETRY_QUOTA_SNAPSHOTS,
        ),
        MethodSpec::rpc::<EnsureTablesParams, EnsureTablesResult>(METHOD_TELEMETRY_ENSURE_TABLES),
        MethodSpec::rpc::<HydrateProfilesParams, HydrateProfilesResult>(
            METHOD_TELEMETRY_HYDRATE_PROFILES,
        ),
        MethodSpec::rpc::<UsageQueryParams, UsageQueryResult>(METHOD_TELEMETRY_USAGE_QUERY),
        MethodSpec::rpc::<RollupsParams, RollupsResult>(METHOD_TELEMETRY_ROLLUPS),
        MethodSpec::rpc::<UsageEventsParams, UsageEventsResult>(METHOD_TELEMETRY_USAGE_EVENTS),
        MethodSpec::rpc::<RollupBackfillParams, RollupBackfillResult>(
            METHOD_TELEMETRY_ROLLUP_BACKFILL,
        ),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
    ]
}

/// Host-side `core::rpc` methods invoked by `telemetry` (`event/emit`, `state/get`, and the five
/// `core::state` Store bridge methods backing [`impromptu_core::state::BridgeStoreBackend`]).
pub fn telemetry_host_methods() -> Vec<MethodSpec> {
    vec![
        contract_method_spec(METHOD_EVENT_EMIT)
            .expect("core plugin contract missing METHOD_EVENT_EMIT"),
        contract_method_spec(impromptu_core::plugin::METHOD_STATE_GET)
            .expect("core plugin contract missing METHOD_STATE_GET"),
        MethodSpec::rpc::<BridgeReadParams, StoreReadResult>(BRIDGE_METHOD_STORE_READ),
        MethodSpec::rpc::<BridgeTryReadTableParams, BridgeTryReadTableResult>(
            BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        ),
        MethodSpec::rpc::<BridgeCommitParams, CommitResult>(BRIDGE_METHOD_STORE_COMMIT),
        MethodSpec::rpc::<BridgeEnsureTableParams, Value>(BRIDGE_METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<BridgeOpenSiblingParams, BridgeOpenSiblingResult>(
            BRIDGE_METHOD_STORE_OPEN_SIBLING,
        ),
    ]
}

/// Complete `MethodSpec` contract catalog for `packages/telemetry/` (`plugin` + `host` sides).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = telemetry_plugin_methods();
    specs.extend(telemetry_host_methods());
    specs
}
