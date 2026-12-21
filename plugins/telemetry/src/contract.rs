//! Single typed `core::rpc` contract, config/event/payload structs, and collected
//! [`MethodSpec`] catalog for `plugins/telemetry/` (honoring `verifiers/doctor.sh:1205`).

use crate::usage_store::UsageRecord;
pub use impromptu_core::plugin::{
    CallbackDecl,
    CallbackDelivery,
    CallbackMode,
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
pub use impromptu_turn::plugin::{contract_method_spec, EventHandleResult};
pub use impromptu_store::rpc::{METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PUT};
pub use impromptu_core::rpc::{CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_turn::JsonSchema;
use impromptu_store::{ColType, StoreRecord};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub const PLUGIN_NAME: &str = "telemetry";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const CONFIG_SECTION: &str = "telemetry";

// ── Event, table & capability constants matching `plugin.toml` ──────────────────────────────────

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

pub const TABLE_MODELS: &str = "models";
pub const TABLE_USAGE: &str = "usage";

pub const CONSUMED_EVENTS: &[&str] = &["app.*", "turn.*", "step.*", "tool.*", "model.*"];
pub const EMITTED_EVENTS: &[&str] = &[EVENT_IO_STDOUT];
pub const CALLBACK_EVENTS: &[&str] = &[EVENT_APP_SHUTDOWN, EVENT_WILDCARD];
pub const READ_TABLES: &[&str] = &[TABLE_MODELS];
pub const WRITE_TABLES: &[&str] = &[TABLE_USAGE];
pub const HOST_CAPABILITIES: &[&str] = &["events.blocking", "events.observe", "events.emit", "tables"];

// ── Null-safe deserialization & validation helpers ──────────────────────────────────────────────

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

// ── Manifest-synced callback & table declarations ───────────────────────────────────────────────

/// Canonical callback declarations matching `plugins/telemetry/plugin.toml`.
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

/// Canonical `usage` table declaration derived from [`UsageRecord::SCHEMA`] matching `plugin.toml`.
pub fn usage_table_decl() -> TableDecl {
    let schema = UsageRecord::SCHEMA;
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
        MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
    ]
}

/// Host-side `core::rpc` methods invoked by `telemetry` (`event/emit`, `store/table_get`,
/// `store/table_put`).
pub fn telemetry_host_methods() -> Vec<MethodSpec> {
    let store_host = impromptu_store::rpc::store_host_methods();
    let find_store = |m: &str| {
        store_host
            .iter()
            .find(|s| s.method == m)
            .cloned()
            .unwrap_or_else(|| panic!("impromptu_store contract missing {m}"))
    };
    vec![
        contract_method_spec(METHOD_EVENT_EMIT)
            .expect("core plugin contract missing METHOD_EVENT_EMIT"),
        find_store(METHOD_STORE_TABLE_GET),
        find_store(METHOD_STORE_TABLE_PUT),
    ]
}

/// Complete `MethodSpec` contract catalog for `plugins/telemetry/` (`plugin` + `host` sides).
pub fn methods() -> Vec<MethodSpec> {
    let mut specs = telemetry_plugin_methods();
    specs.extend(telemetry_host_methods());
    specs
}
