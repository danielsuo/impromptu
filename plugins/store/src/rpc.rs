//! Typed `core::rpc` contract (`store/*`) shared by `impromptu-store`, external store plugins,
//! and [`crate::rpc_backend::RpcStoreBackend`].

use crate::backend::{
    CommitError, CommitOp, CommitResult, Handle, IncomingTreeQuery, IncomingTreeResult,
    OpCompletion, OpReserveResult, OpStatusRecord, Precondition, StoreEvent, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, TaggedPageQuery, TaggedPageResult,
};
use crate::export::{StoreExportRequest, StoreExportResult};
use crate::orm::TableSpec;
pub use crate::pubsub::WatchFilter;
use crate::scratch::{ScratchCommitRequest, ScratchCommitResponse};
use impromptu_core::plugin::{
    TableDecl,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::contract_method_spec;
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const METHOD_STORE_OPEN: &str = "store/open";
pub const METHOD_STORE_CLOSE: &str = "store/close";
pub const METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
pub const METHOD_STORE_READ: &str = "store/read";
pub const METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
pub const METHOD_STORE_COMMIT: &str = "store/commit";
pub const METHOD_STORE_WATCH: &str = "store/watch";
pub const METHOD_STORE_ENSURE_TABLES: &str = "store/ensure_tables";
pub const METHOD_STORE_TABLE_QUERY: &str = "store/table_query";
pub const METHOD_STORE_TABLE_GET: &str = "store/table_get";
pub const METHOD_STORE_TABLE_PUT: &str = "store/table_put";
pub const METHOD_STORE_TABLE_PATCH: &str = "store/table_patch";
pub const METHOD_STORE_TABLE_DELETE: &str = "store/table_delete";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreTableFormat {
    #[default]
    Nested,
    Flat,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreEnsureTablesParams {
    pub tables: Vec<TableDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOkResult {
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableQueryParams {
    pub table: String,
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableGetParams {
    pub table: String,
    pub pk: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTablePatchParams {
    pub table: String,
    pub pk: Value,
    pub fields: BTreeMap<String, Value>,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreRowsResult {
    pub rows: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreRowResult {
    pub row: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreDeletedResult {
    pub deleted: bool,
}

pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const METHOD_STORE_OPEN_SIBLING: &str = "store/open_sibling";
pub const METHOD_STORE_DROP_TABLE: &str = "store/drop_table";
pub const METHOD_STORE_SIMULATE_SCRATCH: &str = "store/simulate_scratch";
pub const METHOD_STORE_FILE_ACTION: &str = "store/file_action";
pub const METHOD_STORE_RESERVE_OP: &str = "store/reserve_op";
pub const METHOD_STORE_COMPLETE_OP: &str = "store/complete_op";
pub const METHOD_STORE_FAIL_OP_UNKNOWN: &str = "store/fail_op_unknown";
pub const METHOD_STORE_OP_STATUS: &str = "store/op_status";
pub const METHOD_STORE_PRUNE_EVENTS: &str = "store/prune_events";
pub const METHOD_STORE_ACTIVE_NODES_PAGE: &str = "store/active_nodes_page";
pub const METHOD_STORE_TAGGED_PAGE: &str = "store/tagged_page";
pub const METHOD_STORE_INCOMING_TREE: &str = "store/incoming_tree";
pub const METHOD_STORE_EXPORT: &str = "store/export";

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOpenParams {
    /// Target URI or path: `"memory"`, `"/path/to/store.db"`, `"sqlite:///path/to/store.db"`, or
    /// a backend-specific URI.
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_ms: Option<u64>,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
}

impl std::fmt::Debug for StoreOpenParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreOpenParams")
            .field("target", &crate::adapter::redact_store_uri(&self.target))
            .field("scope", &self.scope)
            .field("poll_ms", &self.poll_ms)
            .field("read_only", &self.read_only)
            .field("config_path", &self.config_path)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOpenResult {
    pub store_id: String,
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub head_seq: u64,
    /// Edge kinds currently isolated from destination-handle watch fanout on this store
    /// (from installed `isolated_edge_kinds` plugin manifests and prior privileged registrations),
    /// so client-side `PublishHub` fanout stays in sync from the very first event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolated_edge_kinds: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreCloseParams {
    pub store_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOpenSiblingParams {
    pub store_id: String,
    pub filename: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOpenSiblingResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<StoreOpenResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreDropTableParams {
    pub store_id: String,
    pub table: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreDropTableResult {
    pub dropped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreCloseResult {
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreEnsureTableParams {
    pub store_id: String,
    pub spec: TableSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreReadParams {
    pub store_id: String,
    pub req: StoreRead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreActiveNodesPageParams {
    pub store_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreTaggedPageParams {
    pub store_id: String,
    pub req: TaggedPageQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreIncomingTreeParams {
    pub store_id: String,
    pub req: IncomingTreeQuery,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreTryReadTableParams {
    pub store_id: String,
    pub spec: TableSpec,
    pub req: StoreRead,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTryReadTableResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<StoreReadResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreCommitParams {
    pub store_id: String,
    #[serde(default)]
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegated_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolated_edge_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreWatchParams {
    pub store_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handles: Option<Vec<Handle>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<WatchFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreWatchEnded {
    pub stopped: String,
    pub last_seq: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreSimulateScratchParams {
    /// Optional open `store_id` to fork from; when `None`, simulates against an empty scratch store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default)]
    pub known_tables: Vec<TableSpec>,
    pub req: ScratchCommitRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreFileActionParams {
    pub store_id: String,
    pub path: String,
    pub action: StoreFileAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreReserveOpParams {
    pub store_id: String,
    pub caller: String,
    pub client_op_id: String,
    pub boot_id: String,
    pub request_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreCompleteOpParams {
    pub store_id: String,
    pub caller: String,
    pub client_op_id: String,
    pub boot_id: String,
    pub completion: OpCompletion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreFailOpUnknownParams {
    pub store_id: String,
    pub caller: String,
    pub client_op_id: String,
    pub boot_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreOpStatusParams {
    pub store_id: String,
    pub caller: String,
    pub client_op_id: String,
    #[serde(default)]
    pub current_boot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_request_hash: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOpStatusResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<OpStatusRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StorePruneEventsParams {
    pub store_id: String,
    pub through_seq: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StorePruneEventsResult {
    pub deleted: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreExportParams {
    pub store_id: String,
    pub req: StoreExportRequest,
}

pub fn commit_error_to_rpc(err: CommitError) -> RpcError {
    match err {
        CommitError::Validation(msg) => RpcError::new(RpcErrorCode::InvalidParams, msg),
        CommitError::PreconditionFailed(msg) => RpcError::with_data(
            RpcErrorCode::PreconditionFailed,
            msg,
            json!({ "kind": "precondition_failed" }),
        ),
        CommitError::IdempotencyConflict(msg) => RpcError::with_data(
            RpcErrorCode::PreconditionFailed,
            msg,
            json!({ "kind": "idempotency_conflict" }),
        ),
        CommitError::PermissionDenied(msg) => RpcError::with_data(
            RpcErrorCode::InvalidParams,
            msg,
            json!({ "kind": "permission_denied" }),
        ),
        CommitError::Vetoed { func, reason } => {
            let msg = format!("commit vetoed by '{func}': {reason}");
            RpcError::with_data(
                RpcErrorCode::PreconditionFailed,
                msg,
                json!({ "kind": "vetoed", "func": func, "reason": reason }),
            )
        }
        CommitError::DepthExceeded { depth, max } => {
            let msg = format!("store hook event depth exceeded ({depth} >= {max})");
            RpcError::with_data(
                RpcErrorCode::InvalidParams,
                msg,
                json!({ "kind": "depth_exceeded", "depth": depth, "max": max }),
            )
        }
        CommitError::Backend(msg) => RpcError::new(RpcErrorCode::InternalError, msg),
    }
}

pub fn rpc_error_to_commit(err: RpcError) -> CommitError {
    let kind = err.data.as_ref().and_then(|d| d.get("kind").and_then(|v| v.as_str()));
    match kind {
        Some("permission_denied") => return CommitError::PermissionDenied(err.message),
        Some("vetoed") => {
            let data = err.data.as_ref();
            let func = data
                .and_then(|d| d.get("func").and_then(|v| v.as_str()))
                .unwrap_or("unknown")
                .to_string();
            let reason = data
                .and_then(|d| d.get("reason").and_then(|v| v.as_str()))
                .unwrap_or(&err.message)
                .to_string();
            return CommitError::Vetoed { func, reason };
        }
        Some("depth_exceeded") => {
            let data = err.data.as_ref();
            let depth =
                data.and_then(|d| d.get("depth").and_then(|v| v.as_u64())).unwrap_or(0) as u32;
            let max = data.and_then(|d| d.get("max").and_then(|v| v.as_u64())).unwrap_or(0) as u32;
            return CommitError::DepthExceeded { depth, max };
        }
        Some("precondition_failed") => return CommitError::PreconditionFailed(err.message),
        Some("idempotency_conflict") => return CommitError::IdempotencyConflict(err.message),
        _ => {}
    }
    if err.code == RpcErrorCode::PreconditionFailed.code() {
        CommitError::PreconditionFailed(err.message)
    } else if err.code == RpcErrorCode::InvalidParams.code() {
        CommitError::Validation(err.message)
    } else {
        CommitError::Backend(err.message)
    }
}

/// Typed `store/*` [`MethodSpec`] catalog shared by `impromptu-store` and external store plugins.
pub fn store_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<StoreOpenParams, StoreOpenResult>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<StoreOpenSiblingParams, StoreOpenSiblingResult>(
            METHOD_STORE_OPEN_SIBLING,
        ),
        MethodSpec::rpc::<StoreCloseParams, StoreCloseResult>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<StoreEnsureTableParams, StoreOkResult>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<StoreDropTableParams, StoreDropTableResult>(METHOD_STORE_DROP_TABLE),
        MethodSpec::rpc::<StoreReadParams, StoreReadResult>(METHOD_STORE_READ),
        MethodSpec::rpc::<StoreActiveNodesPageParams, Vec<crate::Node>>(
            METHOD_STORE_ACTIVE_NODES_PAGE,
        ),
        MethodSpec::rpc::<StoreTaggedPageParams, TaggedPageResult>(METHOD_STORE_TAGGED_PAGE),
        MethodSpec::rpc::<StoreIncomingTreeParams, IncomingTreeResult>(METHOD_STORE_INCOMING_TREE),
        MethodSpec::rpc::<StoreTryReadTableParams, StoreTryReadTableResult>(
            METHOD_STORE_TRY_READ_TABLE,
        ),
        MethodSpec::rpc::<StoreCommitParams, CommitResult>(METHOD_STORE_COMMIT),
        MethodSpec::rpc::<StoreSimulateScratchParams, ScratchCommitResponse>(
            METHOD_STORE_SIMULATE_SCRATCH,
        ),
        MethodSpec::rpc::<StoreFileActionParams, StoreFileResult>(METHOD_STORE_FILE_ACTION),
        MethodSpec::rpc::<StoreReserveOpParams, OpReserveResult>(METHOD_STORE_RESERVE_OP),
        MethodSpec::rpc::<StoreCompleteOpParams, OpStatusRecord>(METHOD_STORE_COMPLETE_OP),
        MethodSpec::rpc::<StoreFailOpUnknownParams, StoreOpStatusResult>(
            METHOD_STORE_FAIL_OP_UNKNOWN,
        ),
        MethodSpec::rpc::<StoreOpStatusParams, StoreOpStatusResult>(METHOD_STORE_OP_STATUS),
        MethodSpec::rpc::<StorePruneEventsParams, StorePruneEventsResult>(
            METHOD_STORE_PRUNE_EVENTS,
        ),
        MethodSpec::rpc::<StoreExportParams, StoreExportResult>(METHOD_STORE_EXPORT),
        MethodSpec::stream::<StoreWatchParams, StoreEvent, StoreWatchEnded>(METHOD_STORE_WATCH),
    ]
}

/// Returns the host-side `store/*` table-bridge [`MethodSpec`] entries.
pub fn store_host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<StoreEnsureTablesParams, StoreOkResult>(METHOD_STORE_ENSURE_TABLES),
        MethodSpec::rpc::<StoreTableQueryParams, StoreRowsResult>(METHOD_STORE_TABLE_QUERY),
        MethodSpec::rpc::<StoreTableGetParams, StoreRowResult>(METHOD_STORE_TABLE_GET),
        MethodSpec::rpc::<StoreTablePutParams, StoreRowResult>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTablePatchParams, StoreRowResult>(METHOD_STORE_TABLE_PATCH),
        MethodSpec::rpc::<StoreTableDeleteParams, StoreDeletedResult>(METHOD_STORE_TABLE_DELETE),
    ]
}

/// Returns the untyped `StoreBackend` contract [`MethodSpec`] entries.
pub fn store_backend_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_READ),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_TRY_READ_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_COMMIT),
        MethodSpec::stream::<Value, Value, Value>(METHOD_STORE_WATCH),
    ]
}

/// Full [`MethodSpec`] catalog exposed by a standalone `store` `plugin.toml` binary.
pub fn methods() -> Vec<MethodSpec> {
    let mut out: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
    ]
    .into_iter()
    .filter_map(contract_method_spec)
    .collect();
    out.extend(store_methods());
    out
}

pub mod export {
    //! Bounded, cursor-paginated, read-only Store export contract (`store/export`).
    //!
    //! Used by pure-Rust store mirrors (such as `impromptu-postgres-store mirror`) to stream
    //! active and deleted `nodes`, `node_tag_index`, `edges`, compacted `events`, discovered
    //! non-builtin ORM tables, and optional `blobs/` metadata over `core::rpc` without pulling
    //! SQLite into downstream backend crates or buffering entire tables in memory.

    use crate::backend::{Edge, Node, NodeTagEntry, StoreEvent, StoreSyncMeta};
    use crate::orm::{RowData, SqlVal, TableSpec};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    /// Default rows returned per `store/export` page when `limit` is omitted.
    pub const DEFAULT_EXPORT_LIMIT: usize = 500;
    /// Maximum rows returned per `store/export` page.
    pub const MAX_EXPORT_LIMIT: usize = 5_000;
    /// Soft byte budget per `store/export` page (always emits at least one row when available).
    pub const MAX_EXPORT_PAGE_BYTES: usize = 8 * 1024 * 1024;
    /// Store-relative directory prefix exported by [`StoreExportRequest::Blobs`].
    pub const EXPORT_BLOBS_PREFIX: &str = "blobs/";
    /// `store_meta` key prefix persisting exact [`TableSpec`] JSON for SQLite ORM tables.
    pub const STORE_META_TABLE_SPEC_PREFIX: &str = "__table_spec__:";

    /// Clamps an optional caller-supplied page limit into `1..=MAX_EXPORT_LIMIT`.
    pub fn clamp_export_limit(limit: Option<usize>) -> usize {
        limit.unwrap_or(DEFAULT_EXPORT_LIMIT).clamp(1, MAX_EXPORT_LIMIT)
    }

    /// Returns the `store_meta` key used to persist an ORM table's exact [`TableSpec`].
    pub fn table_spec_meta_key(table: &str) -> String {
        format!("{STORE_META_TABLE_SPEC_PREFIX}{table}")
    }

    /// Discovered non-builtin ORM table metadata included in [`StoreExportManifest`].
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    pub struct ExportTableInfo {
        pub spec: TableSpec,
        pub row_count: u64,
        /// Sum of `version` across all rows for `versioned` tables (detects in-place
        /// `silent: true` writes without scanning full row bodies).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version_sum: Option<u64>,
        /// Maximum `updated_at` across all rows for non-empty `versioned` tables.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_updated_at: Option<i64>,
        /// `true` when column types were inferred solely from SQLite storage affinities
        /// (`INTEGER` / `TEXT`) because no exact [`TableSpec`] was recorded, so `Int` and
        /// `Text` columns may represent logical `Bool` or `Json` columns.
        #[serde(default)]
        pub affinity_inferred: bool,
    }

    /// Point-in-time read-only summary of a source Store returned by `StoreExportRequest::Manifest`.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[serde(default)]
    pub struct StoreExportManifest {
        pub source_kind: String,
        pub sync_meta: StoreSyncMeta,
        pub after_cursor: u64,
        pub active_nodes: u64,
        pub deleted_nodes: u64,
        pub node_tag_entries: u64,
        pub edges: u64,
        pub events: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub min_event_seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub max_event_seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub max_node_updated_at: Option<i64>,
        pub tables: Vec<ExportTableInfo>,
        /// Count of regular files under `blobs/` when `include_blobs` was requested.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub blobs: Option<u64>,
    }

    /// Exclusive keyset cursor for [`StoreExportRequest::NodeTagEntries`] (`(tag, node_id)` ASC).
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
    pub struct ExportTagCursor {
        pub tag: String,
        pub node_id: String,
    }

    /// Exclusive keyset cursor for [`StoreExportRequest::Edges`] (`(src, dst, kind)` ASC).
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
    pub struct ExportEdgeCursor {
        pub src: String,
        pub dst: String,
        pub kind: String,
    }

    /// Lightweight primary-key and version entry for [`StoreExportRequest::TableKeys`].
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
    pub struct ExportTableKey {
        pub pk: SqlVal,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub updated_at: Option<i64>,
    }

    /// Metadata for a single content-addressed or store-relative file under `blobs/`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    pub struct ExportBlobMeta {
        pub path: String,
        pub sha256: String,
        pub size_bytes: u64,
    }

    /// Bounded read-only export query dispatched via `StoreBackend::export` and `store/export`.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
    #[serde(tag = "op", rename_all = "snake_case")]
    pub enum StoreExportRequest {
        /// Returns counts, sync/compaction metadata, `after_cursor`, and discovered ORM tables.
        Manifest {
            #[serde(default)]
            include_blobs: bool,
        },
        /// Streams active and deleted `nodes` ordered by `id ASC` (binary/codepoint order).
        Nodes {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            min_updated_at: Option<i64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams `node_tag_index` entries ordered by `(tag, node_id) ASC` (binary order).
        NodeTagEntries {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after: Option<ExportTagCursor>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams `edges` ordered by `(src, dst, kind) ASC` (binary order).
        Edges {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after: Option<ExportEdgeCursor>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams `events` with `seq > after_seq` (and `<= through_seq` when set), `seq ASC`.
        Events {
            #[serde(default)]
            after_seq: u64,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            through_seq: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams rows of a non-builtin ORM table ordered by primary key `ASC` (binary/numeric).
        TableRows {
            table: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_pk: Option<SqlVal>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            min_updated_at: Option<i64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams `(pk, version, updated_at)` keys of a non-builtin ORM table ordered by PK `ASC`.
        TableKeys {
            table: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_pk: Option<SqlVal>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
        /// Streams metadata for regular files under `blobs/` ordered by `path ASC`.
        Blobs {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_path: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        },
    }

    /// Response returned by `StoreBackend::export` and `store/export`.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
    #[serde(tag = "op", rename_all = "snake_case")]
    pub enum StoreExportResult {
        Manifest(StoreExportManifest),
        Nodes {
            rows: Vec<Node>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<String>,
        },
        NodeTagEntries {
            rows: Vec<NodeTagEntry>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<ExportTagCursor>,
        },
        Edges {
            rows: Vec<Edge>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<ExportEdgeCursor>,
        },
        Events {
            rows: Vec<StoreEvent>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<u64>,
        },
        TableRows {
            rows: Vec<RowData>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<SqlVal>,
        },
        TableKeys {
            rows: Vec<ExportTableKey>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<SqlVal>,
        },
        Blobs {
            rows: Vec<ExportBlobMeta>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            next_cursor: Option<String>,
        },
    }

    /// Builds a bounded page of [`ExportBlobMeta`] from an in-memory `path -> bytes` map.
    pub(crate) fn export_memory_blobs(
        files: &BTreeMap<String, Vec<u8>>,
        after_path: Option<&str>,
        limit: Option<usize>,
    ) -> StoreExportResult {
        use std::ops::Bound;
        let cap = clamp_export_limit(limit);
        let start = match after_path {
            Some(p) => Bound::Excluded(p),
            None => Bound::Included(EXPORT_BLOBS_PREFIX),
        };
        let mut rows = Vec::new();
        let mut has_more = false;
        for (path, data) in files.range::<str, _>((start, Bound::Unbounded)) {
            if !path.starts_with(EXPORT_BLOBS_PREFIX) {
                if path.as_str() > EXPORT_BLOBS_PREFIX {
                    break;
                }
                continue;
            }
            if rows.len() == cap {
                has_more = true;
                break;
            }
            rows.push(ExportBlobMeta {
                path: path.clone(),
                sha256: hex::encode(Sha256::digest(data)),
                size_bytes: u64::try_from(data.len()).unwrap_or(u64::MAX),
            });
        }
        let next_cursor = has_more.then(|| rows.last().map(|r| r.path.clone())).flatten();
        StoreExportResult::Blobs { rows, next_cursor }
    }

    pub(crate) fn count_memory_blobs<'a>(paths: impl Iterator<Item = &'a String>) -> u64 {
        paths.filter(|p| p.starts_with(EXPORT_BLOBS_PREFIX)).count() as u64
    }

    /// One newline-delimited JSON record in a lossless, backend-agnostic `store/export` stream
    /// (produced via `StoreBackend::export` + `file_action` and consumed by offline importers such
    /// as `impromptu-store import-ndjson`).
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "record", rename_all = "snake_case")]
    pub enum StoreExportRecord {
        Manifest {
            manifest: StoreExportManifest,
        },
        Nodes {
            rows: Vec<Node>,
        },
        NodeTagEntries {
            rows: Vec<NodeTagEntry>,
        },
        Edges {
            rows: Vec<Edge>,
        },
        Events {
            rows: Vec<StoreEvent>,
        },
        TableRows {
            table: String,
            rows: Vec<RowData>,
        },
        Blob {
            path: String,
            sha256: String,
            size_bytes: u64,
            data_b64: String,
        },
        End,
    }

    /// Streams a complete, lossless [`StoreExportRecord`] NDJSON snapshot of `backend` to `writer`
    /// using bounded `StoreBackend::export` cursor pages (and `file_action(Read)` for `blobs/` when
    /// `include_blobs` is `true`). Re-reads the manifest before emitting `End` and fails closed if
    /// `head_seq`, `events_floor_seq`, `after_cursor`, or counts drifted mid-export (ensuring the
    /// source was quiesced).
    pub fn write_store_export_ndjson(
        backend: &dyn crate::backend::StoreBackend,
        batch_size: usize,
        include_blobs: bool,
        writer: &mut impl std::io::Write,
    ) -> Result<StoreExportManifest, String> {
        use crate::backend::{StoreFileAction, StoreFileResult};
        use base64::Engine as _;
        use StoreExportRecord as Rec;
        use StoreExportRequest as Q;
        use StoreExportResult as R;

        let limit = Some(clamp_export_limit(Some(batch_size)));
        let write_rec = |w: &mut dyn std::io::Write, rec: &Rec| -> Result<(), String> {
            serde_json::to_writer(&mut *w, rec)
                .map_err(|e| format!("encode export NDJSON record: {e}"))?;
            w.write_all(b"\n").map_err(|e| format!("write export NDJSON newline: {e}"))
        };

        let manifest = match backend.export(Q::Manifest { include_blobs })? {
            R::Manifest(m) => m,
            _ => return Err("unexpected store/export response for Manifest".into()),
        };
        write_rec(writer, &Rec::Manifest { manifest: manifest.clone() })?;

        let mut after_id: Option<String> = None;
        loop {
            match backend.export(Q::Nodes { after_id, min_updated_at: None, limit })? {
                R::Nodes { rows, next_cursor } => {
                    if !rows.is_empty() {
                        write_rec(writer, &Rec::Nodes { rows })?;
                    }
                    match next_cursor {
                        Some(c) => after_id = Some(c),
                        None => break,
                    }
                }
                _ => return Err("unexpected store/export response for Nodes".into()),
            }
        }

        let mut after_tag: Option<ExportTagCursor> = None;
        loop {
            match backend.export(Q::NodeTagEntries { after: after_tag, limit })? {
                R::NodeTagEntries { rows, next_cursor } => {
                    if !rows.is_empty() {
                        write_rec(writer, &Rec::NodeTagEntries { rows })?;
                    }
                    match next_cursor {
                        Some(c) => after_tag = Some(c),
                        None => break,
                    }
                }
                _ => return Err("unexpected store/export response for NodeTagEntries".into()),
            }
        }

        let mut after_edge: Option<ExportEdgeCursor> = None;
        loop {
            match backend.export(Q::Edges { after: after_edge, limit })? {
                R::Edges { rows, next_cursor } => {
                    if !rows.is_empty() {
                        write_rec(writer, &Rec::Edges { rows })?;
                    }
                    match next_cursor {
                        Some(c) => after_edge = Some(c),
                        None => break,
                    }
                }
                _ => return Err("unexpected store/export response for Edges".into()),
            }
        }

        let mut after_seq = 0u64;
        let through_seq = Some(manifest.sync_meta.head_seq);
        loop {
            match backend.export(Q::Events { after_seq, through_seq, limit })? {
                R::Events { rows, next_cursor } => {
                    if !rows.is_empty() {
                        write_rec(writer, &Rec::Events { rows })?;
                    }
                    match next_cursor {
                        Some(c) if c > after_seq => after_seq = c,
                        Some(c) => {
                            return Err(format!(
                                "non-monotonic export Events cursor: {c} <= {after_seq}"
                            ));
                        }
                        None => break,
                    }
                }
                _ => return Err("unexpected store/export response for Events".into()),
            }
        }

        for tbl in &manifest.tables {
            let mut after_pk: Option<SqlVal> = None;
            loop {
                match backend.export(Q::TableRows {
                    table: tbl.spec.name.clone(),
                    after_pk,
                    min_updated_at: None,
                    limit,
                })? {
                    R::TableRows { rows, next_cursor } => {
                        if !rows.is_empty() {
                            write_rec(writer, &Rec::TableRows { table: tbl.spec.name.clone(), rows })?;
                        }
                        match next_cursor {
                            Some(c) => after_pk = Some(c),
                            None => break,
                        }
                    }
                    _ => {
                        return Err(format!(
                            "unexpected store/export response for TableRows '{}'",
                            tbl.spec.name
                        ));
                    }
                }
            }
        }

        if include_blobs {
            let mut after_path: Option<String> = None;
            loop {
                match backend.export(Q::Blobs { after_path, limit })? {
                    R::Blobs { rows, next_cursor } => {
                        for meta in rows {
                            let bytes = match backend.file_action(&meta.path, StoreFileAction::Read)? {
                                StoreFileResult::Bytes { data: Some(b) } => b,
                                StoreFileResult::Bytes { data: None } => {
                                    return Err(format!(
                                        "exported blob '{}' disappeared during read",
                                        meta.path
                                    ));
                                }
                                _ => {
                                    return Err(format!(
                                        "unexpected file_action(Read) result for '{}'",
                                        meta.path
                                    ));
                                }
                            };
                            if bytes.len() as u64 != meta.size_bytes {
                                return Err(format!(
                                    "exported blob '{}' size changed: expected {}, got {}",
                                    meta.path,
                                    meta.size_bytes,
                                    bytes.len()
                                ));
                            }
                            let got_sha = hex::encode(Sha256::digest(&bytes));
                            if !got_sha.eq_ignore_ascii_case(&meta.sha256) {
                                return Err(format!(
                                    "exported blob '{}' sha256 changed: expected {}, got {got_sha}",
                                    meta.path, meta.sha256
                                ));
                            }
                            let data_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            write_rec(
                                writer,
                                &Rec::Blob {
                                    path: meta.path,
                                    sha256: meta.sha256,
                                    size_bytes: meta.size_bytes,
                                    data_b64,
                                },
                            )?;
                        }
                        match next_cursor {
                            Some(c) => after_path = Some(c),
                            None => break,
                        }
                    }
                    _ => return Err("unexpected store/export response for Blobs".into()),
                }
            }
        }

        let after_manifest = match backend.export(Q::Manifest { include_blobs })? {
            R::Manifest(m) => m,
            _ => return Err("unexpected store/export response for post-export Manifest".into()),
        };
        if after_manifest != manifest {
            return Err(format!(
                "source store mutated during export (head_seq {} -> {}, after_cursor {} -> {}); quiesce writers and retry",
                manifest.sync_meta.head_seq,
                after_manifest.sync_meta.head_seq,
                manifest.after_cursor,
                after_manifest.after_cursor
            ));
        }

        write_rec(writer, &Rec::End)?;
        writer.flush().map_err(|e| format!("flush export NDJSON stream: {e}"))?;
        Ok(manifest)
    }

    /// Estimates the serialized byte footprint of one exported ORM [`RowData`] for
    /// enforcing [`MAX_EXPORT_PAGE_BYTES`] consistently across `StoreBackend::export` impls.
    pub fn approx_row_bytes(row: &RowData) -> usize {
        let mut n = 32usize;
        for (k, v) in &row.columns {
            n = n.saturating_add(k.len() + 8);
            n = n.saturating_add(match v {
                SqlVal::Null | SqlVal::Bool(_) | SqlVal::Int(_) | SqlVal::Real(_) => 16,
                SqlVal::Text(s) => s.len(),
                SqlVal::Blob(b) => b.len().saturating_mul(4),
                SqlVal::Json(j) => j.to_string().len(),
            });
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_method_specs_validate_and_roundtrip_commit_errors() {
        let specs = methods();
        assert_eq!(specs.len(), 24);
        for spec in &specs {
            spec.validate().unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
        }
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_ACTIVE_NODES_PAGE));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_SIMULATE_SCRATCH));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_FILE_ACTION));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_RESERVE_OP));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_OP_STATUS));
        assert!(specs.iter().any(|s| s.method == METHOD_TOOLS_LIST));
        assert!(specs.iter().any(|s| s.method == METHOD_TOOLS_CALL));
        for err in [
            CommitError::Validation("bad id".into()),
            CommitError::PreconditionFailed("version mismatch".into()),
            CommitError::IdempotencyConflict("duplicate op with different payload".into()),
            CommitError::PermissionDenied("denied".into()),
            CommitError::Vetoed { func: "review_gate".into(), reason: "needs approval".into() },
            CommitError::DepthExceeded { depth: 16, max: 16 },
            CommitError::Backend("disk full".into()),
        ] {
            let rpc = commit_error_to_rpc(err.clone());
            assert_eq!(rpc_error_to_commit(rpc), err);
        }
    }
}
