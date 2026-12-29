//! Wire DTOs (re-exported from [`impromptu_core::state`]) and ephemeral, side-effect-free
//! `*scratch*` dry-run commit simulation (`store/simulate_scratch`).

use crate::backend::{
    CommitError, CommitOp, CommitResult, Edge, Node, Precondition, StoreBackend, StoreRead,
    StoreReadResult,
};
use crate::memory::MemoryBackend;
use crate::orm::{RowData, TableQuery, TableSpec};
use crate::store::Store;
pub use impromptu_core::state::{
    NodeUpdateDiff, ScratchCommitRequest, ScratchCommitResponse, ScratchDiff, ScratchErrorKind,
    ScratchForkStats, ScratchReadOutcome, TableRowDeleteDiff, TableRowUpsertDiff,
    DEFAULT_SCRATCH_MAX_ROWS,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

fn referenced_table_names(req: &ScratchCommitRequest) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for p in &req.preconditions {
        if let Precondition::TableVersion { table, .. } = p {
            names.insert(table.clone());
        }
    }
    for op in &req.ops {
        if let CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } = op
        {
            names.insert(table.clone());
        }
    }
    for rd in &req.reads {
        if let StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } = rd {
            names.insert(table.clone());
        }
    }
    names
}

fn table_row_map(spec: &TableSpec, rows: &[RowData]) -> BTreeMap<String, RowData> {
    let mut out = BTreeMap::new();
    for r in rows {
        if let Some(pk) = r.columns.get(&spec.primary_key) {
            out.insert(pk.display_key(), r.clone());
        }
    }
    out
}

/// Registers [`simulate_scratch_on_backend`] with [`impromptu_core::state`] so standalone
/// [`StoreBackend`] packages can serve `simulate_scratch{,_empty}` without depending directly on
/// `impromptu_store`. Idempotent and zero-I/O.
pub fn ensure_scratch_simulator_registered() {
    impromptu_core::state::register_scratch_simulator(simulate_scratch_on_backend);
}

/// Runs `req` against an ephemeral in-memory fork of `source` (or an empty store when `None`)
/// and discards all mutations before returning.
pub fn simulate_scratch_commit(
    source: Option<&Store>,
    known_tables: &[TableSpec],
    req: &ScratchCommitRequest,
) -> Result<ScratchCommitResponse, String> {
    ensure_scratch_simulator_registered();
    simulate_scratch_on_backend(source.map(|s| s.backend().as_ref()), known_tables, req)
}

pub(crate) fn simulate_scratch_on_backend(
    source: Option<&dyn StoreBackend>,
    known_tables: &[TableSpec],
    req: &ScratchCommitRequest,
) -> Result<ScratchCommitResponse, String> {
    let cap = req
        .max_rows
        .unwrap_or(DEFAULT_SCRATCH_MAX_ROWS)
        .clamp(1, DEFAULT_SCRATCH_MAX_ROWS);
    let mut specs_by_name: BTreeMap<String, TableSpec> = BTreeMap::new();
    for s in known_tables.iter().chain(req.tables.iter()) {
        s.validate()?;
        specs_by_name.insert(s.name.clone(), s.clone());
    }
    let needed_tables = referenced_table_names(req);

    let mut fork = ScratchForkStats::default();
    let mut before_nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut before_edges: BTreeMap<(String, String, String), Edge> = BTreeMap::new();
    let mut before_tables: BTreeMap<String, BTreeMap<String, RowData>> = BTreeMap::new();
    let mut table_snapshots: Vec<(TableSpec, Vec<RowData>)> = Vec::new();

    if let Some(src) = source {
        fork.seeded_from_store = true;
        fork.source_head_seq = match src.read(StoreRead::HeadSeq)? {
            StoreReadResult::HeadSeq(seq) => seq,
            _ => 0,
        };
        let nodes = match src.read(StoreRead::Nodes {
            owner: None,
            tags: Vec::new(),
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(cap),
        })? {
            StoreReadResult::Nodes(ns) => ns,
            _ => Vec::new(),
        };
        if nodes.len() >= cap {
            fork.truncated = true;
        }
        fork.nodes_cloned = nodes.len();
        for n in &nodes {
            before_nodes.insert(n.id.clone(), n.clone());
        }

        let mut edges = match src.read(StoreRead::Edges {
            src: None,
            dst: None,
            kind: None,
        })? {
            StoreReadResult::Edges(es) => es,
            _ => Vec::new(),
        };
        if edges.len() > cap {
            edges.truncate(cap);
            fork.truncated = true;
        }
        fork.edges_cloned = edges.len();
        for e in &edges {
            before_edges.insert((e.src.clone(), e.dst.clone(), e.kind.clone()), e.clone());
        }

        for (name, spec) in &specs_by_name {
            let rows = if needed_tables.contains(name) {
                let q = TableQuery {
                    filters: Vec::new(),
                    order_by: Vec::new(),
                    limit: Some(cap),
                };
                match src.try_read_table_spec(
                    spec,
                    StoreRead::TableQuery {
                        table: name.clone(),
                        query: q,
                    },
                )? {
                    Some(StoreReadResult::TableRows(rs)) => rs,
                    Some(_) | None => Vec::new(),
                }
            } else {
                Vec::new()
            };
            if rows.len() >= cap {
                fork.truncated = true;
            }
            if !rows.is_empty() {
                fork.tables_cloned += 1;
                fork.table_rows_cloned += rows.len();
            }
            before_tables.insert(name.clone(), table_row_map(spec, &rows));
            table_snapshots.push((spec.clone(), rows));
        }

        let before = BeforeSnapshot {
            specs_by_name: &specs_by_name,
            needed_tables: &needed_tables,
            nodes: &before_nodes,
            edges: &before_edges,
            tables: &before_tables,
            cap,
        };
        let backend = MemoryBackend::from_snapshot(nodes, edges, table_snapshots)?;
        execute_ephemeral(Store::from_backend(Arc::new(backend)), req, fork, &before)
    } else {
        for (name, spec) in &specs_by_name {
            before_tables.insert(name.clone(), BTreeMap::new());
            table_snapshots.push((spec.clone(), Vec::new()));
        }
        let before = BeforeSnapshot {
            specs_by_name: &specs_by_name,
            needed_tables: &needed_tables,
            nodes: &before_nodes,
            edges: &before_edges,
            tables: &before_tables,
            cap,
        };
        let backend = MemoryBackend::from_snapshot(Vec::new(), Vec::new(), table_snapshots)?;
        execute_ephemeral(Store::from_backend(Arc::new(backend)), req, fork, &before)
    }
}

struct BeforeSnapshot<'a> {
    specs_by_name: &'a BTreeMap<String, TableSpec>,
    needed_tables: &'a BTreeSet<String>,
    nodes: &'a BTreeMap<String, Node>,
    edges: &'a BTreeMap<(String, String, String), Edge>,
    tables: &'a BTreeMap<String, BTreeMap<String, RowData>>,
    cap: usize,
}

fn compute_diff(scratch: &Store, before: &BeforeSnapshot<'_>) -> Result<ScratchDiff, String> {
    let mut diff = ScratchDiff::default();
    let after_node_list = match scratch.read(StoreRead::Nodes {
        owner: None,
        tags: Vec::new(),
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        order_by: None,
        limit: Some(before.cap),
    })? {
        StoreReadResult::Nodes(ns) => ns,
        _ => Vec::new(),
    };
    let mut after_nodes: BTreeMap<String, Node> = BTreeMap::new();
    for n in after_node_list {
        after_nodes.insert(n.id.clone(), n);
    }
    for (id, after) in &after_nodes {
        match before.nodes.get(id) {
            None => diff.nodes_created.push(after.clone()),
            Some(prev) if prev != after => {
                diff.nodes_updated.push(NodeUpdateDiff {
                    before: prev.clone(),
                    after: after.clone(),
                });
            }
            Some(_) => {}
        }
    }
    for (id, prev) in before.nodes {
        if !after_nodes.contains_key(id) {
            diff.nodes_deleted.push(prev.clone());
        }
    }

    let after_edge_list = match scratch.read(StoreRead::Edges {
        src: None,
        dst: None,
        kind: None,
    })? {
        StoreReadResult::Edges(es) => es,
        _ => Vec::new(),
    };
    let mut after_edges: BTreeMap<(String, String, String), Edge> = BTreeMap::new();
    for e in after_edge_list {
        after_edges.insert((e.src.clone(), e.dst.clone(), e.kind.clone()), e);
    }
    for (k, e) in &after_edges {
        if !before.edges.contains_key(k) {
            diff.edges_added.push(e.clone());
        }
    }
    for (k, e) in before.edges {
        if !after_edges.contains_key(k) {
            diff.edges_removed.push(e.clone());
        }
    }

    for name in before.needed_tables {
        let Some(spec) = before.specs_by_name.get(name) else {
            continue;
        };
        let q = TableQuery {
            filters: Vec::new(),
            order_by: Vec::new(),
            limit: Some(before.cap),
        };
        let rows = match scratch.read(StoreRead::TableQuery {
            table: name.clone(),
            query: q,
        }) {
            Ok(StoreReadResult::TableRows(rs)) => rs,
            _ => Vec::new(),
        };
        let after_map = table_row_map(spec, &rows);
        let empty = BTreeMap::new();
        let before_map = before.tables.get(name).unwrap_or(&empty);
        for (pk, after) in &after_map {
            match before_map.get(pk) {
                None => diff.table_rows_upserted.push(TableRowUpsertDiff {
                    table: name.clone(),
                    pk: pk.clone(),
                    before: None,
                    after: after.clone(),
                }),
                Some(prev) if prev != after => {
                    diff.table_rows_upserted.push(TableRowUpsertDiff {
                        table: name.clone(),
                        pk: pk.clone(),
                        before: Some(prev.clone()),
                        after: after.clone(),
                    });
                }
                Some(_) => {}
            }
        }
        for (pk, prev) in before_map {
            if !after_map.contains_key(pk) {
                diff.table_rows_deleted.push(TableRowDeleteDiff {
                    table: name.clone(),
                    pk: pk.clone(),
                    before: prev.clone(),
                });
            }
        }
    }
    Ok(diff)
}

fn eval_reads(scratch: &Store, reads: &[StoreRead]) -> Vec<ScratchReadOutcome> {
    reads
        .iter()
        .map(|q| match scratch.read(q.clone()) {
            Ok(res) => ScratchReadOutcome {
                query: q.clone(),
                result: Some(res),
                error: None,
            },
            Err(err) => ScratchReadOutcome {
                query: q.clone(),
                result: None,
                error: Some(err),
            },
        })
        .collect()
}

fn execute_ephemeral(
    scratch: Store,
    req: &ScratchCommitRequest,
    fork: ScratchForkStats,
    before: &BeforeSnapshot<'_>,
) -> Result<ScratchCommitResponse, String> {
    let commit_outcome = if req.preconditions.is_empty() && req.ops.is_empty() {
        Ok(CommitResult::default())
    } else {
        scratch.commit(&req.preconditions, &req.ops)
    };
    match commit_outcome {
        Ok(res) => {
            let events = res.events.clone();
            let diff = compute_diff(&scratch, before)?;
            let reads = eval_reads(&scratch, &req.reads);
            Ok(ScratchCommitResponse {
                ok: true,
                rolled_back: true,
                precondition_count: req.preconditions.len(),
                op_count: req.ops.len(),
                fork,
                error_kind: None,
                error: None,
                result: Some(res),
                events,
                diff,
                reads,
            })
        }
        Err(err) => {
            let (kind, msg) = match &err {
                CommitError::PreconditionFailed(m) => (ScratchErrorKind::PreconditionFailed, m.clone()),
                CommitError::PermissionDenied(m) => (ScratchErrorKind::PermissionDenied, m.clone()),
                CommitError::Vetoed { .. } => (ScratchErrorKind::Vetoed, err.to_string()),
                CommitError::DepthExceeded { .. } => (ScratchErrorKind::DepthExceeded, err.to_string()),
                CommitError::IdempotencyConflict(m) => {
                    (ScratchErrorKind::IdempotencyConflict, m.clone())
                }
                CommitError::Validation(m) => (ScratchErrorKind::Validation, m.clone()),
                CommitError::Backend(m) => (ScratchErrorKind::Backend, m.clone()),
            };
            let reads = eval_reads(&scratch, &req.reads);
            Ok(ScratchCommitResponse {
                ok: false,
                rolled_back: true,
                precondition_count: req.preconditions.len(),
                op_count: req.ops.len(),
                fork,
                error_kind: Some(kind),
                error: Some(msg),
                result: None,
                events: Vec::new(),
                diff: ScratchDiff::default(),
                reads,
            })
        }
    }
}
