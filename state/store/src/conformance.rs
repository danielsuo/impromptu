//! Domain-free, `default = []` (zero-SQLite) multi-backend conformance harness
//! for [`StoreBackend`] and `[contracts] store = 1` implementations.
//!
//! [`StoreBackend`] and the typed `store/*` RPC catalog are the primary Store
//! contract; `MemoryBackend` and `SqliteBackend` are zero-config reference
//! implementations. Every backend plugin invokes [`run_conformance`] (or
//! [`run_conformance_with_clock`]) with an explicit [`BackendCapabilities`]
//! literal and compares its [`ConformanceSnapshot`] against a reference run via
//! [`assert_snapshot_parity`].

mod checks;

use crate::backend::{
    cas_conflict, compute_commit_request_hash, epoch_now_ms, is_valid_store_uid, sha256_hex_json,
    Caller, CommitError, CommitMeta, CommitOp, CommitResult, EventFilter, EventQuery,
    EventsPageQuery,
    Handle,
    IncomingSummarySpec,
    IncomingTreeQuery, Node, NodeOrderBy, OpCompletion, OpDedupeLimits, OpReserveResult,
    OpStatusKind, OutEdgeTargetFilter, Precondition, StoreBackend, StoreEvent, StoreEventKind,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadResult, StoreSyncMeta, TagExclusion,
    TaggedPageQuery, LEASE_NODE_TAG, MAX_NODE_PUT_INLINE_BODY_BYTES, MAX_SNAPSHOT_READS,
    OP_DEDUPE_LEASE_TTL_MS, STORE_PRINCIPAL,
};
use crate::export::{
    ExportBlobMeta, ExportEdgeCursor, ExportTableKey, ExportTagCursor, StoreExportRequest,
    StoreExportResult,
};
use crate::orm::{
    ColDef, ColSpec, ColType, Filter, FilterOp, IndexDef, OrderBy, SqlVal, TableQuery, TableSchema,
    TableSpec,
};
use crate::pubsub::{StoreSubscription, WatchFilter};
use crate::rpc::{commit_error_to_rpc, rpc_error_to_commit};
use crate::scratch::{ScratchCommitRequest, ScratchErrorKind};
use crate::store::Store;
use checks::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const ALPHA: &str = "agent:alpha";
const AUTO_NODE_PLACEHOLDER: &str = "<conf-auto-node>";
const EDGE_LINK: &str = "conf_link";
const EDGE_CHILD: &str = "conf_child";
const EDGE_REF: &str = "conf_ref";
const EDGE_ISO: &str = "conf_iso";
const SUB_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Initial epoch-ms timestamp recommended when constructing a controlled clock
/// for [`run_conformance_with_clock`].
pub const CONFORMANCE_INITIAL_CLOCK_MS: i64 = 1_700_000_000_000;

/// Versioned ORM table schema exercised by [`run_conformance`] (covers all six
/// [`ColType`] variants, nullable columns, and unique + secondary indexes).
///
/// Exported so backends with `dynamic_table_ddl: false` can pre-provision the
/// matching DDL before running the suite.
pub const CONFORMANCE_ITEMS_SCHEMA: TableSchema = TableSchema {
    name: "conf_items",
    primary_key: "id",
    columns: &[
        ColDef::new("id", ColType::Text),
        ColDef::new("code", ColType::Text),
        ColDef::new("count", ColType::Int),
        ColDef::new("ratio", ColType::Real),
        ColDef::new("active", ColType::Bool),
        ColDef::new("raw", ColType::Blob),
        ColDef::new("meta", ColType::Json),
        ColDef::nullable("note", ColType::Text),
    ],
    indexes: &[
        IndexDef::unique("idx_conf_items_code", &["code"]),
        IndexDef::new("idx_conf_items_count", &["count"]),
    ],
    versioned: true,
};

/// Unversioned integer-PK ORM [`TableSpec`] exercised by [`run_conformance`].
///
/// Exported so backends with `dynamic_table_ddl: false` can pre-provision it.
pub fn conformance_kv_spec() -> TableSpec {
    TableSpec {
        name: "conf_kv".into(),
        primary_key: "seq_id".into(),
        columns: vec![
            ColSpec::new("seq_id", ColType::Int),
            ColSpec::new("label", ColType::Text),
            ColSpec::nullable("extra", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: false,
    }
}

fn conformance_kv_v2_spec() -> TableSpec {
    let mut spec = conformance_kv_spec();
    spec.columns.push(ColSpec::nullable("facet", ColType::Text));
    spec
}

fn conformance_unprovisioned_spec() -> TableSpec {
    TableSpec {
        name: "conf_unprovisioned".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    }
}

/// Explicit capability declaration for a [`StoreBackend`] under test.
///
/// Deliberately omits `Default` and `#[non_exhaustive]` so adding a capability
/// forces compile-time triage in every backend crate. Setting any capability to
/// `false` is never a silent skip: the runner asserts the exact deterministic
/// non-support contract and zero partial mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    /// `true` for durable/stateful backends; `false` strictly for stateless
    /// sink backends (`NoopBackend`).
    pub persistent: bool,
    /// `true` when `StoreBackend::path()` returns `Some(_)`.
    pub has_path: bool,
    /// Expected return value of `StoreBackend::is_distributed()`.
    pub is_distributed: bool,
    /// Expected return value of `StoreBackend::is_remote_rpc()`.
    pub is_remote_rpc: bool,
    /// `true` when `ensure_table` / `ensure_table_spec` creates missing tables
    /// and applies additive nullable column evolution on demand.
    pub dynamic_table_ddl: bool,
    /// `true` when `commit_with_meta` (`client_op_id`) and
    /// `lookup_commit_dedupe` provide atomic caller-scoped deduplication.
    pub commit_dedupe: bool,
    /// `true` when two-phase `reserve_op` / `complete_op` / `fail_op_unknown`
    /// / `op_status` leasing is supported.
    pub op_reservation: bool,
    /// `true` when `prune_events_through` deletes events and monotonically
    /// advances `events_floor_seq`.
    pub prune_events: bool,
    /// `true` when `deleted_node_tags` retains tags for soft-deleted nodes.
    pub deleted_node_tags: bool,
    /// `true` when callers may advance `after_cursor` via
    /// `advance_after_cursor` (`false` when owned by a remote daemon or noop).
    pub advance_after_cursor: bool,
    /// `true` when `simulate_scratch` and `simulate_scratch_empty` run.
    pub simulate_scratch: bool,
    /// `true` when `file_action` (`Write`/`Read`/`Exists`/`Delete`) works.
    pub file_action: bool,
    /// `true` when `open_sibling` returns an isolated sibling backend (`false`
    /// asserts `Ok(None)`).
    pub open_sibling: bool,
    /// `true` when `drop_table` removes dynamic tables (`false` asserts
    /// `Ok(false)` with existing rows untouched).
    pub drop_table: bool,
    /// `true` when `table_revs` tracks monotonic O(1) per-table mutation
    /// revisions (`false` asserts `Ok(None)` after input validation).
    pub table_revs: bool,
    /// `true` when bounded cursor-paginated `export` (`store/export`) works.
    pub export: bool,
    /// `true` when `isolate_edge_kind` suppresses destination-handle fanout.
    pub isolate_edge_kind: bool,
    /// `true` when `subscribe_filtered` suppresses non-matching push wakeups.
    pub push_watch_filter: bool,
}

/// Normalized node record (timestamps stripped, auto-generated ID canonicalized).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedNode {
    pub id: String,
    pub tags: Vec<String>,
    pub owner: String,
    pub body: Value,
    pub version: u64,
    pub deleted: bool,
}

/// Normalized event record (timestamp stripped, auto-generated ID canonicalized).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEvent {
    pub seq: u64,
    pub kind: String,
    pub actor: String,
    pub target: String,
    pub payload: Value,
    pub client_op_id: Option<String>,
}

/// Normalized ORM row (timestamp stripped).
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedRow {
    pub columns: BTreeMap<String, SqlVal>,
    pub version: Option<u64>,
}

/// Normalized `ExportTableInfo` (timestamp stripped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedExportTable {
    pub spec: TableSpec,
    pub row_count: u64,
    pub version_sum: Option<u64>,
    pub affinity_inferred: bool,
}

/// Normalized snapshot of all `StoreBackend::export` pages.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedExport {
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub after_cursor: u64,
    pub active_nodes: u64,
    pub deleted_nodes: u64,
    pub node_tag_entries_count: u64,
    pub edges_count: u64,
    pub events_count: u64,
    pub min_event_seq: Option<u64>,
    pub max_event_seq: Option<u64>,
    pub tables: Vec<NormalizedExportTable>,
    pub nodes: Vec<NormalizedNode>,
    pub tag_entries: Vec<(String, String, String)>,
    pub edges: Vec<(String, String, String)>,
    pub events: Vec<NormalizedEvent>,
    pub item_rows: Vec<NormalizedRow>,
    pub item_keys: Vec<(SqlVal, Option<u64>)>,
    pub kv_rows: Vec<NormalizedRow>,
    pub kv_keys: Vec<(SqlVal, Option<u64>)>,
    pub blobs: Vec<ExportBlobMeta>,
}

/// Semantic outcome snapshot returned by [`run_conformance`] for direct
/// cross-backend parity comparison via [`assert_snapshot_parity`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConformanceSnapshot {
    pub caps: BackendCapabilities,
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub active_nodes: Vec<NormalizedNode>,
    pub node_orders: BTreeMap<String, Vec<String>>,
    pub tag_counts: Vec<(String, usize)>,
    pub tag_entries_feed: Vec<(String, String, String)>,
    pub edges_from_a: Vec<(String, String, String)>,
    pub tagged_page_ids: Vec<String>,
    pub tagged_page_r1_summary: (usize, Option<String>, Vec<String>),
    pub incoming_tree_ids: Vec<String>,
    pub filter_results: BTreeMap<String, Vec<String>>,
    pub item_rows: Vec<NormalizedRow>,
    pub events_before_prune: Vec<NormalizedEvent>,
    pub events_after_prune: Vec<NormalizedEvent>,
    pub table_revs: Option<BTreeMap<String, u64>>,
    pub export: Option<NormalizedExport>,
}

/// Full report returned by [`run_conformance`], including verified variant
/// coverage counts and the comparable [`ConformanceSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConformanceReport {
    pub snapshot: ConformanceSnapshot,
    pub exercised_sections: Vec<&'static str>,
}

/// Compares two [`ConformanceSnapshot`]s across every capability supported by
/// both backends, returning a descriptive error on the first divergence.
pub fn assert_snapshot_parity(
    left_label: &str,
    left: &ConformanceSnapshot,
    right_label: &str,
    right: &ConformanceSnapshot,
) -> Result<(), String> {
    let pair = format!("{left_label} vs {right_label}");
    eq(
        &left.caps.persistent,
        &right.caps.persistent,
        &format!("{pair}: persistent"),
    )?;
    if !left.caps.persistent {
        eq(
            &left.head_seq,
            &right.head_seq,
            &format!("{pair}: noop head_seq"),
        )?;
        return Ok(());
    }
    eq(
        &left.node_orders,
        &right.node_orders,
        &format!("{pair}: node_orders"),
    )?;
    eq(
        &left.tag_counts,
        &right.tag_counts,
        &format!("{pair}: tag_counts"),
    )?;
    eq(
        &left.tag_entries_feed,
        &right.tag_entries_feed,
        &format!("{pair}: tag_entries_feed"),
    )?;
    eq(
        &left.edges_from_a,
        &right.edges_from_a,
        &format!("{pair}: edges_from_a"),
    )?;
    eq(
        &left.tagged_page_ids,
        &right.tagged_page_ids,
        &format!("{pair}: tagged_page_ids"),
    )?;
    eq(
        &left.tagged_page_r1_summary,
        &right.tagged_page_r1_summary,
        &format!("{pair}: tagged_page_r1_summary"),
    )?;
    eq(
        &left.incoming_tree_ids,
        &right.incoming_tree_ids,
        &format!("{pair}: incoming_tree_ids"),
    )?;
    eq(
        &left.filter_results,
        &right.filter_results,
        &format!("{pair}: filter_results"),
    )?;
    eq(
        &left.item_rows,
        &right.item_rows,
        &format!("{pair}: item_rows"),
    )?;
    if left.caps.commit_dedupe == right.caps.commit_dedupe {
        eq(
            &left.head_seq,
            &right.head_seq,
            &format!("{pair}: head_seq"),
        )?;
        eq(
            &left.active_nodes,
            &right.active_nodes,
            &format!("{pair}: active_nodes"),
        )?;
        eq(
            &left.events_before_prune,
            &right.events_before_prune,
            &format!("{pair}: events_before_prune"),
        )?;
        if left.caps.prune_events == right.caps.prune_events {
            eq(
                &left.events_floor_seq,
                &right.events_floor_seq,
                &format!("{pair}: floor_seq"),
            )?;
            eq(
                &left.events_after_prune,
                &right.events_after_prune,
                &format!("{pair}: events_after_prune"),
            )?;
        }
    }
    if let (Some(le), Some(re)) = (&left.export, &right.export) {
        if left.caps.commit_dedupe == right.caps.commit_dedupe {
            eq(
                &le.head_seq,
                &re.head_seq,
                &format!("{pair}: export.head_seq"),
            )?;
            eq(
                &le.active_nodes,
                &re.active_nodes,
                &format!("{pair}: export.active_nodes"),
            )?;
            eq(
                &le.deleted_nodes,
                &re.deleted_nodes,
                &format!("{pair}: export.deleted_nodes"),
            )?;
            eq(
                &le.node_tag_entries_count,
                &re.node_tag_entries_count,
                &format!("{pair}: export.node_tag_entries_count"),
            )?;
            eq(
                &le.edges_count,
                &re.edges_count,
                &format!("{pair}: export.edges_count"),
            )?;
            eq(&le.nodes, &re.nodes, &format!("{pair}: export.nodes"))?;
            eq(
                &le.tag_entries,
                &re.tag_entries,
                &format!("{pair}: export.tag_entries"),
            )?;
            eq(&le.edges, &re.edges, &format!("{pair}: export.edges"))?;
            if left.caps.prune_events == right.caps.prune_events {
                eq(
                    &le.events_floor_seq,
                    &re.events_floor_seq,
                    &format!("{pair}: export.events_floor_seq"),
                )?;
                eq(
                    &le.events_count,
                    &re.events_count,
                    &format!("{pair}: export.events_count"),
                )?;
                eq(
                    &le.min_event_seq,
                    &re.min_event_seq,
                    &format!("{pair}: export.min_event_seq"),
                )?;
                eq(
                    &le.max_event_seq,
                    &re.max_event_seq,
                    &format!("{pair}: export.max_event_seq"),
                )?;
                eq(&le.events, &re.events, &format!("{pair}: export.events"))?;
            }
        }
        if left.caps.advance_after_cursor && right.caps.advance_after_cursor {
            eq(
                &le.after_cursor,
                &re.after_cursor,
                &format!("{pair}: export.after_cursor"),
            )?;
        }
        eq(
            &le.item_rows,
            &re.item_rows,
            &format!("{pair}: export.item_rows"),
        )?;
        eq(
            &le.item_keys,
            &re.item_keys,
            &format!("{pair}: export.item_keys"),
        )?;
        eq(&le.kv_keys, &re.kv_keys, &format!("{pair}: export.kv_keys"))?;
        if left.caps.dynamic_table_ddl == right.caps.dynamic_table_ddl {
            eq(&le.tables, &re.tables, &format!("{pair}: export.tables"))?;
            eq(&le.kv_rows, &re.kv_rows, &format!("{pair}: export.kv_rows"))?;
        }
        if left.caps.file_action == right.caps.file_action {
            eq(&le.blobs, &re.blobs, &format!("{pair}: export.blobs"))?;
        }
    }
    if left.caps.table_revs
        && right.caps.table_revs
        && left.caps.commit_dedupe == right.caps.commit_dedupe
        && left.caps.drop_table == right.caps.drop_table
        && left.caps.dynamic_table_ddl == right.caps.dynamic_table_ddl
    {
        eq(&left.table_revs, &right.table_revs, &format!("{pair}: table_revs"))?;
    }
    Ok(())
}

// Exhaustive variant taggers (zero wildcard arms): adding any variant to a core
// Store contract enum fails compilation until conformance covers it.
const ALL_STORE_READS: &[&str] = &[
    "Node",
    "Nodes",
    "TagCounts",
    "NodeTagEntries",
    "Edges",
    "EventsSince",
    "EventsQuery",
    "HeadSeq",
    "AfterCursor",
    "SyncMeta",
    "Snapshot",
    "TableGet",
    "TableQuery",
];
const ALL_COMMIT_OPS: &[&str] = &[
    "PutNode",
    "PatchNode",
    "DeleteNode",
    "AddTags",
    "RemoveTags",
    "PutEdge",
    "DeleteEdge",
    "EmitEvent",
    "TablePut",
    "TablePatch",
    "TableDelete",
];
const ALL_PRECONDITIONS: &[&str] = &["NodeVersion", "EdgeExists", "TableVersion"];
const ALL_COMMIT_ERRORS: &[&str] = &[
    "PreconditionFailed",
    "IdempotencyConflict",
    "PermissionDenied",
    "Vetoed",
    "DepthExceeded",
    "Validation",
    "Backend",
];
const ALL_FILTER_OPS: &[&str] = &[
    "Eq",
    "Ne",
    "Gt",
    "Gte",
    "Lt",
    "Lte",
    "In",
    "IsNull",
    "IsNotNull",
];
const ALL_SQL_VALS: &[&str] = &["Null", "Text", "Int", "Real", "Bool", "Blob", "Json"];
const ALL_COL_TYPES: &[&str] = &["Text", "Int", "Real", "Bool", "Blob", "Json"];
const ALL_NODE_ORDERS: &[&str] = &["UpdatedAtDesc", "UpdatedAtAsc", "IdAsc", "IdDesc"];
const ALL_FILE_ACTIONS: &[&str] = &["Write", "Read", "Delete", "Exists"];
const ALL_EXPORT_REQS: &[&str] = &[
    "Manifest",
    "Nodes",
    "NodeTagEntries",
    "Edges",
    "Events",
    "TableRows",
    "TableKeys",
    "Blobs",
];

fn tag_read(r: &StoreRead) -> &'static str {
    match r {
        StoreRead::Node { .. } => "Node",
        StoreRead::Nodes { .. } => "Nodes",
        StoreRead::TagCounts { .. } => "TagCounts",
        StoreRead::NodeTagEntries { .. } => "NodeTagEntries",
        StoreRead::Edges { .. } => "Edges",
        StoreRead::EventsSince { .. } => "EventsSince",
        StoreRead::EventsQuery { .. } => "EventsQuery",
        StoreRead::HeadSeq => "HeadSeq",
        StoreRead::AfterCursor => "AfterCursor",
        StoreRead::SyncMeta => "SyncMeta",
        StoreRead::Snapshot { .. } => "Snapshot",
        StoreRead::TableGet { .. } => "TableGet",
        StoreRead::TableQuery { .. } => "TableQuery",
    }
}

fn tag_op(op: &CommitOp) -> &'static str {
    match op {
        CommitOp::PutNode { .. } => "PutNode",
        CommitOp::PatchNode { .. } => "PatchNode",
        CommitOp::DeleteNode { .. } => "DeleteNode",
        CommitOp::AddTags { .. } => "AddTags",
        CommitOp::RemoveTags { .. } => "RemoveTags",
        CommitOp::PutEdge { .. } => "PutEdge",
        CommitOp::DeleteEdge { .. } => "DeleteEdge",
        CommitOp::EmitEvent { .. } => "EmitEvent",
        CommitOp::TablePut { .. } => "TablePut",
        CommitOp::TablePatch { .. } => "TablePatch",
        CommitOp::TableDelete { .. } => "TableDelete",
    }
}

fn tag_pre(p: &Precondition) -> &'static str {
    match p {
        Precondition::NodeVersion { .. } => "NodeVersion",
        Precondition::EdgeExists { .. } => "EdgeExists",
        Precondition::TableVersion { .. } => "TableVersion",
    }
}

fn tag_err(e: &CommitError) -> &'static str {
    match e {
        CommitError::PreconditionFailed(_) => "PreconditionFailed",
        CommitError::IdempotencyConflict(_) => "IdempotencyConflict",
        CommitError::PermissionDenied(_) => "PermissionDenied",
        CommitError::Vetoed { .. } => "Vetoed",
        CommitError::DepthExceeded { .. } => "DepthExceeded",
        CommitError::Validation(_) => "Validation",
        CommitError::Backend(_) => "Backend",
    }
}

fn tag_filter(f: &FilterOp) -> &'static str {
    match f {
        FilterOp::Eq(_) => "Eq",
        FilterOp::Ne(_) => "Ne",
        FilterOp::Gt(_) => "Gt",
        FilterOp::Gte(_) => "Gte",
        FilterOp::Lt(_) => "Lt",
        FilterOp::Lte(_) => "Lte",
        FilterOp::In(_) => "In",
        FilterOp::IsNull => "IsNull",
        FilterOp::IsNotNull => "IsNotNull",
    }
}

fn tag_sql_val(v: &SqlVal) -> &'static str {
    match v {
        SqlVal::Null => "Null",
        SqlVal::Text(_) => "Text",
        SqlVal::Int(_) => "Int",
        SqlVal::Real(_) => "Real",
        SqlVal::Bool(_) => "Bool",
        SqlVal::Blob(_) => "Blob",
        SqlVal::Json(_) => "Json",
    }
}

fn tag_col_type(t: ColType) -> &'static str {
    match t {
        ColType::Text => "Text",
        ColType::Int => "Int",
        ColType::Real => "Real",
        ColType::Bool => "Bool",
        ColType::Blob => "Blob",
        ColType::Json => "Json",
    }
}

fn tag_node_order(o: NodeOrderBy) -> &'static str {
    match o {
        NodeOrderBy::UpdatedAtDesc => "UpdatedAtDesc",
        NodeOrderBy::UpdatedAtAsc => "UpdatedAtAsc",
        NodeOrderBy::IdAsc => "IdAsc",
        NodeOrderBy::IdDesc => "IdDesc",
    }
}

fn tag_file_action(a: &StoreFileAction) -> &'static str {
    match a {
        StoreFileAction::Write { .. } => "Write",
        StoreFileAction::Read => "Read",
        StoreFileAction::Delete => "Delete",
        StoreFileAction::Exists => "Exists",
    }
}

fn tag_export_req(r: &StoreExportRequest) -> &'static str {
    match r {
        StoreExportRequest::Manifest { .. } => "Manifest",
        StoreExportRequest::Nodes { .. } => "Nodes",
        StoreExportRequest::NodeTagEntries { .. } => "NodeTagEntries",
        StoreExportRequest::Edges { .. } => "Edges",
        StoreExportRequest::Events { .. } => "Events",
        StoreExportRequest::TableRows { .. } => "TableRows",
        StoreExportRequest::TableKeys { .. } => "TableKeys",
        StoreExportRequest::Blobs { .. } => "Blobs",
    }
}

#[derive(Default)]
struct Coverage {
    reads: BTreeSet<&'static str>,
    ops: BTreeSet<&'static str>,
    pres: BTreeSet<&'static str>,
    errs: BTreeSet<&'static str>,
    filters: BTreeSet<&'static str>,
    sql_vals: BTreeSet<&'static str>,
    col_types: BTreeSet<&'static str>,
    node_orders: BTreeSet<&'static str>,
    file_actions: BTreeSet<&'static str>,
    export_reqs: BTreeSet<&'static str>,
}

impl Coverage {
    fn check_set(
        label: &str,
        seen: &BTreeSet<&'static str>,
        expected: &[&'static str],
    ) -> Result<(), String> {
        let missing: Vec<&str> = expected
            .iter()
            .copied()
            .filter(|k| !seen.contains(k))
            .collect();
        if !missing.is_empty() {
            return Err(format!("conformance missed {label} variants: {missing:?}"));
        }
        let extra: Vec<&str> = seen
            .iter()
            .copied()
            .filter(|k| !expected.contains(k))
            .collect();
        if !extra.is_empty() {
            return Err(format!(
                "conformance ALL_{label} missing new variants: {extra:?}"
            ));
        }
        Ok(())
    }

    fn verify_persistent(&self, caps: &BackendCapabilities) -> Result<(), String> {
        Self::check_set("StoreRead", &self.reads, ALL_STORE_READS)?;
        Self::check_set("CommitOp", &self.ops, ALL_COMMIT_OPS)?;
        Self::check_set("Precondition", &self.pres, ALL_PRECONDITIONS)?;
        Self::check_set("CommitError", &self.errs, ALL_COMMIT_ERRORS)?;
        Self::check_set("FilterOp", &self.filters, ALL_FILTER_OPS)?;
        Self::check_set("SqlVal", &self.sql_vals, ALL_SQL_VALS)?;
        Self::check_set("ColType", &self.col_types, ALL_COL_TYPES)?;
        Self::check_set("NodeOrderBy", &self.node_orders, ALL_NODE_ORDERS)?;
        Self::check_set("StoreFileAction", &self.file_actions, ALL_FILE_ACTIONS)?;
        if caps.export {
            Self::check_set("StoreExportRequest", &self.export_reqs, ALL_EXPORT_REQS)?;
        }
        Ok(())
    }
}

fn ensure(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond {
        Ok(())
    } else {
        Err(msg.into())
    }
}

fn eq<T: PartialEq + Debug>(got: &T, want: &T, ctx: &str) -> Result<(), String> {
    if got == want {
        Ok(())
    } else {
        Err(format!("{ctx}: got {got:?}, want {want:?}"))
    }
}

fn put_node(id: Option<&str>, tags: &[&str], owner: &str, body: Value) -> CommitOp {
    CommitOp::PutNode {
        id: id.map(str::to_string),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: owner.to_string(),
        body,
    }
}

fn put_edge(actor: &str, src: &str, dst: Handle, edge_kind: &str) -> CommitOp {
    CommitOp::PutEdge {
        actor: actor.to_string(),
        src: src.to_string(),
        dst,
        kind: Some(edge_kind.to_string()),
    }
}

fn del_edge(actor: &str, src: &str, dst: Handle, edge_kind: &str) -> CommitOp {
    CommitOp::DeleteEdge {
        actor: actor.to_string(),
        src: src.to_string(),
        dst,
        kind: Some(edge_kind.to_string()),
    }
}

struct Runner<'a> {
    backend: Arc<dyn StoreBackend>,
    caps: BackendCapabilities,
    clock: Option<&'a AtomicI64>,
    cov: Coverage,
    auto_id: String,
    sections: Vec<&'static str>,
}

impl<'a> Runner<'a> {
    fn tick(&self) {
        if let Some(c) = self.clock {
            c.fetch_add(1_000, Ordering::SeqCst);
            return;
        }
        let start = epoch_now_ms();
        let deadline = Instant::now() + Duration::from_millis(100);
        while epoch_now_ms() <= start + 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn record_commit_inputs(&mut self, pre: &[Precondition], ops: &[CommitOp]) {
        for p in pre {
            self.cov.pres.insert(tag_pre(p));
        }
        for op in ops {
            self.cov.ops.insert(tag_op(op));
            match op {
                CommitOp::TablePut { pk, values, .. } => {
                    self.cov.sql_vals.insert(tag_sql_val(pk));
                    for v in values.values() {
                        self.cov.sql_vals.insert(tag_sql_val(v));
                    }
                }
                CommitOp::TablePatch { pk, fields, .. } => {
                    self.cov.sql_vals.insert(tag_sql_val(pk));
                    for v in fields.values() {
                        self.cov.sql_vals.insert(tag_sql_val(v));
                    }
                }
                _ => {}
            }
        }
    }

    fn commit(
        &mut self,
        pre: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.record_commit_inputs(pre, ops);
        let res = self.backend.commit(pre, ops);
        if let Err(ref e) = res {
            self.cov.errs.insert(tag_err(e));
        }
        res
    }

    fn commit_as(
        &mut self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.record_commit_inputs(pre, ops);
        let res = self.backend.commit_as_caller(caller, pre, ops, &[]);
        if let Err(ref e) = res {
            self.cov.errs.insert(tag_err(e));
        }
        res
    }

    fn commit_meta(
        &mut self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.record_commit_inputs(pre, ops);
        let res = self.backend.commit_with_meta(caller, pre, ops, meta);
        if let Err(ref e) = res {
            self.cov.errs.insert(tag_err(e));
        }
        res
    }

    fn read(&mut self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.cov.reads.insert(tag_read(&req));
        match &req {
            StoreRead::Nodes {
                order_by: Some(ord),
                ..
            } => {
                self.cov.node_orders.insert(tag_node_order(*ord));
            }
            StoreRead::TableQuery { query, .. } => {
                for f in &query.filters {
                    self.cov.filters.insert(tag_filter(&f.op));
                }
            }
            StoreRead::Snapshot { reads } => {
                for sub in reads {
                    self.cov.reads.insert(tag_read(sub));
                }
            }
            _ => {}
        }
        self.backend.read(req)
    }

    fn file_action(
        &mut self,
        path: &str,
        action: StoreFileAction,
    ) -> Result<StoreFileResult, String> {
        self.cov.file_actions.insert(tag_file_action(&action));
        self.backend.file_action(path, action)
    }

    fn export(&mut self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        self.cov.export_reqs.insert(tag_export_req(&req));
        self.backend.export(req)
    }

    fn head_seq(&mut self) -> Result<u64, String> {
        match self.read(StoreRead::HeadSeq)? {
            StoreReadResult::HeadSeq(s) => Ok(s),
            other => Err(format!("expected HeadSeq, got {other:?}")),
        }
    }

    fn sync_meta(&mut self) -> Result<StoreSyncMeta, String> {
        match self.read(StoreRead::SyncMeta)? {
            StoreReadResult::SyncMeta(m) => Ok(m),
            other => Err(format!("expected SyncMeta, got {other:?}")),
        }
    }

    fn get_node(&mut self, id: &str) -> Result<Option<Node>, String> {
        match self.read(StoreRead::Node { id: id.to_string() })? {
            StoreReadResult::Node(n) => Ok(n),
            other => Err(format!("expected Node, got {other:?}")),
        }
    }

    fn all_events(&mut self) -> Result<Vec<StoreEvent>, String> {
        let mut out = Vec::new();
        let mut cursor = 0u64;
        loop {
            let page = match self.read(StoreRead::EventsSince {
                since_seq: cursor,
                limit: Some(50),
            })? {
                StoreReadResult::Events(v) => v,
                other => return Err(format!("expected Events, got {other:?}")),
            };
            if page.is_empty() {
                break;
            }
            cursor = page.last().map_or(cursor, |e| e.seq);
            let done = page.len() < 50;
            out.extend(page);
            if done {
                break;
            }
        }
        Ok(out)
    }

    fn norm_id(&self, s: &str) -> String {
        if !self.auto_id.is_empty() && s == self.auto_id {
            AUTO_NODE_PLACEHOLDER.to_string()
        } else {
            s.to_string()
        }
    }

    fn norm_node(&self, n: &Node) -> NormalizedNode {
        NormalizedNode {
            id: self.norm_id(&n.id),
            tags: n.tags.clone(),
            owner: n.owner.clone(),
            body: n.body.clone(),
            version: n.version,
            deleted: n.deleted,
        }
    }

    fn norm_event(&self, ev: &StoreEvent) -> NormalizedEvent {
        let mut payload = ev.payload.clone();
        if let Some(obj) = payload.as_object_mut() {
            if let Some(Value::String(id)) = obj.get("id") {
                let mapped = self.norm_id(id);
                obj.insert("id".into(), Value::String(mapped));
            }
        }
        NormalizedEvent {
            seq: ev.seq,
            kind: ev.kind.clone(),
            actor: ev.actor.clone(),
            target: self.norm_id(&ev.target),
            payload,
            client_op_id: ev.client_op_id.clone(),
        }
    }
}

fn wait_for_seq(
    sub: &mut StoreSubscription,
    after_seq: u64,
    target_seq: u64,
    label: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + SUB_WAIT_TIMEOUT;
    loop {
        while let Some(note) = sub.try_recv() {
            if note.head_seq > after_seq && note.head_seq >= target_seq {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for subscription '{label}' to reach seq {target_seq}"
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn drain_in_range(sub: &mut StoreSubscription, after_seq: u64, through_seq: u64) -> Vec<u64> {
    let mut hits = Vec::new();
    while let Some(note) = sub.try_recv() {
        if note.head_seq > after_seq && note.head_seq <= through_seq {
            hits.push(note.head_seq);
        }
    }
    hits
}

/// Runs the full [`StoreBackend`] conformance suite against a fresh, empty
/// backend using wall-clock timestamp spacing.
pub fn run_conformance(
    backend: Arc<dyn StoreBackend>,
    caps: BackendCapabilities,
) -> Result<ConformanceReport, String> {
    run_conformance_with_clock(backend, caps, None)
}

/// Runs the full [`StoreBackend`] conformance suite against a fresh, empty
/// backend, optionally advancing `clock` deterministically between timestamped
/// writes (recommended for fast, zero-sleep tests).
pub fn run_conformance_with_clock(
    backend: Arc<dyn StoreBackend>,
    caps: BackendCapabilities,
    clock: Option<&AtomicI64>,
) -> Result<ConformanceReport, String> {
    crate::scratch::ensure_scratch_simulator_registered();
    let mut r = Runner {
        backend,
        caps,
        clock,
        cov: Coverage::default(),
        auto_id: String::new(),
        sections: Vec::new(),
    };
    check_metadata_and_error_codec(&mut r)?;
    if !caps.persistent {
        return run_noop_suite(&mut r);
    }

    let (node_orders, tag_counts, late_node_ts) = check_nodes_tags_and_cas(&mut r)?;
    let edges_from_a = check_edges_events_and_snapshot(&mut r)?;
    let (tag_entries_feed, tagged_page_ids, tagged_page_r1_summary, incoming_tree_ids) =
        check_pages_and_trees(&mut r)?;
    let (filter_results, item_rows, late_row_ts) = check_orm_tables(&mut r)?;
    let head_after_orm = r.head_seq()?;
    check_dedupe_and_op_leases(&mut r)?;
    check_pubsub_and_isolation(&mut r)?;
    check_after_cursor(&mut r)?;
    check_scratch(&mut r)?;
    let expected_blobs = check_file_action(&mut r)?;
    check_open_sibling(&mut r)?;

    let raw_before_prune = r.all_events()?;
    let events_before_prune = raw_before_prune.iter().map(|e| r.norm_event(e)).collect();
    check_prune_events(&mut r, &raw_before_prune)?;
    let raw_after_prune = r.all_events()?;
    let events_after_prune = raw_after_prune.iter().map(|e| r.norm_event(e)).collect();

    let export = check_export(&mut r, late_node_ts, late_row_ts, &expected_blobs)?;
    let mut table_revs = check_table_revs(&mut r, head_after_orm)?;
    check_drop_table(&mut r, &mut table_revs)?;
    let active_nodes = check_active_nodes_page_and_shutdown(&mut r)?;

    let final_meta = r.sync_meta()?;
    check_owner_only_delete_post_snapshot(&mut r)?;
    check_after_cursor_fenced_lifecycle(&mut r)?;
    r.cov.verify_persistent(&caps)?;

    Ok(ConformanceReport {
        snapshot: ConformanceSnapshot {
            caps,
            head_seq: final_meta.head_seq,
            events_floor_seq: final_meta.events_floor_seq,
            active_nodes,
            node_orders,
            tag_counts,
            tag_entries_feed,
            edges_from_a,
            tagged_page_ids,
            tagged_page_r1_summary,
            incoming_tree_ids,
            filter_results,
            item_rows,
            events_before_prune,
            events_after_prune,
            table_revs,
            export,
        },
        exercised_sections: r.sections,
    })
}

/// Verifies [`OpDedupeLimits`] (`max_rows` and `ttl_ms`) pruning parity on
/// backends exposing configurable dedupe retention bounds.
pub fn run_op_dedupe_limits_conformance(
    backend: &dyn StoreBackend,
    clock: &AtomicI64,
    set_limits: impl Fn(OpDedupeLimits),
    dedupe_len: impl Fn() -> Result<usize, String>,
) -> Result<(), String> {
    set_limits(OpDedupeLimits {
        ttl_ms: 5_000,
        max_rows: 2,
    });
    let h = sha256_hex_json(&json!({"k": 1}));
    for i in 1..=3 {
        clock.fetch_add(100, Ordering::SeqCst);
        let res = backend.reserve_op(ALICE, &format!("lim-op-{i}"), "boot-1", &h)?;
        eq(&res, &OpReserveResult::Reserved, "dedupe limit reserve")?;
    }
    eq(&dedupe_len()?, &2, "op_dedupe max_rows cap")?;
    ensure(
        backend.op_status(ALICE, "lim-op-1", "boot-1")?.is_none(),
        "oldest op_dedupe row evicted under max_rows",
    )?;
    ensure(
        backend.op_status(ALICE, "lim-op-3", "boot-1")?.is_some(),
        "newest op_dedupe row retained under max_rows",
    )?;

    set_limits(OpDedupeLimits {
        ttl_ms: 5_000,
        max_rows: 10,
    });
    clock.fetch_add(10_000, Ordering::SeqCst);
    let res = backend.reserve_op(ALICE, "lim-op-4", "boot-1", &h)?;
    eq(&res, &OpReserveResult::Reserved, "dedupe ttl reserve")?;
    eq(
        &dedupe_len()?,
        &1,
        "expired op_dedupe rows pruned by ttl_ms",
    )?;
    ensure(
        backend.op_status(ALICE, "lim-op-4", "boot-1")?.is_some(),
        "fresh op_dedupe row retained after ttl prune",
    )?;
    Ok(())
}

fn check_metadata_and_error_codec(r: &mut Runner<'_>) -> Result<(), String> {
    eq(
        &r.backend.path().is_some(),
        &r.caps.has_path,
        "path() vs has_path",
    )?;
    eq(
        &r.backend.is_distributed(),
        &r.caps.is_distributed,
        "is_distributed()",
    )?;
    eq(
        &r.backend.is_remote_rpc(),
        &r.caps.is_remote_rpc,
        "is_remote_rpc()",
    )?;
    eq(
        &r.backend.is_scope_bound(),
        &false,
        "is_scope_bound() without a ScopeToken",
    )?;
    let t0 = r.backend.now_ms();
    ensure(t0 > 0, format!("now_ms() must be positive, got {t0}"))?;
    r.tick();
    let t1 = r.backend.now_ms();
    ensure(t1 >= t0, format!("now_ms() regressed: {t1} < {t0}"))?;

    let meta = r.sync_meta()?;
    ensure(
        is_valid_store_uid(&meta.store_uid),
        format!("invalid store_uid '{}'", meta.store_uid),
    )?;
    ensure(meta.schema_version >= 1, "schema_version must be >= 1")?;
    eq(&meta.head_seq, &0, "fresh head_seq")?;
    eq(&meta.events_floor_seq, &0, "fresh events_floor_seq")?;
    eq(&r.head_seq()?, &0, "fresh HeadSeq read")?;
    eq(&r.backend.after_cursor()?, &0, "fresh after_cursor()")?;

    // Every CommitError variant must round-trip losslessly over store/* RPC.
    for err in [
        CommitError::PreconditionFailed("cas mismatch".into()),
        CommitError::IdempotencyConflict("hash mismatch".into()),
        CommitError::PermissionDenied("permission denied: sample".into()),
        CommitError::Vetoed {
            func: "gate".into(),
            reason: "blocked".into(),
        },
        CommitError::DepthExceeded { depth: 4, max: 4 },
        CommitError::Validation("bad input".into()),
        CommitError::Backend("constraint failed".into()),
    ] {
        r.cov.errs.insert(tag_err(&err));
        ensure(!err.to_string().is_empty(), "CommitError Display non-empty")?;
        let rt = rpc_error_to_commit(commit_error_to_rpc(err.clone()));
        eq(&rt, &err, "CommitError RPC round-trip")?;
    }
    r.sections.push("metadata_and_error_codec");
    Ok(())
}

fn run_noop_suite(r: &mut Runner<'_>) -> Result<ConformanceReport, String> {
    r.backend.ensure_table(&CONFORMANCE_ITEMS_SCHEMA)?;
    let kv = conformance_kv_spec();
    r.backend.ensure_table_spec(&kv)?;
    eq(
        &r.backend.try_read_table(
            &CONFORMANCE_ITEMS_SCHEMA,
            StoreRead::TableGet {
                table: "conf_items".into(),
                pk: SqlVal::Text("x".into()),
            },
        )?,
        &None,
        "noop try_read_table",
    )?;
    eq(
        &r.backend.try_read_table_spec(
            &kv,
            StoreRead::TableQuery {
                table: "conf_kv".into(),
                query: TableQuery::new(),
            },
        )?,
        &None,
        "noop try_read_table_spec",
    )?;
    ensure(
        r.backend
            .try_read_table_spec(
                &kv,
                StoreRead::TableGet {
                    table: "other".into(),
                    pk: SqlVal::Int(1),
                },
            )
            .is_err(),
        "noop try_read_table_spec rejects table mismatch",
    )?;
    ensure(
        matches!(
            r.commit(&[], &[put_node(Some(""), &[], ALICE, json!({}))]),
            Err(CommitError::Validation(_))
        ),
        "noop commit validates inputs",
    )?;
    let res = r.commit(
        &[],
        &[put_node(Some("conf-a"), &["item"], ALICE, json!({"v": 1}))],
    )?;
    eq(&res.head_seq, &0, "noop commit head_seq")?;
    ensure(res.events.is_empty(), "noop commit emits zero events")?;
    let res2 = r.commit_as(
        ALICE,
        &[],
        &[put_node(Some("conf-b"), &[], ALICE, json!({}))],
    )?;
    eq(&res2.head_seq, &0, "noop commit_as_caller head_seq")?;
    eq(&r.get_node("conf-a")?, &None, "noop discards node")?;
    eq(
        &r.backend.active_nodes_page(None, 10)?,
        &Vec::new(),
        "noop active_nodes_page",
    )?;
    let tp = r.backend.query_tagged_page(&TaggedPageQuery {
        tag: "item".into(),
        ..Default::default()
    })?;
    ensure(
        tp.items.is_empty() && tp.exhausted,
        "noop query_tagged_page empty",
    )?;
    let it = r.backend.query_incoming_tree(&IncomingTreeQuery {
        root_id: "conf-a".into(),
        edge_kinds: vec![EDGE_CHILD.into()],
        ..Default::default()
    })?;
    ensure(
        it.items.is_empty() && !it.has_more,
        "noop query_incoming_tree empty",
    )?;
    let ep = r.backend.query_events_page(&EventsPageQuery {
        limit: Some(0),
        ..Default::default()
    })?;
    ensure(
        ep.events.is_empty() && ep.next_seq.is_none() && !ep.has_more,
        "noop query_events_page empty",
    )?;
    ensure(
        r.backend
            .query_events_page(&EventsPageQuery {
                any_of: vec![EventFilter::default(); crate::backend::MAX_EVENT_QUERY_CLAUSES + 1],
                ..Default::default()
            })
            .is_err(),
        "noop query_events_page validates any_of",
    )?;

    let mut s1 = r.backend.subscribe(&[Handle::Node("conf-a".into())]);
    let mut s2 = r.backend.subscribe_all();
    let mut s3 = r.backend.subscribe_filtered(None, &WatchFilter::default());
    ensure(
        s1.try_recv().is_none() && s2.try_recv().is_none() && s3.try_recv().is_none(),
        "noop subscriptions stay quiet",
    )?;
    r.backend.isolate_edge_kind(EDGE_ISO);
    eq(
        &r.backend.isolated_edge_kinds(),
        &Vec::<String>::new(),
        "noop isolated_edge_kinds",
    )?;
    eq(
        &r.backend.deleted_node_tags("conf-a"),
        &None,
        "noop deleted_node_tags",
    )?;

    check_dedupe_and_op_leases(r)?;
    check_after_cursor(r)?;
    check_scratch(r)?;
    let _ = check_file_action(r)?;
    check_open_sibling(r)?;
    check_prune_events(r, &[])?;
    let _ = check_export(r, 0, 0, &[])?;
    let table_revs = check_table_revs(r, 0)?;
    ensure(
        r.backend.drop_table("nodes").is_err(),
        "noop drop_table rejects builtin",
    )?;
    eq(
        &r.backend.drop_table("conf_kv")?,
        &false,
        "noop drop_table returns Ok(false)",
    )?;
    ensure(
        r.backend.mutable_tag_prefixes().iter().any(|p| p == "status:"),
        "noop mutable_tag_prefixes includes status:",
    )?;
    ensure(
        r.backend.explicit_caller().is_none(),
        "noop explicit_caller is None",
    )?;
    r.backend.cancel_reconnect();
    eq(&r.head_seq()?, &0, "noop head_seq after cancel_reconnect")?;
    r.sections.push("noop_sink");

    Ok(ConformanceReport {
        snapshot: ConformanceSnapshot {
            caps: r.caps,
            head_seq: 0,
            events_floor_seq: 0,
            active_nodes: Vec::new(),
            node_orders: BTreeMap::new(),
            tag_counts: Vec::new(),
            tag_entries_feed: Vec::new(),
            edges_from_a: Vec::new(),
            tagged_page_ids: Vec::new(),
            tagged_page_r1_summary: (0, None, Vec::new()),
            incoming_tree_ids: Vec::new(),
            filter_results: BTreeMap::new(),
            item_rows: Vec::new(),
            events_before_prune: Vec::new(),
            events_after_prune: Vec::new(),
            table_revs,
            export: None,
        },
        exercised_sections: r.sections.clone(),
    })
}

type NodesTagsOut = (BTreeMap<String, Vec<String>>, Vec<(String, usize)>, i64);

fn check_nodes_tags_and_cas(r: &mut Runner<'_>) -> Result<NodesTagsOut, String> {
    // Create conf-a and conf-b at the same timestamp to test ID tie-breaking.
    let c1 = r.commit(
        &[
            Precondition::NodeVersion {
                id: "conf-a".into(),
                expected: 0,
            },
            Precondition::NodeVersion {
                id: "conf-b".into(),
                expected: 0,
            },
        ],
        &[
            put_node(
                Some("conf-a"),
                &["Item", "grp:one", "item", "flag:drop"],
                ALICE,
                json!({"title": "Alpha", "keep": 1, "gone": "x", "nested": {"a": 1, "b": 2}}),
            ),
            put_node(
                Some("conf-b"),
                &["item", "grp:two"],
                ALICE,
                json!({"title": "Beta", "n": 2}),
            ),
        ],
    )?;
    eq(&c1.nodes.len(), &2, "c1 nodes len")?;
    eq(&c1.events.len(), &2, "c1 events len")?;
    eq(
        &c1.nodes[0].tags,
        &vec![
            "flag:drop".to_string(),
            "grp:one".to_string(),
            "item".to_string(),
        ],
        "normalized sorted deduped tags",
    )?;
    eq(
        &c1.events[0].kind.as_str(),
        &StoreEventKind::NodePut.as_str(),
        "c1 event kind",
    )?;
    ensure(
        c1.events[0].payload.get("body").is_some(),
        "small node.put inlines body",
    )?;

    // CAS failure & atomic rollback (no partial conf-ghost write), including padded IDs.
    let head_before = r.head_seq()?;
    let conf_a_before = r.get_node("conf-a")?;
    let want_cas = CommitError::PreconditionFailed(cas_conflict("node", "conf-a", 0, 1));
    for raw_id in ["conf-a", " conf-a ", "\tconf-a\n"] {
        let cas_err = r.commit(
            &[Precondition::NodeVersion { id: raw_id.into(), expected: 0 }],
            &[
                put_node(Some("conf-ghost"), &["item"], ALICE, json!({})),
                put_node(Some("conf-a"), &["item"], ALICE, json!({})),
            ],
        );
        eq(
            &cas_err.as_ref().err(),
            &Some(&want_cas),
            &format!("stale NodeVersion {raw_id:?} (got {cas_err:?})"),
        )?;
        eq(&r.head_seq()?, &head_before, "head_seq unchanged after CAS failure")?;
        eq(&r.get_node("conf-ghost")?, &None, "conf-ghost rolled back")?;
        eq(&r.get_node("conf-a")?, &conf_a_before, "conf-a unchanged after CAS failure")?;
    }
    for (live_id, absent_id) in [(" conf-a ", " conf-ghost "), ("\tconf-a\n", "\tconf-ghost\n")] {
        let ok = r.commit_as(
            ALICE,
            &[
                Precondition::NodeVersion { id: live_id.into(), expected: 1 },
                Precondition::NodeVersion { id: absent_id.into(), expected: 0 },
            ],
            &[],
        )?;
        ensure(ok.events.is_empty(), "padded NodeVersion probe emits zero events")?;
        eq(&ok.head_seq, &head_before, "padded NodeVersion probe keeps head_seq")?;
    }
    for bad_id in ["   ", "a b"] {
        let bad_pre = r.commit_as(
            ALICE,
            &[Precondition::NodeVersion { id: bad_id.into(), expected: 0 }],
            &[put_node(Some("conf-ghost"), &["item"], ALICE, json!({}))],
        );
        ensure(
            matches!(bad_pre, Err(CommitError::Validation(_))),
            format!("NodeVersion id {bad_id:?} -> Validation, got {bad_pre:?}"),
        )?;
    }
    eq(&r.head_seq()?, &head_before, "head_seq unchanged after invalid NodeVersion")?;
    eq(&r.get_node("conf-ghost")?, &None, "conf-ghost absent after invalid NodeVersion")?;

    // Validation failure & PermissionDenied via Store ProtectedWrites.
    let val_err = r.commit(&[], &[put_node(Some(""), &[], ALICE, json!({}))]);
    ensure(
        matches!(val_err, Err(CommitError::Validation(_))),
        "empty id -> Validation",
    )?;
    let hooked = Store::from_backend(Arc::clone(&r.backend));
    let perm_err = hooked.commit_as(
        &Caller::new(ALPHA),
        &[],
        &[put_node(
            Some("state:store:conf_denied"),
            &["state"],
            ALPHA,
            json!({"k": 1}),
        )],
    );
    ensure(
        matches!(perm_err, Err(CommitError::PermissionDenied(_))),
        format!("expected PermissionDenied on state:store:*, got {perm_err:?}"),
    )?;
    eq(
        &r.head_seq()?,
        &head_before,
        "head_seq unchanged after PermissionDenied",
    )?;

    // RFC 7396 PatchNode: missing without expected:0 fails; with expected:0 creates.
    let miss_patch = r.commit_as(
        ALPHA,
        &[],
        &[CommitOp::PatchNode {
            id: "conf-patch".into(),
            patch: json!({"k": 1}),
            actor: ALPHA.into(),
        }],
    );
    ensure(
        matches!(miss_patch, Err(CommitError::PreconditionFailed(_))),
        "PatchNode missing without expected:0 -> PreconditionFailed",
    )?;
    r.tick();
    let cp = r.commit_as(
        ALPHA,
        &[
            Precondition::NodeVersion {
                id: "conf-a".into(),
                expected: 1,
            },
            Precondition::NodeVersion {
                id: "conf-patch".into(),
                expected: 0,
            },
        ],
        &[
            CommitOp::PatchNode {
                id: "conf-a".into(),
                patch: json!({"gone": null, "nested": {"b": null, "c": 3}, "added": true}),
                actor: ALPHA.into(),
            },
            CommitOp::PatchNode {
                id: "conf-patch".into(),
                patch: json!({"created": true, "drop_me": null}),
                actor: ALPHA.into(),
            },
        ],
    )?;
    eq(
        &cp.nodes[0].owner.as_str(),
        &ALICE,
        "PatchNode preserves owner",
    )?;
    eq(&cp.nodes[0].version, &2, "PatchNode increments version")?;
    eq(
        &cp.nodes[0].body,
        &json!({"title": "Alpha", "keep": 1, "nested": {"a": 1, "c": 3}, "added": true}),
        "PatchNode RFC 7396 merge",
    )?;
    eq(
        &cp.nodes[1].body,
        &json!({"created": true}),
        "PatchNode create-if-absent",
    )?;
    eq(
        &cp.nodes[1].owner.as_str(),
        &ALPHA,
        "PatchNode create-if-absent owner",
    )?;

    // AddTags / RemoveTags + no-op idempotency (ALICE removes her own
    // human-sourced tag so ProtectedWrites-hooked RPC servers accept it).
    r.tick();
    let ct_add = r.commit_as(
        ALPHA,
        &[Precondition::NodeVersion {
            id: "conf-a".into(),
            expected: 2,
        }],
        &[CommitOp::AddTags {
            id: "conf-a".into(),
            tags: vec!["flag:extra".into(), "item".into()],
            actor: ALPHA.into(),
        }],
    )?;
    let ct_rem = r.commit_as(
        ALICE,
        &[Precondition::NodeVersion {
            id: "conf-a".into(),
            expected: 3,
        }],
        &[CommitOp::RemoveTags {
            id: "conf-a".into(),
            tags: vec!["flag:drop".into(), "absent".into()],
            actor: ALICE.into(),
        }],
    )?;
    eq(&ct_add.events.len(), &1, "AddTags emits 1 event")?;
    eq(
        &ct_add.events[0].kind.as_str(),
        &StoreEventKind::NodeTagsAdded.as_str(),
        "tags_added kind",
    )?;
    eq(
        &ct_add.events[0].payload["delta"],
        &json!(["flag:extra"]),
        "tags_added delta",
    )?;
    eq(&ct_rem.events.len(), &1, "RemoveTags emits 1 event")?;
    eq(
        &ct_rem.events[0].kind.as_str(),
        &StoreEventKind::NodeTagsRemoved.as_str(),
        "tags_removed kind",
    )?;
    eq(
        &ct_rem.events[0].payload["delta"],
        &json!(["flag:drop"]),
        "tags_removed delta",
    )?;
    let noop_tags = r.commit_as(
        ALPHA,
        &[],
        &[
            CommitOp::AddTags {
                id: "conf-a".into(),
                tags: vec!["item".into()],
                actor: ALPHA.into(),
            },
            CommitOp::RemoveTags {
                id: "conf-a".into(),
                tags: vec!["absent".into()],
                actor: ALPHA.into(),
            },
        ],
    )?;
    ensure(
        noop_tags.events.is_empty(),
        "no-op AddTags/RemoveTags emit zero events",
    )?;
    eq(
        &noop_tags.nodes[0].version,
        &4,
        "no-op AddTags preserves version",
    )?;

    // Create conf-c (owner ALPHA), conf-del, conf-untagged, oversized conf-big, and auto-id node.
    r.tick();
    let big_text = "z".repeat(MAX_NODE_PUT_INLINE_BODY_BYTES + 64);
    let cm = r.commit_as(
        ALPHA,
        &[
            Precondition::NodeVersion { id: " conf-c ".into(), expected: 0 },
            Precondition::NodeVersion { id: "\tconf-del\n".into(), expected: 0 },
        ],
        &[
            put_node(
                Some("conf-c"),
                &["item", "grp:one", "grp:three"],
                ALPHA,
                json!({"n": 3}),
            ),
            put_node(
                Some("conf-del"),
                &["item", "grp:two", "watch:hit"],
                ALPHA,
                json!({"d": 1}),
            ),
            put_node(Some("conf-untagged"), &[], ALPHA, json!({"plain": true})),
            put_node(
                Some("conf-big"),
                &["bulk"],
                ALPHA,
                json!({"blob": big_text}),
            ),
            put_node(None, &["ephem"], ALPHA, json!({"auto": true})),
        ],
    )?;
    let late_node_ts = cm.nodes[0].updated_at;
    eq(
        &cm.events[3].payload["body_omitted"],
        &json!(true),
        "large node.put sets body_omitted",
    )?;
    ensure(
        cm.events[3].payload.get("body").is_none(),
        "large node.put omits body",
    )?;
    r.auto_id = cm.nodes[4].id.clone();
    ensure(!r.auto_id.is_empty(), "auto-generated node id non-empty")?;

    // Soft-delete conf-del and verify inline tags + deleted_node_tags capability.
    r.tick();
    let cd = r.commit_as(
        ALPHA,
        &[Precondition::NodeVersion {
            id: "conf-del".into(),
            expected: 1,
        }],
        &[CommitOp::DeleteNode {
            id: "conf-del".into(),
            actor: ALPHA.into(),
        }],
    )?;
    eq(&cd.events.len(), &1, "DeleteNode emits 1 event")?;
    eq(
        &cd.events[0].kind.as_str(),
        &StoreEventKind::NodeDeleted.as_str(),
        "node.deleted kind",
    )?;
    eq(
        &cd.events[0].payload["tags"],
        &json!(["grp:two", "item", "watch:hit"]),
        "node.deleted inline tags",
    )?;
    eq(
        &cd.events[0].payload["owner"],
        &json!(ALPHA),
        "node.deleted preserves pre-delete owner when actor differs",
    )?;
    eq(
        &cd.events[0].payload["visibility"],
        &json!([]),
        "node.deleted stamps empty visibility list on unrestricted node",
    )?;
    ensure(
        cd.events[0].payload.get("channel").is_none(),
        "node.deleted omits channel when absent",
    )?;
    check_deleted_node_visibility(r, &cd.events[0])?;
    let cd_again = r.commit_as(
        ALPHA,
        &[],
        &[CommitOp::DeleteNode {
            id: "conf-del".into(),
            actor: ALPHA.into(),
        }],
    )?;
    ensure(
        cd_again.events.is_empty(),
        "re-deleting deleted node is a no-op",
    )?;
    eq(
        &r.get_node("conf-del")?,
        &None,
        "deleted node hidden from Node read",
    )?;
    eq(
        &r.backend.deleted_node_tags("conf-a"),
        &None,
        "active node deleted_node_tags is None",
    )?;
    eq(
        &r.backend.deleted_node_tags("conf-none"),
        &None,
        "missing node deleted_node_tags is None",
    )?;
    if r.caps.deleted_node_tags {
        eq(
            &r.backend.deleted_node_tags("conf-del"),
            &Some(vec!["grp:two".into(), "item".into(), "watch:hit".into()]),
            "deleted_node_tags retains sorted pre-delete tags",
        )?;
    } else {
        eq(
            &r.backend.deleted_node_tags("conf-del"),
            &None,
            "deleted_node_tags=false must return None",
        )?;
    }

    // StoreRead::Nodes across all NodeOrderBy variants + filter combinations.
    let mut node_orders = BTreeMap::new();
    for (ord, want) in [
        (
            NodeOrderBy::UpdatedAtDesc,
            vec!["conf-c", "conf-a", "conf-b"],
        ),
        (
            NodeOrderBy::UpdatedAtAsc,
            vec!["conf-b", "conf-a", "conf-c"],
        ),
        (NodeOrderBy::IdAsc, vec!["conf-a", "conf-b", "conf-c"]),
        (NodeOrderBy::IdDesc, vec!["conf-c", "conf-b", "conf-a"]),
    ] {
        let ids = query_node_ids(
            r,
            StoreRead::Nodes {
                owner: None,
                tags: vec!["item".into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: Some(ord),
                limit: Some(10),
            },
        )?;
        let want_s: Vec<String> = want.into_iter().map(str::to_string).collect();
        eq(&ids, &want_s, &format!("Nodes order_by {ord:?}"))?;
        node_orders.insert(tag_node_order(ord).to_string(), ids);
    }
    let filtered = query_node_ids(
        r,
        StoreRead::Nodes {
            owner: Some(ALICE.into()),
            tags: vec!["item".into()],
            any_tags: vec!["grp:one".into(), "grp:two".into()],
            exclude_tags: vec!["flag:extra".into()],
            order_by: Some(NodeOrderBy::IdAsc),
            limit: Some(1),
        },
    )?;
    eq(
        &filtered,
        &vec!["conf-b".to_string()],
        "Nodes owner/tags/any/exclude/limit",
    )?;

    // TagCounts (full and prefixed).
    let grp_counts = match r.read(StoreRead::TagCounts {
        prefix: Some("GRP:".into()),
    })? {
        StoreReadResult::TagCounts(v) => {
            v.into_iter().map(|t| (t.tag, t.count)).collect::<Vec<_>>()
        }
        other => return Err(format!("expected TagCounts, got {other:?}")),
    };
    eq(
        &grp_counts,
        &vec![
            ("grp:one".into(), 2),
            ("grp:three".into(), 1),
            ("grp:two".into(), 1),
        ],
        "TagCounts prefix + ordering",
    )?;
    let all_counts = match r.read(StoreRead::TagCounts { prefix: None })? {
        StoreReadResult::TagCounts(v) => {
            v.into_iter().map(|t| (t.tag, t.count)).collect::<Vec<_>>()
        }
        other => return Err(format!("expected TagCounts, got {other:?}")),
    };

    // NodeTagEntries uppercase match and non-canonical tag returning empty.
    let upper = match r.read(StoreRead::NodeTagEntries {
        id: Some("conf-a".into()),
        tag: Some("FLAG:EXTRA".into()),
        before_ts: None,
        before_id: None,
        limit: Some(10),
    })? {
        StoreReadResult::NodeTagEntries(v) => v,
        other => return Err(format!("expected NodeTagEntries, got {other:?}")),
    };
    eq(&upper.len(), &1, "NodeTagEntries case-insensitive tag")?;
    eq(
        &upper[0].source.as_str(),
        &ALPHA,
        "NodeTagEntries source provenance",
    )?;
    let weird = match r.read(StoreRead::NodeTagEntries {
        id: None,
        tag: Some("bad tag".into()),
        before_ts: None,
        before_id: None,
        limit: Some(10),
    })? {
        StoreReadResult::NodeTagEntries(v) => v,
        other => return Err(format!("expected NodeTagEntries, got {other:?}")),
    };
    ensure(
        weird.is_empty(),
        "NodeTagEntries non-matching raw tag returns empty",
    )?;

    r.sections.push("nodes_tags_and_cas");
    Ok((node_orders, all_counts, late_node_ts))
}

fn query_node_ids(r: &mut Runner<'_>, req: StoreRead) -> Result<Vec<String>, String> {
    match r.read(req)? {
        StoreReadResult::Nodes(v) => Ok(v.into_iter().map(|n| n.id).collect()),
        other => Err(format!("expected Nodes, got {other:?}")),
    }
}

fn check_edges_events_and_snapshot(
    r: &mut Runner<'_>,
) -> Result<Vec<(String, String, String)>, String> {
    // Reject malformed PutEdge kind.
    let bad_edge = r.commit_as(
        ALICE,
        &[],
        &[put_edge(
            ALICE,
            "conf-a",
            Handle::Node("conf-b".into()),
            "Bad-Upper",
        )],
    );
    ensure(
        matches!(bad_edge, Err(CommitError::Validation(_))),
        "malformed PutEdge kind -> Validation",
    )?;

    r.tick();
    let ce = r.commit_as(
        ALICE,
        &[Precondition::EdgeExists {
            src: "conf-a".into(),
            dst: Handle::Node("conf-b".into()),
            kind: Some(EDGE_LINK.into()),
            exists: false,
        }],
        &[
            put_edge(ALICE, "conf-a", Handle::Node("conf-b".into()), EDGE_LINK),
            put_edge(ALICE, "conf-a", Handle::Node("conf-c".into()), EDGE_REF),
            put_edge(ALICE, "conf-a", Handle::Agent("alpha".into()), EDGE_LINK),
            CommitOp::EmitEvent {
                kind: "conf.ping".into(),
                actor: ALICE.into(),
                target: "node:conf-a".into(),
                payload: json!({"ok": true}),
            },
        ],
    )?;
    eq(&ce.edges.len(), &3, "PutEdge count")?;
    eq(&ce.events.len(), &4, "3 edge.put + 1 custom event")?;

    // EdgeExists conflict & whitespace-padded src parity (present and absent).
    let head_after_put = r.head_seq()?;
    let want_dup = CommitError::PreconditionFailed(format!(
        "edge conf-a -> node:conf-b ({EDGE_LINK}) exists=true, expected false"
    ));
    for raw_src in ["conf-a", " conf-a ", "\tconf-a\n"] {
        let dup_err = r.commit_as(
            ALICE,
            &[Precondition::EdgeExists {
                src: raw_src.into(),
                dst: Handle::Node("conf-b".into()),
                kind: Some(EDGE_LINK.into()),
                exists: false,
            }],
            &[put_edge(ALICE, "conf-a", Handle::Node("conf-b".into()), EDGE_LINK)],
        );
        eq(
            &dup_err.as_ref().err(),
            &Some(&want_dup),
            &format!("EdgeExists false fails for {raw_src:?} (got {dup_err:?})"),
        )?;
        eq(&r.head_seq()?, &head_after_put, "head_seq unchanged after EdgeExists false conflict")?;
    }
    for raw_src in [" conf-a ", "\tconf-a\n"] {
        let ok = r.commit_as(
            ALICE,
            &[Precondition::EdgeExists {
                src: raw_src.into(),
                dst: Handle::Node("conf-b".into()),
                kind: Some(EDGE_LINK.into()),
                exists: true,
            }],
            &[],
        )?;
        ensure(ok.events.is_empty(), "padded EdgeExists probe emits zero events")?;
        eq(&ok.head_seq, &head_after_put, "padded EdgeExists probe keeps head_seq")?;
    }

    r.tick();
    let de = r.commit_as(
        ALICE,
        &[Precondition::EdgeExists {
            src: " conf-a ".into(),
            dst: Handle::Node("conf-c".into()),
            kind: Some(EDGE_REF.into()),
            exists: true,
        }],
        &[del_edge(
            ALICE,
            "conf-a",
            Handle::Node("conf-c".into()),
            EDGE_REF,
        )],
    )?;
    eq(&de.events.len(), &1, "DeleteEdge emits 1 event")?;
    eq(
        &de.events[0].kind.as_str(),
        &StoreEventKind::EdgeDeleted.as_str(),
        "edge.deleted kind",
    )?;

    let head_after_del = r.head_seq()?;
    let want_miss = CommitError::PreconditionFailed(format!(
        "edge conf-a -> node:conf-c ({EDGE_REF}) exists=false, expected true"
    ));
    for raw_src in ["conf-a", " conf-a ", "\tconf-a\n"] {
        let miss_err = r.commit_as(
            ALICE,
            &[Precondition::EdgeExists {
                src: raw_src.into(),
                dst: Handle::Node("conf-c".into()),
                kind: Some(EDGE_REF.into()),
                exists: true,
            }],
            &[del_edge(ALICE, "conf-a", Handle::Node("conf-c".into()), EDGE_REF)],
        );
        eq(
            &miss_err.as_ref().err(),
            &Some(&want_miss),
            &format!("EdgeExists true fails for {raw_src:?} (got {miss_err:?})"),
        )?;
        eq(&r.head_seq()?, &head_after_del, "head_seq unchanged after EdgeExists true conflict")?;
    }
    for bad_src in ["   ", "a b"] {
        let bad_pre = r.commit_as(
            ALICE,
            &[Precondition::EdgeExists {
                src: bad_src.into(),
                dst: Handle::Node("conf-b".into()),
                kind: Some(EDGE_LINK.into()),
                exists: false,
            }],
            &[put_edge(ALICE, "conf-a", Handle::Node("conf-b".into()), EDGE_LINK)],
        );
        ensure(
            matches!(bad_pre, Err(CommitError::Validation(_))),
            format!("EdgeExists src {bad_src:?} -> Validation, got {bad_pre:?}"),
        )?;
    }
    eq(&r.head_seq()?, &head_after_del, "head_seq unchanged after invalid EdgeExists")?;

    let edges_from_a = match r.read(StoreRead::Edges {
        src: Some("conf-a".into()),
        dst: None,
        kind: Some(EDGE_LINK.into()),
    })? {
        StoreReadResult::Edges(v) => v.into_iter().map(|e| (e.src, e.dst, e.kind)).collect(),
        other => return Err(format!("expected Edges, got {other:?}")),
    };
    eq(
        &edges_from_a,
        &vec![
            ("conf-a".into(), "agent:alpha".into(), EDGE_LINK.into()),
            ("conf-a".into(), "node:conf-b".into(), EDGE_LINK.into()),
        ],
        "Edges src+kind ordering",
    )?;
    let by_dst = match r.read(StoreRead::Edges {
        src: None,
        dst: Some("node:conf-b".into()),
        kind: None,
    })? {
        StoreReadResult::Edges(v) => v,
        other => return Err(format!("expected Edges, got {other:?}")),
    };
    eq(&by_dst.len(), &1, "Edges by dst")?;

    // EventsSince limit & Snapshot (+ nested Snapshot rejection).
    let ev_page = match r.read(StoreRead::EventsSince {
        since_seq: 0,
        limit: Some(2),
    })? {
        StoreReadResult::Events(v) => v,
        other => return Err(format!("expected Events, got {other:?}")),
    };
    eq(
        &ev_page.iter().map(|e| e.seq).collect::<Vec<_>>(),
        &vec![1, 2],
        "EventsSince limit=2",
    )?;

    // EventsQuery: any_of (kinds/targets > 16 to exercise bulk target binding, payload_kind,
    // min_created_at), omit_payload_body, max_seq, descending, and validation bounds.
    let mut bulk_targets: Vec<String> = (0..20).map(|i| format!("conf-missing-{i}")).collect();
    bulk_targets.push("conf-a".into());
    let eq_any_of = vec![
        EventFilter {
            kinds: vec![StoreEventKind::NodePut.as_str().into()],
            targets: bulk_targets,
            ..Default::default()
        },
        EventFilter {
            kinds: vec![StoreEventKind::EdgeDeleted.as_str().into()],
            payload_kind: Some(EDGE_REF.into()),
            min_created_at: Some(de.events[0].created_at),
            ..Default::default()
        },
    ];
    let ev_q_asc = match r.read(StoreRead::EventsQuery {
        query: EventQuery {
            since_seq: 0,
            max_seq: Some(de.events[0].seq),
            any_of: eq_any_of.clone(),
            omit_payload_body: true,
            limit: Some(50),
            ..Default::default()
        },
    })? {
        StoreReadResult::Events(v) => v,
        other => return Err(format!("expected Events for EventsQuery, got {other:?}")),
    };
    ensure(ev_q_asc.len() >= 2, "EventsQuery matches conf-a node.put + edge.deleted")?;
    ensure(
        ev_q_asc.iter().all(|e| e.payload.get("body").is_none()),
        "EventsQuery omit_payload_body strips body",
    )?;
    ensure(
        ev_q_asc.iter().all(|e| {
            (e.kind == StoreEventKind::NodePut.as_str() && e.target == "conf-a")
                || (e.kind == StoreEventKind::EdgeDeleted.as_str()
                    && e.payload.get("kind").and_then(Value::as_str) == Some(EDGE_REF))
        }),
        "EventsQuery filters out non-matching kinds/targets/payload_kind",
    )?;
    eq(
        &ev_q_asc.last().map(|e| e.seq),
        &Some(de.events[0].seq),
        "EventsQuery includes matching edge.deleted",
    )?;
    let ev_q_desc = match r.read(StoreRead::EventsQuery {
        query: EventQuery {
            since_seq: 0,
            max_seq: Some(de.events[0].seq),
            any_of: eq_any_of,
            omit_payload_body: true,
            descending: true,
            limit: Some(2),
            ..Default::default()
        },
    })? {
        StoreReadResult::Events(v) => v,
        other => return Err(format!("expected Events for EventsQuery desc, got {other:?}")),
    };
    let expected_desc: Vec<u64> = ev_q_asc.iter().rev().take(2).map(|e| e.seq).collect();
    eq(
        &ev_q_desc.iter().map(|e| e.seq).collect::<Vec<_>>(),
        &expected_desc,
        "EventsQuery descending limit=2",
    )?;
    let ev_q_bad = r.read(StoreRead::EventsQuery {
        query: EventQuery {
            any_of: vec![EventFilter::default(); crate::backend::MAX_EVENT_QUERY_CLAUSES + 1],
            limit: Some(1),
            ..Default::default()
        },
    });
    ensure(ev_q_bad.is_err(), "EventsQuery rejects > MAX_EVENT_QUERY_CLAUSES")?;
    check_events_page(r, de.events[0].seq)?;

    let snap = match r.read(StoreRead::Snapshot {
        reads: vec![
            StoreRead::HeadSeq,
            StoreRead::Node {
                id: "conf-a".into(),
            },
            StoreRead::AfterCursor,
        ],
    })? {
        StoreReadResult::Snapshot(s) => s,
        other => return Err(format!("expected Snapshot, got {other:?}")),
    };
    eq(&snap.results.len(), &3, "Snapshot result count")?;
    eq(
        &snap.results[0],
        &StoreReadResult::HeadSeq(snap.seq),
        "Snapshot consistent seq",
    )?;
    ensure(
        r.read(StoreRead::Snapshot {
            reads: vec![StoreRead::Snapshot {
                reads: vec![StoreRead::HeadSeq],
            }],
        })
        .is_err(),
        "nested Snapshot rejected",
    )?;

    r.sections.push("edges_events_and_snapshot");
    Ok(edges_from_a)
}

type PageTreeOut = (
    Vec<(String, String, String)>,
    Vec<String>,
    (usize, Option<String>, Vec<String>),
    Vec<String>,
);

fn check_pages_and_trees(r: &mut Runner<'_>) -> Result<PageTreeOut, String> {
    r.tick();
    r.commit_as(
        ALICE,
        &[],
        &[
            put_node(
                Some("conf-tree-r1"),
                &["feed", "grp:one"],
                ALICE,
                json!({"k": "r1"}),
            ),
            put_node(
                Some("conf-tree-tgt"),
                &["marker"],
                ALICE,
                json!({"k": "tgt"}),
            ),
        ],
    )?;
    r.tick();
    r.commit_as(
        ALPHA,
        &[],
        &[
            put_node(
                Some("conf-tree-c1"),
                &["feed", "grp:one"],
                ALPHA,
                json!({"k": "c1"}),
            ),
            put_edge(
                ALPHA,
                "conf-tree-c1",
                Handle::Node("conf-tree-r1".into()),
                EDGE_CHILD,
            ),
        ],
    )?;
    r.tick();
    r.commit_as(
        ALICE,
        &[],
        &[
            put_node(
                Some("conf-tree-g1"),
                &["feed", "grp:one"],
                ALICE,
                json!({"k": "g1"}),
            ),
            put_edge(
                ALICE,
                "conf-tree-g1",
                Handle::Node("conf-tree-c1".into()),
                EDGE_CHILD,
            ),
            put_node(
                Some("conf-tree-c-hide"),
                &["feed", "grp:one", "hide"],
                ALICE,
                json!({"k": "ch"}),
            ),
            put_edge(
                ALICE,
                "conf-tree-c-hide",
                Handle::Node("conf-tree-r1".into()),
                EDGE_CHILD,
            ),
        ],
    )?;
    r.tick();
    r.commit_as(
        ALICE,
        &[],
        &[
            put_node(
                Some("conf-tree-r2"),
                &["feed", "grp:one"],
                ALICE,
                json!({"k": "r2"}),
            ),
            put_node(
                Some("conf-tree-cond"),
                &["feed", "grp:one", "cond"],
                ALICE,
                json!({"k": "cond"}),
            ),
            put_node(
                Some("conf-tree-keep"),
                &["feed", "grp:one", "cond", "exempt"],
                ALICE,
                json!({"k": "keep"}),
            ),
            put_node(
                Some("conf-tree-linked"),
                &["feed", "grp:one"],
                ALICE,
                json!({"k": "lk"}),
            ),
            put_edge(
                ALICE,
                "conf-tree-linked",
                Handle::Node("conf-tree-tgt".into()),
                EDGE_REF,
            ),
        ],
    )?;

    // Keyset-paginate NodeTagEntries for `feed` with limit=2.
    let mut feed_entries = Vec::new();
    let mut bts = None;
    let mut bid = None;
    loop {
        let page = match r.read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some("feed".into()),
            before_ts: bts,
            before_id: bid.clone(),
            limit: Some(2),
        })? {
            StoreReadResult::NodeTagEntries(v) => v,
            other => return Err(format!("expected NodeTagEntries, got {other:?}")),
        };
        if page.is_empty() {
            break;
        }
        if let Some(last) = page.last() {
            bts = Some(last.created_at);
            bid = Some(last.node_id.clone());
        }
        let done = page.len() < 2;
        feed_entries.extend(page.into_iter().map(|e| (e.tag, e.node_id, e.source)));
        if done {
            break;
        }
    }
    eq(
        &feed_entries.len(),
        &8,
        "paginated feed NodeTagEntries count",
    )?;

    // query_tagged_page with exclusions, out-edge filters, summary, and limit=1 pagination.
    let exclusion = TagExclusion {
        exclude_tags: vec!["hide".into()],
        unless_tag: Some("exempt".into()),
        conditional_exclude_tags: vec!["cond".into()],
    };
    let mut page_ids = Vec::new();
    let mut r1_summary = None;
    let (mut cur_ts, mut cur_id) = (None, None);
    for _ in 0..16 {
        let res = r.backend.query_tagged_page(&TaggedPageQuery {
            tag: "feed".into(),
            require_tags: vec!["grp:one".into()],
            exclusion: exclusion.clone(),
            exclude_out_edge_kinds: vec![EDGE_CHILD.into()],
            exclude_out_edge_to_tagged: vec![OutEdgeTargetFilter {
                kinds: vec![EDGE_REF.into()],
                target_any_tags: vec!["marker".into()],
                target_exclude_tags: Vec::new(),
            }],
            before_ts: cur_ts,
            before_id: cur_id.clone(),
            limit: Some(1),
            include_out_edges: true,
            include_tag_entries: true,
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec![EDGE_CHILD.into()],
                exclusion: exclusion.clone(),
                max_owners: 4,
                max_descendants: Some(50),
            }),
        })?;
        for item in res.items {
            ensure(
                !item.tag_entries.is_empty(),
                "tagged_page hydrates tag_entries",
            )?;
            if item.node.id == "conf-tree-r1" {
                let s = item
                    .incoming_summary
                    .ok_or_else(|| "missing incoming_summary on conf-tree-r1".to_string())?;
                r1_summary = Some((s.count, s.last_id, s.owners));
            }
            page_ids.push(item.node.id);
        }
        if res.exhausted {
            break;
        }
        cur_ts = res.next_before_ts;
        cur_id = res.next_before_id;
    }
    eq(
        &page_ids,
        &vec![
            "conf-tree-r2".to_string(),
            "conf-tree-keep".to_string(),
            "conf-tree-r1".to_string(),
        ],
        "query_tagged_page filtered order",
    )?;
    let r1_sum = r1_summary.ok_or_else(|| "conf-tree-r1 absent from tagged page".to_string())?;
    eq(&r1_sum.0, &2, "r1 incoming_summary count")?;
    eq(
        &r1_sum.1.as_deref(),
        &Some("conf-tree-g1"),
        "r1 incoming_summary last_id",
    )?;

    // query_incoming_tree paginated backwards with limit=1 (newest slice first, items ASC).
    let mut tree_chunks: Vec<Vec<String>> = Vec::new();
    let (mut tts, mut tid) = (None, None);
    for _ in 0..8 {
        let res = r.backend.query_incoming_tree(&IncomingTreeQuery {
            root_id: "conf-tree-r1".into(),
            edge_kinds: vec![EDGE_CHILD.into()],
            exclusion: exclusion.clone(),
            before_ts: tts,
            before_id: tid.clone(),
            limit: Some(1),
            max_nodes: Some(50),
            include_tag_entries: true,
        })?;
        ensure(
            !res.tag_entries.is_empty(),
            "incoming_tree hydrates tag_entries",
        )?;
        tree_chunks.push(res.items.into_iter().map(|i| i.node.id).collect());
        if !res.has_more {
            break;
        }
        tts = res.next_before_ts;
        tid = res.next_before_id;
    }
    tree_chunks.reverse();
    let tree_ids: Vec<String> = tree_chunks.into_iter().flatten().collect();
    eq(
        &tree_ids,
        &vec!["conf-tree-c1".to_string(), "conf-tree-g1".to_string()],
        "query_incoming_tree paginated chronological order",
    )?;

    r.sections.push("pages_and_trees");
    Ok((feed_entries, page_ids, r1_sum, tree_ids))
}

fn check_op_lease_expiry_with_clock(
    backend: &dyn StoreBackend,
    clock: &AtomicI64,
    hash: &str,
) -> Result<(), String> {
    let done = || OpCompletion::Committed { seq: None, outcome: json!({}) };
    let status = |id: &str, boot: &str| backend.op_status(ALICE, id, boot).map(|o| o.map(|x| x.status));
    backend.reserve_op(ALICE, "conf-lease-exp", "boot-a", hash)?;
    backend.reserve_op(ALICE, "conf-lease-exp-res", "boot-a", hash)?;
    backend.reserve_op(ALICE, "conf-lease-exp-cmp", "boot-a", hash)?;
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS - 1_000, Ordering::SeqCst);
    eq(&status("conf-lease-exp", "boot-b")?, &Some(OpStatusKind::Pending), "pre-expiry pending")?;
    let renewed = backend.renew_op(ALICE, "conf-lease-exp", "boot-a")?;
    eq(&renewed.status, &OpStatusKind::Pending, "renew_op extends pending")?;
    eq(&renewed.updated_at, &clock.load(Ordering::SeqCst), "renew_op updated_at")?;
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS - 1, Ordering::SeqCst);
    eq(&status("conf-lease-exp", "boot-b")?, &Some(OpStatusKind::Pending), "renewed stays Pending")?;
    ensure(
        matches!(
            backend.reserve_op(ALICE, "conf-lease-exp-res", "boot-b", hash)?,
            OpReserveResult::Existing { ref record } if record.status == OpStatusKind::Unknown
        ),
        "expired reserve_op seals Unknown",
    )?;
    ensure(
        matches!(
            backend.complete_op(ALICE, "conf-lease-exp-cmp", "boot-a", done()),
            Err(CommitError::IdempotencyConflict(_))
        ),
        "expired complete_op -> IdempotencyConflict",
    )?;
    clock.fetch_add(1, Ordering::SeqCst);
    for boot in ["boot-a", "boot-b", ""] {
        eq(&status("conf-lease-exp", boot)?, &Some(OpStatusKind::Unknown), "exact expiry Unknown")?;
    }
    ensure(
        matches!(
            backend.renew_op(ALICE, "conf-lease-exp", "boot-a"),
            Err(CommitError::IdempotencyConflict(_))
        ),
        "expired renew_op -> IdempotencyConflict",
    )?;
    eq(&backend.fail_op_unknown(ALICE, "conf-lease-exp", "boot-a")?, &None, "expired fail_op None")?;
    Ok(())
}

/// Runs after snapshot capture so direct vs RPC/HTTP (`advance_after_cursor = false`) snapshots
/// keep identical node/event counts while exercising fenced cursor transitions on live backends.
fn check_after_cursor_fenced_lifecycle(r: &mut Runner<'_>) -> Result<(), String> {
    if !r.caps.advance_after_cursor {
        return Ok(());
    }
    let key = "lease:store:conf_after";
    let now = r.backend.now_ms();
    let base = r.backend.after_cursor()?;
    let body = |boot: &str, tok: u64, exp: i64| {
        json!({
            "holder_principal": STORE_PRINCIPAL,
            "holder_boot_id": boot,
            "fencing_token": tok,
            "acquired_at_ms": now,
            "expires_at_ms": exp,
            "ttl_ms": 15_000,
        })
    };
    r.backend.commit(
        &[Precondition::NodeVersion { id: key.into(), expected: 0 }],
        &[CommitOp::PutNode {
            id: Some(key.into()),
            tags: vec![LEASE_NODE_TAG.into()],
            owner: STORE_PRINCIPAL.into(),
            body: body("boot-1", 1, now.saturating_add(15_000)),
        }],
    )?;
    let h1 = r.head_seq()?;
    eq(&r.backend.advance_after_cursor_fenced(base + 1, key, 1)?, &(base + 1), "fenced advance")?;
    eq(&r.backend.advance_after_cursor_fenced(1, key, 1)?, &(base + 1), "fenced monotonic")?;
    eq(&r.head_seq()?, &h1, "advance_after_cursor_fenced emits zero events")?;
    let rejected = |tok: u64| {
        matches!(
            r.backend.advance_after_cursor_fenced(base + 9, key, tok),
            Err(CommitError::PreconditionFailed(_))
        )
    };
    ensure(rejected(2), "future fencing_token rejected")?;
    let patch = |ver: u64, p: Value| {
        r.backend.commit(
            &[Precondition::NodeVersion { id: key.into(), expected: ver }],
            &[CommitOp::PatchNode { id: key.into(), patch: p, actor: STORE_PRINCIPAL.into() }],
        )
    };
    patch(1, body("boot-2", 2, now.saturating_add(15_000)))?;
    ensure(rejected(1), "stale fencing_token rejected")?;
    eq(&r.backend.after_cursor()?, &(base + 1), "cursor unchanged after stale token")?;
    eq(&r.backend.advance_after_cursor_fenced(base + 2, key, 2)?, &(base + 2), "new token ok")?;
    patch(2, json!({ "expires_at_ms": r.backend.now_ms() }))?;
    ensure(rejected(2), "expired lease rejected")?;
    patch(3, json!({ "holder_boot_id": "", "expires_at_ms": 0 }))?;
    ensure(rejected(2), "released lease rejected")?;
    eq(&r.backend.after_cursor()?, &(base + 2), "cursor unchanged after expired/released")?;
    Ok(())
}

fn check_owner_only_delete_post_snapshot(r: &mut Runner<'_>) -> Result<(), String> {
    r.tick();
    r.commit_as(
        ALICE,
        &[],
        &[put_node(
            Some("conf-del-own"),
            &["visibility:owner_only", "channel:conf-own"],
            ALICE,
            json!({"visibility": "owner-only", "channel": "ignored-body-ch"}),
        )],
    )?;
    let del_res = r.backend.commit_as_caller(
        ALICE,
        &[Precondition::NodeVersion {
            id: "conf-del-own".into(),
            expected: 1,
        }],
        &[CommitOp::DeleteNode {
            id: "conf-del-own".into(),
            actor: ALICE.into(),
        }],
        &[],
    );
    if r.backend.is_remote_rpc() {
        // ADR 0001: hooked remote backends at S = 0 deny unrostered owner_only deletes.
        ensure(
            matches!(del_res, Err(CommitError::PermissionDenied(_))),
            format!("expected PermissionDenied deleting conf-del-own at S = 0, got {del_res:?}"),
        )?;
    } else {
        let cd_own = del_res.map_err(|e| e.to_string())?;
        eq(&cd_own.events.len(), &1, "conf-del-own emits 1 event")?;
        let own_ev = &cd_own.events[0];
        eq(&own_ev.payload["owner"], &json!(ALICE), "conf-del-own owner")?;
        eq(
            &own_ev.payload["visibility"],
            &json!(["owner_only"]),
            "conf-del-own normalized visibility",
        )?;
        eq(&own_ev.payload["channel"], &json!("conf-own"), "conf-del-own channel")?;
    }
    Ok(())
}
