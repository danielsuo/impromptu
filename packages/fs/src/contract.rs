//! Typed `core::rpc` contract, [`MethodSpec`] catalog, tool/event/table constants, and
//! `JsonSchema`-derived parameter/result payloads for `impromptu_fs` (`packages/fs/`).
//!
//! Honors `tools/verify/doctor.sh` (`PluginBuilder` single-path runtime; no `src/rpc.rs` file in
//! non-store OSS plugins).

pub use crate::attachments::{
    AttachmentDataResponse, AttachmentErrorCode, AttachmentItem, AttachmentItemKind,
    AttachmentListParams, AttachmentListResponse, AttachmentPayload, AttachmentReadParams,
    AttachmentRpcError, AttachmentUploadParams, FsAttachmentErrorReason, ATTACHMENT_SOURCE_FILES,
    MAX_FS_ATTACHMENT_BYTES, METHOD_ATTACHMENTS_LIST, METHOD_ATTACHMENTS_READ,
    METHOD_ATTACHMENTS_UPLOAD,
};
pub use crate::fs::EditMode;
pub use crate::watcher::{FsChangeBatch, WatchEntry};
pub use impromptu_core::plugin::{
    ConfigReloadParams,
    ConfigReloadResult,
    EmitMsg,
    EventParams,
    HelloParams,
    HelloReply,
    ShutdownParams,
    StateGetParams,
    StateGetResult,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
pub use impromptu_core::plugin::{EventHandleResult, ToolCallResult};
pub use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const METHOD_STORE_TABLE_PUT: &str = "store/table_put";
pub const METHOD_STORE_TABLE_DELETE: &str = "store/table_delete";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreTableFormat {
    #[default]
    Nested,
    Flat,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTablePutParams {
    pub table: String,
    pub pk: Option<Value>,
    pub row: Value,
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableDeleteParams {
    pub table: String,
    pub pk: Value,
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// Contract major version matching `packages/fs/plugin.toml` (`rpc_version = 1`).
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const PLUGIN_NAME: &str = "fs";
pub const PLUGIN_VERSION: &str = "0.1.0";

/// Tool names exposed on `tools/list` and `packages/fs/plugin.toml`.
pub const TOOL_READ_FILE: &str = "read_file";
pub const TOOL_EDIT_FILE: &str = "edit_file";
pub const TOOL_GLOB: &str = "glob";
pub const TOOL_GREP: &str = "grep";
pub const TOOL_FS_WATCH: &str = "fs_watch";
pub const TOOL_FS_UNWATCH: &str = "fs_unwatch";
pub const TOOL_FS_LIST_WATCHES: &str = "fs_list_watches";

/// Event emitted on file modifications and Store table synced by `FsWatcherManager`.
pub const EVENT_FS_CHANGED: &str = "fs.changed";
pub const TABLE_WATCHED_PATHS: &str = "watched_paths";

// Typed arguments for `read_file` (`DoorClass::Read`).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    #[schemars(length(min = 1))]
    pub file_path: String,
    #[schemars(range(min = 1))]
    pub offset: Option<u64>,
    #[schemars(range(min = 1))]
    pub limit: Option<u64>,
}

// Typed arguments for `edit_file` (`DoorClass::TwoWay`).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    #[schemars(length(min = 1))]
    pub file_path: String,
    pub mode: Option<EditMode>,
    pub old_string: Option<String>,
    pub new_string: String,
    #[serde(default)]
    pub replace_all: bool,
}

// Typed arguments for `glob` (`DoorClass::Read`).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GlobArgs {
    #[schemars(length(min = 1))]
    pub pattern: String,
    pub path: Option<String>,
    #[schemars(range(min = 1))]
    pub limit: Option<usize>,
}

// Typed arguments for `grep` (`DoorClass::Read`).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrepArgs {
    #[schemars(length(min = 1))]
    pub pattern: String,
    pub path: Option<String>,
    pub glob: Option<String>,
    #[serde(default)]
    pub case_insensitive: bool,
    #[schemars(range(min = 1))]
    pub limit: Option<usize>,
}

// Typed arguments for `fs_watch` (`DoorClass::TwoWay`).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchArgs {
    #[schemars(length(min = 1))]
    pub path: String,
    pub recursive: Option<bool>,
    pub label: Option<String>,
}

/// Typed result payload for `fs_watch`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct WatchResult {
    pub ok: bool,
    pub watch: WatchEntry,
}

// Typed arguments for `fs_unwatch` (`DoorClass::TwoWay`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnwatchArgs {
    pub path: Option<String>,
    pub watch_id: Option<String>,
}

/// Typed result payload for `fs_unwatch`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct UnwatchResult {
    pub ok: bool,
    pub removed: bool,
    pub watch: Option<WatchEntry>,
}

// Typed arguments for `fs_list_watches` (`DoorClass::Read`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWatchesArgs {}

/// Typed result payload for `fs_list_watches`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ListWatchesResult {
    pub count: usize,
    pub watches: Vec<WatchEntry>,
}

/// Returns ONLY the true `core::rpc` NDJSON [`MethodSpec`]s served by `impromptu-fs`, derived
/// directly from [`crate::plugin_builder`] so it matches live `HelloReply.methods` and
/// `rpc/methods` 1:1.
pub fn fs_plugin_methods() -> Vec<MethodSpec> {
    crate::plugin_builder(None)
        .method_specs()
        .expect("static fs PluginBuilder MethodSpecs must register cleanly")
}

/// Alias for [`fs_plugin_methods`].
pub fn methods() -> Vec<MethodSpec> {
    fs_plugin_methods()
}

/// Returns the host-directed `core::rpc` [`MethodSpec`]s invoked by `impromptu-fs`
/// (`event/emit`, `state/get`, `store/table_put`, `store/table_delete`).
pub fn fs_host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::notify::<EmitMsg>(METHOD_EVENT_EMIT),
        MethodSpec::rpc::<StateGetParams, StateGetResult>(METHOD_STATE_GET),
        MethodSpec::rpc::<StoreTablePutParams, Value>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTableDeleteParams, Value>(METHOD_STORE_TABLE_DELETE),
    ]
}
