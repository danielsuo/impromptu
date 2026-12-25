//! Typed `core::rpc` contract (`store/*`) shared by `impromptu-store`, external store plugins,
//! and [`crate::rpc_backend::RpcStoreBackend`].

use crate::backend::{
    CommitError, CommitOp, CommitResult, Handle, IncomingTreeQuery, IncomingTreeResult,
    OpCompletion, OpReserveResult, OpStatusRecord, Precondition, StoreEvent, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, TaggedPageQuery, TaggedPageResult,
};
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_method_specs_validate_and_roundtrip_commit_errors() {
        let specs = methods();
        assert_eq!(specs.len(), 23);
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
