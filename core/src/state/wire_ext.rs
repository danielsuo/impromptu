//! Pure scratch-simulation, cursor-paginated export, and `contract:store@1` JSON-RPC wire DTOs.

use super::backend::StoreBackend;
use super::orm::{RowData, SqlVal, TableSpec};
use super::parity::{encode_base64_std, sha256_hex_bytes};
use super::seam::redact_store_uri;
use super::wire::{
    CommitOp, CommitPrivilege, CommitProvenance, CommitResult, Edge, EventsPageQuery,
    EventsPageResult, Handle, IncomingTreeQuery, IncomingTreeResult, Node, NodeTagEntry,
    OpCompletion, OpReserveResult, OpStatusRecord, Precondition, StoreEvent, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, StoreSyncMeta, TaggedPageQuery, TaggedPageResult,
    WatchFilter, DEFAULT_EXPORT_LIMIT, MAX_EXPORT_LIMIT, STORE_META_TABLE_SPEC_PREFIX,
};
use crate::rpc::MethodSpec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ScratchCommitRequest {
    #[serde(default)]
    pub preconditions: Vec<Precondition>,
    #[serde(default)]
    pub ops: Vec<CommitOp>,
    #[serde(default)]
    pub reads: Vec<StoreRead>,
    #[serde(default)]
    pub tables: Vec<TableSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchForkStats {
    pub seeded_from_store: bool,
    pub source_head_seq: u64,
    pub nodes_cloned: usize,
    pub edges_cloned: usize,
    pub tables_cloned: usize,
    pub table_rows_cloned: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeUpdateDiff {
    pub before: Node,
    pub after: Node,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TableRowUpsertDiff {
    pub table: String,
    pub pk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<RowData>,
    pub after: RowData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TableRowDeleteDiff {
    pub table: String,
    pub pk: String,
    pub before: RowData,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchDiff {
    #[serde(default)]
    pub nodes_created: Vec<Node>,
    #[serde(default)]
    pub nodes_updated: Vec<NodeUpdateDiff>,
    #[serde(default)]
    pub nodes_deleted: Vec<Node>,
    #[serde(default)]
    pub edges_added: Vec<Edge>,
    #[serde(default)]
    pub edges_removed: Vec<Edge>,
    #[serde(default)]
    pub table_rows_upserted: Vec<TableRowUpsertDiff>,
    #[serde(default)]
    pub table_rows_deleted: Vec<TableRowDeleteDiff>,
}

impl ScratchDiff {
    pub fn change_count(&self) -> usize {
        self.nodes_created.len()
            + self.nodes_updated.len()
            + self.nodes_deleted.len()
            + self.edges_added.len()
            + self.edges_removed.len()
            + self.table_rows_upserted.len()
            + self.table_rows_deleted.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScratchErrorKind {
    PreconditionFailed,
    IdempotencyConflict,
    PermissionDenied,
    Vetoed,
    DepthExceeded,
    Validation,
    Backend,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ScratchReadOutcome {
    pub query: StoreRead,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<StoreReadResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ScratchCommitResponse {
    pub ok: bool,
    pub rolled_back: bool,
    pub precondition_count: usize,
    pub op_count: usize,
    pub fork: ScratchForkStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<ScratchErrorKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<CommitResult>,
    #[serde(default)]
    pub events: Vec<StoreEvent>,
    pub diff: ScratchDiff,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<ScratchReadOutcome>,
}

pub fn clamp_export_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_EXPORT_LIMIT).clamp(1, MAX_EXPORT_LIMIT)
}

pub fn table_spec_meta_key(table: &str) -> String {
    format!("{STORE_META_TABLE_SPEC_PREFIX}{table}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportTableInfo {
    pub spec: TableSpec,
    pub row_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_sum: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_updated_at: Option<i64>,
    #[serde(default)]
    pub affinity_inferred: bool,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blobs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ExportTagCursor {
    pub tag: String,
    pub node_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ExportEdgeCursor {
    pub src: String,
    pub dst: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportTableKey {
    pub pk: SqlVal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportBlobMeta {
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum StoreExportRequest {
    Manifest {
        #[serde(default)]
        include_blobs: bool,
    },
    Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_updated_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    NodeTagEntries {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<ExportTagCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<ExportEdgeCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    Events {
        #[serde(default)]
        after_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    TableRows {
        table: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_pk: Option<SqlVal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_updated_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    TableKeys {
        table: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_pk: Option<SqlVal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    Blobs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
}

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

/// One newline-delimited JSON record in a lossless, backend-agnostic `store/export` stream
/// (produced via [`StoreBackend::export`] + [`StoreBackend::file_action`] and consumed by offline
/// importers such as `impromptu-store import-ndjson`).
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
/// using bounded [`StoreBackend::export`] cursor pages (and `file_action(Read)` for `blobs/` when
/// `include_blobs` is `true`). Re-reads the manifest before emitting `End` and fails closed if
/// `head_seq`, `events_floor_seq`, `after_cursor`, or counts drifted mid-export (ensuring the
/// source was quiesced).
pub fn write_store_export_ndjson(
    backend: &dyn StoreBackend,
    batch_size: usize,
    include_blobs: bool,
    writer: &mut impl std::io::Write,
) -> Result<StoreExportManifest, String> {
    use StoreExportRecord as Rec;
    use StoreExportRequest as Q;
    use StoreExportResult as R;

    let limit = Some(clamp_export_limit(Some(batch_size)));
    let write_rec = |w: &mut dyn std::io::Write, rec: &Rec| -> Result<(), String> {
        serde_json::to_writer(&mut *w, rec)
            .map_err(|e| format!("encode export NDJSON record: {e}"))?;
        w.write_all(b"\n")
            .map_err(|e| format!("write export NDJSON newline: {e}"))
    };

    let manifest = match backend.export(Q::Manifest { include_blobs })? {
        R::Manifest(m) => m,
        _ => return Err("unexpected store/export response for Manifest".into()),
    };
    write_rec(
        writer,
        &Rec::Manifest {
            manifest: manifest.clone(),
        },
    )?;

    let mut after_id: Option<String> = None;
    loop {
        match backend.export(Q::Nodes {
            after_id,
            min_updated_at: None,
            limit,
        })? {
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
        match backend.export(Q::NodeTagEntries {
            after: after_tag,
            limit,
        })? {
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
        match backend.export(Q::Edges {
            after: after_edge,
            limit,
        })? {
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
        match backend.export(Q::Events {
            after_seq,
            through_seq,
            limit,
        })? {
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
                        write_rec(
                            writer,
                            &Rec::TableRows {
                                table: tbl.spec.name.clone(),
                                rows,
                            },
                        )?;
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
                        let got_sha = sha256_hex_bytes(&bytes);
                        if !got_sha.eq_ignore_ascii_case(&meta.sha256) {
                            return Err(format!(
                                "exported blob '{}' sha256 changed: expected {}, got {got_sha}",
                                meta.path, meta.sha256
                            ));
                        }
                        let data_b64 = encode_base64_std(&bytes);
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
    writer
        .flush()
        .map_err(|e| format!("flush export NDJSON stream: {e}"))?;
    Ok(manifest)
}

// ── Canonical `contract:store@1` JSON-RPC method names & wire DTOs (pure zero-I/O) ──────────

pub const METHOD_STORE_OPEN: &str = "store/open";
pub const METHOD_STORE_CLOSE: &str = "store/close";
pub const METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
pub const METHOD_STORE_READ: &str = "store/read";
pub const METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
pub const METHOD_STORE_COMMIT: &str = "store/commit";
pub const METHOD_STORE_WATCH: &str = "store/watch";
pub const METHOD_STORE_OPEN_SIBLING: &str = "store/open_sibling";
pub const METHOD_STORE_DROP_TABLE: &str = "store/drop_table";
pub const METHOD_STORE_SIMULATE_SCRATCH: &str = "store/simulate_scratch";
pub const METHOD_STORE_FILE_ACTION: &str = "store/file_action";
pub const METHOD_STORE_RESERVE_OP: &str = "store/reserve_op";
pub const METHOD_STORE_RENEW_OP: &str = "store/renew_op";
pub const METHOD_STORE_COMPLETE_OP: &str = "store/complete_op";
pub const METHOD_STORE_FAIL_OP_UNKNOWN: &str = "store/fail_op_unknown";
pub const METHOD_STORE_OP_STATUS: &str = "store/op_status";
pub const METHOD_STORE_PRUNE_EVENTS: &str = "store/prune_events";
pub const METHOD_STORE_ACTIVE_NODES_PAGE: &str = "store/active_nodes_page";
pub const METHOD_STORE_TAGGED_PAGE: &str = "store/tagged_page";
pub const METHOD_STORE_INCOMING_TREE: &str = "store/incoming_tree";
pub const METHOD_STORE_EVENTS_PAGE: &str = "store/events_page";
pub const METHOD_STORE_TABLE_REVS: &str = "store/table_revs";
pub const METHOD_STORE_EXPORT: &str = "store/export";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreOkResult {
    pub ok: bool,
}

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
            .field("target", &redact_store_uri(&self.target))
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
    /// Edge kinds currently isolated from destination-handle watch fanout on this store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolated_edge_kinds: Vec<String>,
    /// Active `ProtectedWrites::mutable_tag_prefixes` advertised by the authoritative server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutable_tag_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreCloseParams {
    pub store_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreCloseResult {
    pub closed: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreEventsPageParams {
    pub store_id: String,
    pub req: EventsPageQuery,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreTableRevsParams {
    pub store_id: String,
    pub tables: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableRevsResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revs: Option<BTreeMap<String, u64>>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiating_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<CommitProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_privilege: Option<CommitPrivilege>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreRenewOpParams {
    pub store_id: String,
    pub caller: String,
    pub client_op_id: String,
    pub boot_id: String,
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

/// Typed `contract:store@1` [`MethodSpec`] catalog shared by `packages/store` and external
/// `StoreBackend` packages.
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
        MethodSpec::rpc::<StoreActiveNodesPageParams, Vec<Node>>(METHOD_STORE_ACTIVE_NODES_PAGE),
        MethodSpec::rpc::<StoreTaggedPageParams, TaggedPageResult>(METHOD_STORE_TAGGED_PAGE),
        MethodSpec::rpc::<StoreIncomingTreeParams, IncomingTreeResult>(METHOD_STORE_INCOMING_TREE),
        MethodSpec::rpc::<StoreEventsPageParams, EventsPageResult>(METHOD_STORE_EVENTS_PAGE),
        MethodSpec::rpc::<StoreTryReadTableParams, StoreTryReadTableResult>(
            METHOD_STORE_TRY_READ_TABLE,
        ),
        MethodSpec::rpc::<StoreTableRevsParams, StoreTableRevsResult>(METHOD_STORE_TABLE_REVS),
        MethodSpec::rpc::<StoreCommitParams, CommitResult>(METHOD_STORE_COMMIT),
        MethodSpec::rpc::<StoreSimulateScratchParams, ScratchCommitResponse>(
            METHOD_STORE_SIMULATE_SCRATCH,
        ),
        MethodSpec::rpc::<StoreFileActionParams, StoreFileResult>(METHOD_STORE_FILE_ACTION),
        MethodSpec::rpc::<StoreReserveOpParams, OpReserveResult>(METHOD_STORE_RESERVE_OP),
        MethodSpec::rpc::<StoreRenewOpParams, OpStatusRecord>(METHOD_STORE_RENEW_OP),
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
