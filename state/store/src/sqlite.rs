//! SQLite WAL [`StoreBackend`], schema initialization, and transactional commit execution.

use crate::backend::{
    apply_json_merge_patch, build_event_with_op_id, build_node, cas_conflict,
    compute_commit_request_hash, decode_commit_outcome, edge_event_payload,
    encode_bounded_commit_outcome, encode_bounded_op_outcome, epoch_now_ms, generate_store_uid,
    has_create_if_absent_node_pre, is_before_page_cursor, is_valid_store_uid,
    mutated_tables_from_result, node_deleted_payload,
    next_node_id, node_put_event_payload, node_tags_delta_payload as node_tags_event_payload,
    normalize_edge_kinds, normalize_filter_tags as normalize_tag_filter, normalize_tag,
    normalize_tags, op_lease_expires_at, opt_trimmed, resolve_op_status, table_event_payload,
    table_event_target, validate_boot_id, validate_client_op_id,
    validate_commit_inputs,
    validate_commit_actors, validate_edge_kind, validate_id, validate_lease_fence_args,
    validate_noncore_table, validate_page_cursor, validate_request_hash,
    validate_sibling_filename, validate_snapshot_reads, validate_table_revs_request,
    verify_lease_fence, ClockFn,
    CommitError, CommitMeta, CommitOp, CommitResult, Edge, EventQuery, Handle, IncomingSummary,
    IncomingTreeItem, IncomingTreeQuery, IncomingTreeResult, Node, NodeTagEntry, OpCompletion,
    OpDedupeLimits, OpReserveResult, OpStatusKind, OpStatusRecord, OutEdgeTargetFilter,
    Precondition, StoreBackend, StoreEvent, StoreEventKind, StoreFileAction, StoreFileResult,
    StoreRead, StoreReadResult, StoreSnapshot, StoreSyncMeta, TagCount, TagExclusion,
    TaggedPageItem, TaggedPageQuery, TaggedPageResult, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
    OP_DEDUPE_PRUNE_BATCH, STORE_PRINCIPAL,
};
use crate::orm::{validate_sql_ident, DeletedRowRef, TableSchema, TableSpec};
use crate::pubsub::{notify_events, PublishHub, StoreSubscription};
use crate::sqlite_orm::{
    apply_table_patch, apply_table_put, orm_table_get, orm_table_get_with, orm_table_query,
    orm_table_query_with, sql_val_to_sv, sqlite_bump_table_revs_tx, sqlite_ensure_table_in_tx,
    sqlite_ensure_table_tx,
    sqlite_introspect_table, sqlite_read_table_revs, EnsuredTableSpec,
};
use crate::sqlite_util::{
    classify_sqlite_path, ensure_sqlite_parent_dir, is_sqlite_busy, retry_if, retry_sqlite_busy,
    sq, sqlite_read_pool_size, sqlite_reader_pragma_sql, sqlite_wal_init_sql, SqlitePathKind,
    SQLITE_BUSY_TIMEOUT_MS,
};
use impromptu_core::lock_or_recover;
use rusqlite::{
    params, params_from_iter, types::Value as Sv, Connection, ErrorCode, OpenFlags,
    OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Condvar, Mutex, Once, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::time::Duration;

fn rw_read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

fn rw_write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

const SCHEMA_SQL: &str = "PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS nodes (id TEXT PRIMARY KEY, tags TEXT NOT NULL DEFAULT '[]', owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS idx_nodes_owner_v3 ON nodes(owner, deleted, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_nodes_active_updated ON nodes(updated_at DESC, id ASC) WHERE deleted = 0;
CREATE TABLE IF NOT EXISTS node_tag_index (tag TEXT NOT NULL, node_id TEXT NOT NULL, source TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (tag, node_id));
CREATE INDEX IF NOT EXISTS idx_node_tag_index_node ON node_tag_index(node_id);
CREATE INDEX IF NOT EXISTS idx_node_tag_index_node_tag ON node_tag_index(node_id, tag);
CREATE INDEX IF NOT EXISTS idx_node_tag_index_feed ON node_tag_index(tag, created_at DESC, node_id DESC);
CREATE TABLE IF NOT EXISTS edges (src TEXT NOT NULL, dst TEXT NOT NULL, kind TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, PRIMARY KEY (src, dst, kind));
CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL, client_op_id TEXT);
CREATE TABLE IF NOT EXISTS store_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT OR IGNORE INTO store_meta (key, value) VALUES ('after_cursor', '0');
INSERT OR IGNORE INTO store_meta (key, value) VALUES ('events_floor_seq', '0');
INSERT OR IGNORE INTO store_meta (key, value) VALUES ('schema_version', '1');
CREATE TABLE IF NOT EXISTS op_dedupe (caller TEXT NOT NULL, client_op_id TEXT NOT NULL, request_hash TEXT NOT NULL, status TEXT NOT NULL, seq INTEGER, outcome_json TEXT, error TEXT, boot_id TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, lease_expires_at_ms INTEGER, PRIMARY KEY (caller, client_op_id));
CREATE INDEX IF NOT EXISTS idx_op_dedupe_created_at ON op_dedupe(created_at ASC, caller ASC, client_op_id ASC);
DROP INDEX IF EXISTS idx_events_target_seq;
DROP INDEX IF EXISTS idx_events_kind_seq;";
const NODE_COLS: &str = "id,tags,owner,body,version,updated_at,deleted";
const SPARSE_NODES_DRIVE_LIMIT: usize = 512;
const SPARSE_ANY_TAGS_DRIVE_LIMIT: usize = 512;
const SPARSE_TAG_PAGE_ALWAYS_DRIVE: usize = 512;
const SPARSE_TAG_PAGE_DRIVE_LIMIT: usize = 4096;
pub(crate) fn csq<E: std::fmt::Display>(op: &'static str) -> impl FnOnce(E) -> CommitError {
    move |e| CommitError::Backend(sq(op)(e))
}
fn enc_val(v: &Value, lbl: &str) -> Result<String, CommitError> {
    serde_json::to_string(v).map_err(|e| CommitError::Validation(format!("{lbl}: {e}")))
}
pub(crate) fn u64_col(r: &Row<'_>, i: usize) -> rusqlite::Result<u64> {
    Ok(r.get::<_, i64>(i)?.max(0) as u64)
}
fn sq_row<T>(res: Result<T, String>) -> rusqlite::Result<T> {
    res.map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into())
    })
}
pub(crate) fn row_to_node(r: &Row<'_>) -> rusqlite::Result<Node> {
    sq_row(build_node((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get::<_, i64>(6)? != 0,
    )))
}
pub(crate) fn row_to_edge(r: &Row<'_>) -> rusqlite::Result<Edge> {
    Ok(Edge { src: r.get(0)?, dst: r.get(1)?, kind: r.get(2)?, created_at: r.get(3)? })
}
pub(crate) fn row_to_event(r: &Row<'_>) -> rusqlite::Result<StoreEvent> {
    sq_row(build_event_with_op_id((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    )))
}
fn push_eq(sql: &mut String, args: &mut Vec<Sv>, col: &str, v: Option<&str>) {
    if let Some(v) = v.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(Sv::Text(v.into()));
        sql.push_str(&format!(" AND {col} = ?{}", args.len()));
    }
}
fn query_rows<T>(
    c: &Connection,
    sql: &str,
    args: Vec<Sv>,
    lbl: &'static str,
    map: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    c.prepare_cached(sql)
        .map_err(sq(lbl))?
        .query_map(params_from_iter(args), map)
        .map_err(sq(lbl))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sq(lbl))
}
fn push_text_in(args: &mut Vec<Sv>, vals: &[String]) -> String {
    let mut ph = String::with_capacity(vals.len() * 4);
    for (i, v) in vals.iter().enumerate() {
        if i > 0 {
            ph.push(',');
        }
        args.push(Sv::Text(v.clone()));
        ph.push_str(&format!("?{}", args.len()));
    }
    ph
}

fn count_tag_capped(c: &Connection, tag: &str, cap: usize) -> Result<usize, String> {
    let mut stmt = c
        .prepare_cached(
            "SELECT COUNT(*) FROM (SELECT 1 FROM node_tag_index WHERE tag = ?1 LIMIT ?2)",
        )
        .map_err(sq("count_tag_capped"))?;
    let n: i64 = stmt
        .query_row(params![tag, (cap.saturating_add(1)) as i64], |r| r.get(0))
        .map_err(sq("count_tag_capped"))?;
    Ok(n.max(0) as usize)
}

fn append_tag_set_match(
    sql: &mut String,
    args: &mut Vec<Sv>,
    alias: &str,
    node_expr: &str,
    tags: &[String],
) {
    if tags.len() == 1 {
        args.push(Sv::Text(tags[0].clone()));
        sql.push_str(&format!(
            "EXISTS (SELECT 1 FROM node_tag_index {alias} WHERE {alias}.tag = ?{} AND {alias}.node_id = {node_expr})",
            args.len()
        ));
    } else {
        // Unary `+` keeps SQLite on a single covering-index seek over `idx_node_tag_index_node_tag`
        // by `node_id` instead of probing once per excluded tag in the `IN` list.
        let ph = push_text_in(args, tags);
        sql.push_str(&format!(
            "EXISTS (SELECT 1 FROM node_tag_index {alias} WHERE {alias}.node_id = {node_expr} AND +{alias}.tag IN ({ph}))"
        ));
    }
}

fn append_tag_exclusion_sql(
    sql: &mut String,
    args: &mut Vec<Sv>,
    node_expr: &str,
    excl: &TagExclusion,
) {
    if !excl.exclude_tags.is_empty() {
        sql.push_str(" AND NOT ");
        append_tag_set_match(sql, args, "x", node_expr, &excl.exclude_tags);
    }
    if !excl.conditional_exclude_tags.is_empty() {
        if let Some(ref unless) = excl.unless_tag {
            args.push(Sv::Text(unless.clone()));
            let u_i = args.len();
            sql.push_str(&format!(
                " AND (EXISTS (SELECT 1 FROM node_tag_index u WHERE u.tag = ?{u_i} AND u.node_id = {node_expr}) OR NOT "
            ));
            append_tag_set_match(sql, args, "cx", node_expr, &excl.conditional_exclude_tags);
            sql.push(')');
        } else {
            sql.push_str(" AND NOT ");
            append_tag_set_match(sql, args, "cx", node_expr, &excl.conditional_exclude_tags);
        }
    }
}

fn append_out_edge_exclusions_sql(
    sql: &mut String,
    args: &mut Vec<Sv>,
    node_expr: &str,
    excl_kinds: &[String],
    excl_tagged: &[OutEdgeTargetFilter],
) {
    // `'node:' < dst < 'node;'` (ASCII 58/59) matches every non-empty `node:<id>` handle using the
    // `edges` `(src, dst, kind)` primary-key range scan.
    if !excl_kinds.is_empty() {
        let kph = push_text_in(args, excl_kinds);
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.src = {node_expr} AND e.dst > 'node:' AND e.dst < 'node;' AND e.dst != 'node:' || {node_expr} AND +e.kind IN ({kph}) AND EXISTS (SELECT 1 FROM nodes p WHERE p.id = substr(e.dst, 6) AND p.deleted = 0))"
        ));
    }
    for f in excl_tagged {
        if f.kinds.is_empty() || f.target_any_tags.is_empty() {
            continue;
        }
        let kph = push_text_in(args, &f.kinds);
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.src = {node_expr} AND e.dst > 'node:' AND e.dst < 'node;' AND e.dst != 'node:' || {node_expr} AND +e.kind IN ({kph}) AND "
        ));
        append_tag_set_match(sql, args, "pt", "substr(e.dst, 6)", &f.target_any_tags);
        if !f.target_exclude_tags.is_empty() {
            sql.push_str(" AND NOT ");
            append_tag_set_match(sql, args, "px", "substr(e.dst, 6)", &f.target_exclude_tags);
        }
        sql.push(')');
    }
}

fn sqlite_load_node(c: &Connection, id: &str) -> Result<Option<Node>, String> {
    let mut stmt = c
        .prepare_cached(
            "SELECT id,tags,owner,body,version,updated_at,deleted FROM nodes WHERE id=?1 AND deleted=0",
        )
        .map_err(sq("load_node"))?;
    stmt.query_row(params![id], row_to_node).optional().map_err(sq("load_node"))
}

fn sqlite_load_tag_entries(c: &Connection, id: &str) -> Result<Vec<NodeTagEntry>, String> {
    query_rows(
        c,
        "SELECT tag, node_id, source, created_at FROM node_tag_index WHERE node_id = ?1 ORDER BY created_at DESC, node_id DESC, tag ASC",
        vec![Sv::Text(id.to_string())],
        "load_tag_entries",
        |r| {
            Ok(NodeTagEntry {
                tag: r.get(0)?,
                node_id: r.get(1)?,
                source: r.get(2)?,
                created_at: r.get(3)?,
            })
        },
    )
}

fn sqlite_has_nested_incoming(
    c: &Connection,
    root_id: &str,
    kinds: &[String],
) -> Result<bool, String> {
    let mut args = vec![Sv::Text(format!("node:{root_id}")), Sv::Text(root_id.to_string())];
    let k1 = push_text_in(&mut args, kinds);
    let k2 = push_text_in(&mut args, kinds);
    let sql = format!(
        "SELECT 1 FROM edges e1 JOIN edges e2 ON e2.dst = 'node:' || e1.src \
         WHERE e1.dst = ?1 AND e1.src != ?2 AND e1.kind IN ({k1}) \
         AND e2.kind IN ({k2}) AND e2.src != e1.src LIMIT 1"
    );
    let mut stmt = c.prepare_cached(&sql).map_err(sq("has_nested_incoming"))?;
    let hit: Option<i64> =
        stmt.query_row(params_from_iter(args), |r| r.get(0)).optional().map_err(sq("has_nested_incoming"))?;
    Ok(hit.is_some())
}

fn sqlite_collect_incoming_edges_bfs(
    c: &Connection,
    root_id: &str,
    kinds: &[String],
    excl: &TagExclusion,
    max_nodes: usize,
) -> Result<Vec<Edge>, String> {
    let mut base_args: Vec<Sv> = vec![Sv::Null, Sv::Null];
    let kph = push_text_in(&mut base_args, kinds);
    let mut sql = format!(
        "SELECT e.src, e.dst, e.kind, e.created_at FROM edges e \
         WHERE e.dst = ?1 AND e.src != ?2 AND e.kind IN ({kph})"
    );
    append_tag_exclusion_sql(&mut sql, &mut base_args, "e.src", excl);
    sql.push_str(
        " AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = e.src AND n.deleted = 0) \
          ORDER BY e.created_at ASC, e.src ASC, e.kind ASC",
    );
    let mut stmt = c.prepare_cached(&sql).map_err(sq("incoming_bfs"))?;
    let mut visited = HashSet::new();
    visited.insert(root_id.to_string());
    let mut queue = VecDeque::new();
    queue.push_back(root_id.to_string());
    let mut out = Vec::new();
    while let Some(target_id) = queue.pop_front() {
        if out.len() >= max_nodes {
            break;
        }
        base_args[0] = Sv::Text(format!("node:{target_id}"));
        base_args[1] = Sv::Text(target_id);
        let rows = stmt
            .query_map(params_from_iter(base_args.iter()), row_to_edge)
            .map_err(sq("incoming_bfs"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sq("incoming_bfs"))?;
        for e in rows {
            if !visited.insert(e.src.clone()) {
                continue;
            }
            queue.push_back(e.src.clone());
            out.push(e);
            if out.len() >= max_nodes {
                break;
            }
        }
    }
    Ok(out)
}

fn sqlite_incoming_summary(
    c: &Connection,
    root_id: &str,
    kinds: &[String],
    excl: &TagExclusion,
    max_owners: usize,
    max_desc: usize,
) -> Result<Option<IncomingSummary>, String> {
    if kinds.is_empty() {
        return Ok(None);
    }
    let dst = format!("node:{root_id}");
    let has_any: Option<i64> = c
        .prepare_cached("SELECT 1 FROM edges WHERE dst = ?1 LIMIT 1")
        .map_err(sq("incoming_any"))?
        .query_row(params![&dst], |r| r.get(0))
        .optional()
        .map_err(sq("incoming_any"))?;
    if has_any.is_none() {
        return Ok(None);
    }
    if sqlite_has_nested_incoming(c, root_id, kinds)? {
        let mut edges = sqlite_collect_incoming_edges_bfs(c, root_id, kinds, excl, max_desc)?;
        if edges.is_empty() {
            return Ok(None);
        }
        edges.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.src.cmp(&b.src)));
        let mut owners = Vec::new();
        if max_owners > 0 {
            let mut owner_stmt = c
                .prepare_cached("SELECT owner FROM nodes WHERE id = ?1 AND deleted = 0")
                .map_err(sq("incoming_owner"))?;
            for e in &edges {
                if owners.len() >= max_owners {
                    break;
                }
                if let Some(owner) = owner_stmt
                    .query_row(params![&e.src], |r| r.get::<_, String>(0))
                    .optional()
                    .map_err(sq("incoming_owner"))?
                {
                    if !owner.is_empty() && !owners.contains(&owner) {
                        owners.push(owner);
                    }
                }
            }
        }
        let last = edges.last().map(|e| (e.created_at, e.src.clone()));
        return Ok(Some(IncomingSummary {
            count: edges.len(),
            last_created_at: last.as_ref().map(|(ts, _)| *ts),
            last_id: last.map(|(_, id)| id),
            owners,
        }));
    }

    let mut cnt_args = vec![Sv::Text(dst.clone()), Sv::Text(root_id.to_string())];
    let kph = push_text_in(&mut cnt_args, kinds);
    let mut cnt_sql = format!(
        "SELECT COUNT(DISTINCT e.src) FROM edges e \
         WHERE e.dst = ?1 AND e.src != ?2 AND e.kind IN ({kph})"
    );
    append_tag_exclusion_sql(&mut cnt_sql, &mut cnt_args, "e.src", excl);
    cnt_sql.push_str(" AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = e.src AND n.deleted = 0)");
    let count: i64 = c
        .prepare_cached(&cnt_sql)
        .map_err(sq("incoming_count"))?
        .query_row(params_from_iter(cnt_args), |r| r.get(0))
        .map_err(sq("incoming_count"))?;
    if count <= 0 {
        return Ok(None);
    }

    let mut last_args = vec![Sv::Text(dst.clone()), Sv::Text(root_id.to_string())];
    let lk = push_text_in(&mut last_args, kinds);
    let mut last_sql = format!(
        "SELECT e.created_at, e.src FROM edges e \
         WHERE e.dst = ?1 AND e.src != ?2 AND +e.kind IN ({lk})"
    );
    append_tag_exclusion_sql(&mut last_sql, &mut last_args, "e.src", excl);
    let dk = push_text_in(&mut last_args, kinds);
    last_sql.push_str(&format!(
        " AND NOT EXISTS (SELECT 1 FROM edges ep WHERE ep.src = e.src AND ep.dst = e.dst AND +ep.kind IN ({dk}) \
          AND (ep.created_at < e.created_at OR (ep.created_at = e.created_at AND ep.kind < e.kind))) \
          AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = e.src AND n.deleted = 0) \
          ORDER BY e.created_at DESC, e.src DESC LIMIT 1"
    ));
    let last: Option<(i64, String)> = c
        .prepare_cached(&last_sql)
        .map_err(sq("incoming_last"))?
        .query_row(params_from_iter(last_args), |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(sq("incoming_last"))?;

    let mut owners = Vec::new();
    if max_owners > 0 {
        let mut ow_args = vec![Sv::Text(dst), Sv::Text(root_id.to_string())];
        let ok = push_text_in(&mut ow_args, kinds);
        let mut ow_sql = format!(
            "SELECT n.owner FROM edges e \
             JOIN nodes n ON n.id = e.src AND n.deleted = 0 \
             WHERE e.dst = ?1 AND e.src != ?2 AND +e.kind IN ({ok})"
        );
        append_tag_exclusion_sql(&mut ow_sql, &mut ow_args, "e.src", excl);
        ow_args.push(Sv::Integer(max_desc as i64));
        ow_sql.push_str(&format!(
            " ORDER BY e.created_at ASC, e.src ASC LIMIT ?{}",
            ow_args.len()
        ));
        let mut stmt = c.prepare_cached(&ow_sql).map_err(sq("incoming_owners"))?;
        let mut rows = stmt.query(params_from_iter(ow_args)).map_err(sq("incoming_owners"))?;
        while let Some(row) = rows.next().map_err(sq("incoming_owners"))? {
            let owner: String = row.get(0).map_err(sq("incoming_owners"))?;
            if !owner.is_empty() && !owners.contains(&owner) {
                owners.push(owner);
                if owners.len() >= max_owners {
                    break;
                }
            }
        }
    }
    Ok(Some(IncomingSummary {
        count: count as usize,
        last_created_at: last.as_ref().map(|(ts, _)| *ts),
        last_id: last.map(|(_, id)| id),
        owners,
    }))
}

fn sqlite_query_tagged_page(
    c: &Connection,
    req: &TaggedPageQuery,
) -> Result<TaggedPageResult, String> {
    let (mut cur_ts, mut cur_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    let tag = normalize_tag(&req.tag)?;
    let mut req_tags = normalize_tag_filter(&req.require_tags)?;
    req_tags.retain(|t| t != &tag);
    let excl = req.exclusion.normalized()?;
    if excl.exclude_tags.iter().any(|t| t == &tag || req_tags.contains(t)) {
        return Ok(TaggedPageResult { exhausted: true, ..Default::default() });
    }
    let excl_kinds = normalize_edge_kinds(&req.exclude_out_edge_kinds)?;
    let excl_tagged: Vec<OutEdgeTargetFilter> = req
        .exclude_out_edge_to_tagged
        .iter()
        .map(OutEdgeTargetFilter::normalized)
        .collect::<Result<_, _>>()?;
    let lim = req.limit.unwrap_or(100).clamp(1, 500);
    let want = lim + 1;

    if count_tag_capped(c, &tag, 0)? == 0 {
        return Ok(TaggedPageResult { exhausted: true, ..Default::default() });
    }
    let mut driven_req_idx: Option<usize> = None;
    if !req_tags.is_empty() {
        let mut best: Option<(usize, usize)> = None;
        for (i, rt) in req_tags.iter().enumerate() {
            let cnt = count_tag_capped(c, rt, SPARSE_TAG_PAGE_DRIVE_LIMIT)?;
            if cnt == 0 {
                return Ok(TaggedPageResult { exhausted: true, ..Default::default() });
            }
            if cnt <= SPARSE_TAG_PAGE_DRIVE_LIMIT && best.is_none_or(|(_, bc)| cnt < bc) {
                best = Some((i, cnt));
            }
        }
        if let Some((i, cnt)) = best {
            if cnt <= SPARSE_TAG_PAGE_ALWAYS_DRIVE
                || count_tag_capped(c, &tag, cnt.saturating_mul(2))? > cnt.saturating_mul(2)
            {
                driven_req_idx = Some(i);
            }
        }
    }

    let run_slice = |eq_ts: Option<(i64, &str)>,
                     lt_ts: Option<i64>,
                     combined_cur: Option<(i64, Option<&str>)>,
                     take: usize|
     -> Result<Vec<(i64, String)>, String> {
        let mut args: Vec<Sv> = Vec::new();
        let mut sql = if let Some(idx) = driven_req_idx {
            args.push(Sv::Text(tag.clone()));
            let p_i = args.len();
            args.push(Sv::Text(req_tags[idx].clone()));
            let d_i = args.len();
            format!(
                "SELECT m.created_at, m.node_id FROM node_tag_index d \
                 CROSS JOIN node_tag_index m ON m.tag = ?{p_i} AND m.node_id = d.node_id \
                 WHERE d.tag = ?{d_i}"
            )
        } else {
            args.push(Sv::Text(tag.clone()));
            format!(
                "SELECT m.created_at, m.node_id FROM node_tag_index m WHERE m.tag = ?{}",
                args.len()
            )
        };
        if let Some((ts, bid)) = eq_ts {
            args.push(Sv::Integer(ts));
            let ts_i = args.len();
            args.push(Sv::Text(bid.to_string()));
            let bid_i = args.len();
            sql.push_str(&format!(" AND m.created_at = ?{ts_i} AND m.node_id < ?{bid_i}"));
        } else if let Some(ts) = lt_ts {
            args.push(Sv::Integer(ts));
            sql.push_str(&format!(" AND m.created_at < ?{}", args.len()));
        } else if let Some((ts, bid)) = combined_cur {
            args.push(Sv::Integer(ts));
            let ts_i = args.len();
            if let Some(bid) = bid {
                args.push(Sv::Text(bid.to_string()));
                let bid_i = args.len();
                sql.push_str(&format!(
                    " AND (m.created_at < ?{ts_i} OR (m.created_at = ?{ts_i} AND m.node_id < ?{bid_i}))"
                ));
            } else {
                sql.push_str(&format!(" AND m.created_at < ?{ts_i}"));
            }
        }
        for (i, rt) in req_tags.iter().enumerate() {
            if driven_req_idx == Some(i) {
                continue;
            }
            args.push(Sv::Text(rt.clone()));
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM node_tag_index r WHERE r.tag = ?{} AND r.node_id = m.node_id)",
                args.len()
            ));
        }
        append_tag_exclusion_sql(&mut sql, &mut args, "m.node_id", &excl);
        append_out_edge_exclusions_sql(&mut sql, &mut args, "m.node_id", &excl_kinds, &excl_tagged);
        args.push(Sv::Integer(take as i64));
        sql.push_str(&format!(
            " ORDER BY m.created_at DESC, m.node_id DESC LIMIT ?{}",
            args.len()
        ));
        query_rows(c, &sql, args, "tagged_page", |r| Ok((r.get(0)?, r.get(1)?)))
    };

    let mut picked: Vec<(i64, Node)> = Vec::with_capacity(want);
    let mut stream_exhausted = false;
    while picked.len() < want && !stream_exhausted {
        let need = want - picked.len();
        let rows = if driven_req_idx.is_some() {
            let cur = cur_ts.map(|ts| (ts, cur_id.as_deref()));
            run_slice(None, None, cur, need)?
        } else {
            match (cur_ts, cur_id.as_deref()) {
                (Some(ts), Some(bid)) => {
                    let mut r = run_slice(Some((ts, bid)), None, None, need)?;
                    if r.len() < need {
                        r.extend(run_slice(None, Some(ts), None, need - r.len())?);
                    }
                    r
                }
                (Some(ts), None) => run_slice(None, Some(ts), None, need)?,
                (None, _) => run_slice(None, None, None, need)?,
            }
        };
        if rows.len() < need {
            stream_exhausted = true;
        }
        let Some(last) = rows.last() else { break };
        cur_ts = Some(last.0);
        cur_id = Some(last.1.clone());
        for (ts, nid) in rows {
            if let Some(node) = sqlite_load_node(c, &nid)? {
                picked.push((ts, node));
            }
        }
    }

    let exhausted = picked.len() <= lim && stream_exhausted;
    if picked.len() > lim {
        picked.truncate(lim);
    }
    let next_before_ts = picked.last().map(|(ts, _)| *ts);
    let next_before_id = picked.last().map(|(_, n)| n.id.clone());
    let summary_spec = match &req.incoming_summary {
        Some(s) => Some((
            normalize_edge_kinds(&s.edge_kinds)?,
            s.exclusion.normalized()?,
            s.max_owners.min(16),
            s.max_descendants.unwrap_or(2000).clamp(1, 10_000),
        )),
        None => None,
    };
    let mut items = Vec::with_capacity(picked.len());
    for (created_at, node) in picked {
        let out_edges = if req.include_out_edges {
            query_rows(
                c,
                "SELECT src,dst,kind,created_at FROM edges WHERE src = ?1 ORDER BY created_at ASC, src ASC, dst ASC, kind ASC",
                vec![Sv::Text(node.id.clone())],
                "tagged_page_edges",
                row_to_edge,
            )?
        } else {
            Vec::new()
        };
        let tag_entries = if req.include_tag_entries {
            sqlite_load_tag_entries(c, &node.id)?
        } else {
            Vec::new()
        };
        let incoming_summary = match &summary_spec {
            Some((kinds, s_excl, max_owners, max_desc)) => {
                sqlite_incoming_summary(c, &node.id, kinds, s_excl, *max_owners, *max_desc)?
            }
            None => None,
        };
        items.push(TaggedPageItem { created_at, node, out_edges, tag_entries, incoming_summary });
    }
    Ok(TaggedPageResult { items, exhausted, next_before_ts, next_before_id })
}

fn sqlite_query_incoming_tree(
    c: &Connection,
    req: &IncomingTreeQuery,
) -> Result<IncomingTreeResult, String> {
    let root_id = validate_id("root id", &req.root_id)?.to_string();
    let kinds = normalize_edge_kinds(&req.edge_kinds)?;
    let excl = req.exclusion.normalized()?;
    let (before_ts, before_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    let lim = req.limit.unwrap_or(100).clamp(1, 500);
    let max_nodes = req.max_nodes.unwrap_or(2000).clamp(1, 10_000);

    let (page_edges, has_more) = if kinds.is_empty() {
        (Vec::new(), false)
    } else if sqlite_has_nested_incoming(c, &root_id, &kinds)? {
        let mut all = sqlite_collect_incoming_edges_bfs(c, &root_id, &kinds, &excl, max_nodes)?;
        all.retain(|e| is_before_page_cursor(e.created_at, &e.src, before_ts, before_id.as_deref()));
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.src.cmp(&b.src)));
        let more = all.len() > lim;
        let start = all.len().saturating_sub(lim);
        (all.drain(start..).collect(), more)
    } else {
        let dst = format!("node:{root_id}");
        let run_slice = |eq_ts: Option<(i64, &str)>,
                         lt_ts: Option<i64>,
                         take: usize|
         -> Result<Vec<Edge>, String> {
            let mut args = vec![Sv::Text(dst.clone()), Sv::Text(root_id.clone())];
            let kph = push_text_in(&mut args, &kinds);
            let mut sql = format!(
                "SELECT e.src, e.dst, e.kind, e.created_at FROM edges e \
                 WHERE e.dst = ?1 AND e.src != ?2 AND +e.kind IN ({kph})"
            );
            if let Some((ts, bid)) = eq_ts {
                args.push(Sv::Integer(ts));
                let ts_i = args.len();
                args.push(Sv::Text(bid.to_string()));
                let bid_i = args.len();
                sql.push_str(&format!(" AND e.created_at = ?{ts_i} AND e.src < ?{bid_i}"));
            } else if let Some(ts) = lt_ts {
                args.push(Sv::Integer(ts));
                sql.push_str(&format!(" AND e.created_at < ?{}", args.len()));
            }
            append_tag_exclusion_sql(&mut sql, &mut args, "e.src", &excl);
            let dk = push_text_in(&mut args, &kinds);
            sql.push_str(&format!(
                " AND NOT EXISTS (SELECT 1 FROM edges ep WHERE ep.src = e.src AND ep.dst = e.dst AND +ep.kind IN ({dk}) \
                  AND (ep.created_at < e.created_at OR (ep.created_at = e.created_at AND ep.kind < e.kind))) \
                  AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = e.src AND n.deleted = 0)"
            ));
            args.push(Sv::Integer(take as i64));
            sql.push_str(&format!(
                " ORDER BY e.created_at DESC, e.src DESC, e.kind ASC LIMIT ?{}",
                args.len()
            ));
            query_rows(c, &sql, args, "incoming_tree_flat", row_to_edge)
        };
        let want = lim + 1;
        let mut desc = match (before_ts, before_id.as_deref()) {
            (Some(ts), Some(bid)) => {
                let mut r = run_slice(Some((ts, bid)), None, want)?;
                if r.len() < want {
                    r.extend(run_slice(None, Some(ts), want - r.len())?);
                }
                r
            }
            (Some(ts), None) => run_slice(None, Some(ts), want)?,
            (None, _) => run_slice(None, None, want)?,
        };
        let more = desc.len() > lim;
        if more {
            desc.truncate(lim);
        }
        desc.reverse();
        (desc, more)
    };

    let mut items = Vec::with_capacity(page_edges.len());
    for edge in page_edges {
        if let Some(node) = sqlite_load_node(c, &edge.src)? {
            items.push(IncomingTreeItem { edge, node });
        }
    }
    let (next_before_ts, next_before_id) = if has_more {
        match items.first() {
            Some(first) => (Some(first.edge.created_at), Some(first.node.id.clone())),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let mut tag_entries = Vec::new();
    if req.include_tag_entries {
        tag_entries.extend(sqlite_load_tag_entries(c, &root_id)?);
        for it in &items {
            tag_entries.extend(sqlite_load_tag_entries(c, &it.node.id)?);
        }
    }
    Ok(IncomingTreeResult { items, has_more, next_before_ts, next_before_id, tag_entries })
}

pub(crate) fn query_events_since(
    c: &Connection,
    since: u64,
    limit: usize,
) -> Result<Vec<StoreEvent>, String> {
    query_rows(
        c,
        "SELECT seq,kind,actor,target,payload,created_at,client_op_id FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        vec![Sv::Integer(since.min(i64::MAX as u64) as i64), Sv::Integer(limit as i64)],
        "events_since",
        row_to_event,
    )
}
const INLINE_EVENT_TARGETS_LIMIT: usize = 16;
pub(crate) fn query_events_filtered(
    c: &Connection,
    query: &EventQuery,
) -> Result<Vec<StoreEvent>, String> {
    query.validate()?;
    if query.is_empty_range() {
        return Ok(Vec::new());
    }
    let payload_expr = if query.omit_payload_body {
        "CASE WHEN json_valid(payload) THEN json_remove(payload, '$.body') ELSE payload END"
    } else {
        "payload"
    };
    let mut args = vec![Sv::Integer(query.since_seq.min(i64::MAX as u64) as i64)];
    let mut sql = format!(
        "SELECT seq,kind,actor,target,{payload_expr},created_at,client_op_id \
         FROM events WHERE seq > ?1"
    );
    if let Some(max_seq) = query.max_seq {
        args.push(Sv::Integer(max_seq.min(i64::MAX as u64) as i64));
        sql.push_str(&format!(" AND seq <= ?{}", args.len()));
    }
    // Place `kind`/`target` predicates before `created_at` so SQLite skips reading
    // `payload` overflow pages on non-matching rows (`payload` precedes `created_at`).
    if !query.any_of.is_empty() {
        let mut clauses = Vec::with_capacity(query.any_of.len());
        for clause in &query.any_of {
            let mut parts = Vec::new();
            if !clause.kinds.is_empty() {
                let mut ph = Vec::with_capacity(clause.kinds.len());
                for k in &clause.kinds {
                    args.push(Sv::Text(k.clone()));
                    ph.push(format!("?{}", args.len()));
                }
                parts.push(format!("kind IN ({})", ph.join(",")));
            }
            if !clause.targets.is_empty() {
                if clause.targets.len() <= INLINE_EVENT_TARGETS_LIMIT {
                    let mut ph = Vec::with_capacity(clause.targets.len());
                    for t in &clause.targets {
                        args.push(Sv::Text(t.clone()));
                        ph.push(format!("?{}", args.len()));
                    }
                    parts.push(format!("target IN ({})", ph.join(",")));
                } else {
                    let encoded = serde_json::to_string(&clause.targets)
                        .map_err(|e| format!("encode EventQuery targets: {e}"))?;
                    args.push(Sv::Text(encoded));
                    parts.push(format!(
                        "target IN (SELECT value FROM json_each(?{}))",
                        args.len()
                    ));
                }
            }
            if let Some(ref pk) = clause.payload_kind {
                args.push(Sv::Text(pk.clone()));
                parts.push(format!(
                    "CASE WHEN json_valid(payload) AND json_type(payload, '$.kind') = 'text' \
                     THEN json_extract(payload, '$.kind') END = ?{}",
                    args.len()
                ));
            }
            if let Some(min_ts) = clause.min_created_at {
                args.push(Sv::Integer(min_ts));
                parts.push(format!("created_at >= ?{}", args.len()));
            }
            if parts.is_empty() {
                clauses.push("1=1".to_string());
            } else {
                clauses.push(format!("({})", parts.join(" AND ")));
            }
        }
        sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
    }
    if let Some(min_ts) = query.min_created_at {
        args.push(Sv::Integer(min_ts));
        sql.push_str(&format!(" AND created_at >= ?{}", args.len()));
    }
    if let Some(max_ts) = query.max_created_at {
        args.push(Sv::Integer(max_ts));
        sql.push_str(&format!(" AND created_at <= ?{}", args.len()));
    }
    let dir = if query.descending { "DESC" } else { "ASC" };
    args.push(Sv::Integer(query.clamped_limit() as i64));
    sql.push_str(&format!(" ORDER BY seq {dir} LIMIT ?{}", args.len()));
    query_rows(c, &sql, args, "events_query", row_to_event)
}
pub(crate) fn read_meta_u64_conn(c: &Connection, key: &'static str, default: u64) -> Result<u64, String> {
    let raw: Option<String> = c
        .query_row("SELECT value FROM store_meta WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .map_err(sq(key))?;
    Ok(raw.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(default))
}
fn read_schema_version_conn(c: &Connection) -> Result<u64, String> {
    read_meta_u64_conn(c, "schema_version", 1)
}
fn advance_meta_u64_conn(c: &Connection, key: &'static str, target: u64) -> Result<u64, String> {
    let clamped = target.min(i64::MAX as u64) as i64;
    c.execute(
        "INSERT INTO store_meta (key, value) VALUES (?1, CAST(?2 AS TEXT)) \
         ON CONFLICT(key) DO UPDATE SET value = CAST(MAX(CAST(store_meta.value AS INTEGER), ?2) AS TEXT)",
        params![key, clamped],
    )
    .map_err(sq(key))?;
    read_meta_u64_conn(c, key, 0)
}
pub(crate) fn bump_schema_version_conn(c: &Connection) -> Result<u64, String> {
    let next = read_schema_version_conn(c)?.saturating_add(1);
    advance_meta_u64_conn(c, "schema_version", next)
}
fn parse_meta_u64(raw: Option<String>, default: u64) -> u64 {
    raw.and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&v| v >= 0)
        .map(|v| v as u64)
        .unwrap_or(default)
}
fn query_head_seq(c: &Connection) -> Result<u64, String> {
    // Evaluate `MAX(events.seq)` and `events_floor_seq` in a single SQL statement so SQLite takes
    // one atomic WAL read snapshot even outside an explicit transaction (preventing a concurrent
    // prune from observing `floor = 0` alongside post-prune `MAX(seq) = 0`).
    let (max_ev, floor_raw): (u64, Option<String>) = c
        .query_row(
            "SELECT \
                 COALESCE((SELECT MAX(seq) FROM events), 0), \
                 (SELECT value FROM store_meta WHERE key = 'events_floor_seq')",
            [],
            |r| Ok((u64_col(r, 0)?, r.get(1)?)),
        )
        .map_err(sq("head_seq"))?;
    Ok(max_ev.max(parse_meta_u64(floor_raw, 0)))
}
pub(crate) fn read_sync_meta_conn(c: &Connection) -> Result<StoreSyncMeta, String> {
    // Single-statement read so `(store_uid, schema_version, events_floor_seq, head_seq)` always
    // come from one consistent WAL read mark.
    let (uid_raw, schema_raw, floor_raw, max_ev): (
        Option<String>,
        Option<String>,
        Option<String>,
        u64,
    ) = c
        .query_row(
            "SELECT \
                 (SELECT value FROM store_meta WHERE key = 'store_uid'), \
                 (SELECT value FROM store_meta WHERE key = 'schema_version'), \
                 (SELECT value FROM store_meta WHERE key = 'events_floor_seq'), \
                 COALESCE((SELECT MAX(seq) FROM events), 0)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, u64_col(r, 3)?)),
        )
        .map_err(sq("sync_meta"))?;
    let store_uid = uid_raw.map(|s| s.trim().to_string()).unwrap_or_default();
    let schema_version = parse_meta_u64(schema_raw, 1).max(1);
    let events_floor_seq = parse_meta_u64(floor_raw, 0);
    Ok(StoreSyncMeta {
        store_uid,
        schema_version,
        head_seq: max_ev.max(events_floor_seq),
        events_floor_seq,
    })
}
fn is_sqlite_lock_err(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(i, _)
            if matches!(i.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) || is_sqlite_busy(&e.to_string())
}
fn table_columns(tx: &Transaction<'_>, table: &str) -> rusqlite::Result<Vec<String>> {
    tx.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect()
}

fn has_schema_obj(tx: &Transaction<'_>, kind: &str, name: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type=?1 AND name=?2)",
        params![kind, name],
        |r| r.get(0),
    )
}

fn resolve_tag_alias(raw: &str, aliases: &HashMap<String, String>) -> Option<String> {
    let mut cur = raw.trim().to_ascii_lowercase();
    if cur.is_empty() {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for _ in 0..16 {
        if !seen.insert(cur.clone()) {
            break;
        }
        match aliases.get(&cur) {
            Some(next) if !next.is_empty() && next != &cur => cur = next.clone(),
            _ => break,
        }
    }
    normalize_tag(&cur).ok()
}

fn canonicalize_legacy_human(raw: &str) -> String {
    let t = raw.trim();
    if t == "human" {
        DEFAULT_HUMAN_PRINCIPAL.to_string()
    } else {
        t.to_string()
    }
}

fn canonicalize_legacy_actor_id(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t == "human" {
        return Some(DEFAULT_HUMAN_PRINCIPAL.to_string());
    }
    if t.starts_with("human:") || t.starts_with("agent:") {
        return validate_id("actor id", t).ok().map(str::to_string);
    }
    let cand = format!("agent:{t}");
    validate_id("actor id", &cand).ok().map(str::to_string)
}

fn sync_node_tag_index_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    tags: &[String],
    source: &str,
    created_at: i64,
) -> rusqlite::Result<()> {
    if tags.is_empty() {
        tx.execute("DELETE FROM node_tag_index WHERE node_id = ?1", params![node_id])?;
        return Ok(());
    }
    let mut placeholders = String::new();
    let mut args: Vec<Sv> = Vec::with_capacity(tags.len() + 1);
    args.push(Sv::Text(node_id.to_string()));
    for (i, t) in tags.iter().enumerate() {
        if i > 0 {
            placeholders.push(',');
        }
        args.push(Sv::Text(t.clone()));
        placeholders.push_str(&format!("?{}", args.len()));
    }
    let del_sql =
        format!("DELETE FROM node_tag_index WHERE node_id = ?1 AND tag NOT IN ({placeholders})");
    tx.execute(&del_sql, params_from_iter(args))?;
    let mut ins = tx.prepare_cached(
        "INSERT OR IGNORE INTO node_tag_index (tag, node_id, source, created_at) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for t in tags {
        ins.execute(params![t, node_id, source, created_at])?;
    }
    Ok(())
}

fn migrate_edges_kind(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_kind = table_columns(&tx, "edges")?.iter().any(|col| col == "kind");
    if !has_kind {
        tx.execute_batch(
            "CREATE TABLE edges_v2 (src TEXT NOT NULL, dst TEXT NOT NULL, kind TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, PRIMARY KEY (src, dst, kind));
             INSERT INTO edges_v2 (src, dst, kind, created_at) SELECT src, dst, '', created_at FROM edges;
             DROP TABLE edges;
             ALTER TABLE edges_v2 RENAME TO edges;",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_edges_dst ON edges(dst, kind, src);
         CREATE INDEX IF NOT EXISTS idx_edges_dst_created ON edges(dst, created_at DESC, src DESC, kind);
         CREATE INDEX IF NOT EXISTS idx_edges_kind ON edges(kind, src, dst);",
    )?;
    tx.commit()
}

/// Idempotent transactional migration upgrading legacy v2 SQLite stores to the unified Wave 2
/// schema:
/// - `nodes.kind` + alias-resolved `node_tags` -> `nodes.tags` + `node_tag_index` (`deleted = 0`)
/// - `agents` rows -> actor `Node`s (`tags: ["actor", "agent"|"human", "role:*", ?"offline"]`) +
///   `working_on` `Edge`s
/// - bare `"human"` principal -> `"human:owner"`
/// - drops `idx_nodes_kind_deleted_updated`, `nodes.kind`, `v_agents`, `agents`, `node_tags`,
///   `edge_tags`, and `tags`
fn migrate_v3_tags_and_actors(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let node_cols = table_columns(&tx, "nodes")?;
    let has_tags_col = node_cols.iter().any(|c| c == "tags");
    let has_kind_col = node_cols.iter().any(|c| c == "kind");
    if !has_tags_col {
        tx.execute_batch("ALTER TABLE nodes ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS node_tag_index (tag TEXT NOT NULL, node_id TEXT NOT NULL, source TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (tag, node_id));
         CREATE INDEX IF NOT EXISTS idx_node_tag_index_node ON node_tag_index(node_id);
         CREATE INDEX IF NOT EXISTS idx_node_tag_index_node_tag ON node_tag_index(node_id, tag);
         CREATE INDEX IF NOT EXISTS idx_node_tag_index_feed ON node_tag_index(tag, created_at DESC, node_id DESC);
         CREATE TABLE IF NOT EXISTS store_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT OR IGNORE INTO store_meta (key, value) VALUES ('after_cursor', '0');",
    )?;

    let has_tags_tbl = has_schema_obj(&tx, "table", "tags")?;
    let has_node_tags_tbl = has_schema_obj(&tx, "table", "node_tags")?;
    let has_edge_tags_tbl = has_schema_obj(&tx, "table", "edge_tags")?;
    let has_agents_tbl = has_schema_obj(&tx, "table", "agents")?;
    let has_v_agents = has_schema_obj(&tx, "view", "v_agents")?;

    // 1. Load optional alias catalog from legacy `tags` table.
    let mut aliases: HashMap<String, String> = HashMap::new();
    if has_tags_tbl {
        let tcols = table_columns(&tx, "tags")?;
        if tcols.iter().any(|c| c == "tag") && tcols.iter().any(|c| c == "alias_of") {
            let mut st = tx.prepare("SELECT tag, alias_of FROM tags WHERE alias_of IS NOT NULL")?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let tag: String = r.get(0)?;
                let target: Option<String> = r.get(1)?;
                if let Some(target) = target {
                    let k = tag.trim().to_ascii_lowercase();
                    let v = target.trim().to_ascii_lowercase();
                    if !k.is_empty() && !v.is_empty() && k != v {
                        aliases.insert(k, v);
                    }
                }
            }
        }
    }

    // 2. Harvest legacy `node_tags` entries grouped by `node_id`.
    let mut legacy_node_tags: HashMap<String, Vec<(String, String, i64)>> = HashMap::new();
    if has_node_tags_tbl {
        let ntcols = table_columns(&tx, "node_tags")?;
        if ntcols.iter().any(|c| c == "node_id") && ntcols.iter().any(|c| c == "tag") {
            let src_expr =
                if ntcols.iter().any(|c| c == "source") { "COALESCE(source, '')" } else { "''" };
            let ts_expr = if ntcols.iter().any(|c| c == "created_at") {
                "COALESCE(created_at, 0)"
            } else if ntcols.iter().any(|c| c == "updated_at") {
                "COALESCE(updated_at, 0)"
            } else {
                "0"
            };
            let q = format!("SELECT node_id, tag, {src_expr}, {ts_expr} FROM node_tags");
            let mut st = tx.prepare(&q)?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let nid: String = r.get(0)?;
                let raw_tag: String = r.get(1)?;
                let raw_src: String = r.get(2)?;
                let ts: i64 = r.get(3)?;
                if let Some(canon) = resolve_tag_alias(&raw_tag, &aliases) {
                    legacy_node_tags.entry(nid).or_default().push((
                        canon,
                        canonicalize_legacy_human(&raw_src),
                        ts,
                    ));
                }
            }
        }
    }

    // 3. Migrate `nodes.kind` + `node_tags` -> `nodes.tags` + `node_tag_index`.
    if !has_tags_col || has_kind_col || has_node_tags_tbl || has_tags_tbl {
        let select_sql = if has_kind_col {
            "SELECT id, tags, kind, owner, updated_at, deleted FROM nodes"
        } else {
            "SELECT id, tags, '', owner, updated_at, deleted FROM nodes"
        };
        let rows_data: Vec<(String, String, String, String, i64, bool)> = {
            let mut st = tx.prepare(select_sql)?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, i64>(5)? != 0,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (id, tags_json, raw_kind, raw_owner, updated_at, deleted) in rows_data {
            let owner = canonicalize_legacy_human(&raw_owner);
            let mut tag_meta: std::collections::BTreeMap<String, (String, i64)> =
                std::collections::BTreeMap::new();
            if let Ok(existing) = serde_json::from_str::<Vec<String>>(&tags_json) {
                for t in existing {
                    if let Some(canon) = resolve_tag_alias(&t, &aliases) {
                        tag_meta.entry(canon).or_insert_with(|| (owner.clone(), updated_at));
                    }
                }
            }
            if let Some(canon_kind) = resolve_tag_alias(&raw_kind, &aliases) {
                tag_meta.entry(canon_kind).or_insert_with(|| (owner.clone(), updated_at));
            }
            if let Some(extra) = legacy_node_tags.remove(&id) {
                for (canon, src, ts) in extra {
                    let eff_src = if src.is_empty() { owner.clone() } else { src };
                    let eff_ts = if ts > 0 { ts } else { updated_at };
                    tag_meta
                        .entry(canon)
                        .and_modify(|cur| *cur = (eff_src.clone(), eff_ts))
                        .or_insert((eff_src, eff_ts));
                }
            }
            let merged_tags: Vec<String> = tag_meta.keys().cloned().collect();
            let enc_tags = serde_json::to_string(&merged_tags).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "UPDATE nodes SET tags = ?1, owner = ?2 WHERE id = ?3",
                params![&enc_tags, &owner, &id],
            )?;
            tx.execute("DELETE FROM node_tag_index WHERE node_id = ?1", params![&id])?;
            if !deleted {
                let mut ins = tx.prepare_cached(
                    "INSERT OR IGNORE INTO node_tag_index (tag, node_id, source, created_at) VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (tag, (src, ts)) in tag_meta {
                    ins.execute(params![&tag, &id, &src, ts])?;
                }
            }
        }
    }

    if has_kind_col {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_nodes_kind_deleted_updated;
             ALTER TABLE nodes DROP COLUMN kind;",
        )?;
    }

    // 4. Migrate legacy `agents` rows -> actor `Node`s + `working_on` `Edge`s.
    if has_agents_tbl {
        let acols = table_columns(&tx, "agents")?;
        let col_or = |name: &str, fallback: &str| {
            if acols.iter().any(|c| c == name) {
                name.to_string()
            } else {
                fallback.to_string()
            }
        };
        let q = format!(
            "SELECT id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM agents",
            col_or("handles", "'[]'"),
            col_or("role", "''"),
            col_or("working_on", "NULL"),
            col_or("current_node_id", "NULL"),
            col_or("spec", "'null'"),
            col_or("meta", "'{}'"),
            col_or("heartbeat_ms", "NULL"),
            col_or("offline", "0"),
            col_or("status", "''"),
            col_or("version", "1"),
            col_or("updated_at", "0"),
        );
        type LegacyAgentRow = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<i64>,
            i64,
            String,
            i64,
            i64,
        );
        let agent_rows: Vec<LegacyAgentRow> = {
            let mut st = tx.prepare(&q)?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    r.get(7)?,
                    r.get::<_, Option<i64>>(8)?.unwrap_or(0),
                    r.get::<_, Option<String>>(9)?.unwrap_or_default(),
                    r.get::<_, Option<i64>>(10)?.unwrap_or(1),
                    r.get::<_, Option<i64>>(11)?.unwrap_or(0),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        for (
            raw_id,
            handles_json,
            role_str,
            working_on,
            current_node_id,
            spec_json,
            meta_json,
            heartbeat_ms,
            offline_i,
            status_str,
            version,
            updated_at,
        ) in agent_rows
        {
            let Some(actor_id) = canonicalize_legacy_actor_id(&raw_id) else {
                continue;
            };
            let is_human = actor_id.starts_with("human:");
            let mut tags = vec![
                "actor".to_string(),
                if is_human { "human".to_string() } else { "agent".to_string() },
            ];
            if let Ok(hs) = serde_json::from_str::<Vec<String>>(&handles_json) {
                for h in hs {
                    let h = h.trim();
                    if let Some(r) = h.strip_prefix("role:") {
                        if let Ok(rt) = normalize_tag(&format!("role:{r}")) {
                            tags.push(rt);
                        }
                    }
                }
            }
            let r_trim = role_str.trim();
            if !r_trim.is_empty() {
                let cand = if r_trim.starts_with("role:") {
                    r_trim.to_string()
                } else {
                    format!("role:{r_trim}")
                };
                if let Ok(rt) = normalize_tag(&cand) {
                    tags.push(rt);
                }
            }
            if offline_i != 0 || status_str.trim().eq_ignore_ascii_case("offline") {
                tags.push("offline".to_string());
            }
            tags.sort();
            tags.dedup();

            let spec_val = serde_json::from_str::<Value>(&spec_json).ok().filter(|v| {
                !v.is_null() && !v.as_object().is_some_and(serde_json::Map::is_empty)
            });
            let meta_val = serde_json::from_str::<Value>(&meta_json)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}));
            let mut body_map = serde_json::Map::new();
            if let Some(sv) = spec_val {
                body_map.insert("spec".into(), sv);
            }
            if !meta_val.as_object().is_none_or(serde_json::Map::is_empty) {
                body_map.insert("meta".into(), meta_val);
            }
            if let Some(hb) = heartbeat_ms {
                body_map.insert("heartbeat_ms".into(), serde_json::json!(hb));
            }
            let body = Value::Object(body_map);
            let enc_body = serde_json::to_string(&body).unwrap_or_else(|_| "{}".into());
            let ver = version.max(1);
            let ts = updated_at.max(heartbeat_ms.unwrap_or(0));

            let existing_actor: Option<String> = tx
                .query_row(
                    "SELECT tags FROM nodes WHERE id = ?1 AND deleted = 0",
                    params![&actor_id],
                    |r| r.get(0),
                )
                .optional()?;
            let already_migrated = existing_actor
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .is_some_and(|ts| ts.iter().any(|t| t == "actor"));
            if !already_migrated {
                if let Some(prev) = existing_actor
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                {
                    for t in prev {
                        if let Ok(nt) = normalize_tag(&t) {
                            tags.push(nt);
                        }
                    }
                    tags.sort();
                    tags.dedup();
                }
                let enc_tags = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
                tx.execute(
                    "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
                     ON CONFLICT(id) DO UPDATE SET
                       tags = excluded.tags,
                       owner = excluded.owner,
                       body = excluded.body,
                       version = MAX(nodes.version, excluded.version),
                       updated_at = MAX(nodes.updated_at, excluded.updated_at),
                       deleted = 0",
                    params![&actor_id, &enc_tags, &actor_id, &enc_body, ver, ts],
                )?;
                sync_node_tag_index_tx(&tx, &actor_id, &tags, &actor_id, ts)?;
            }

            let target = working_on
                .or(current_node_id)
                .and_then(|s| opt_trimmed(Some(&s)));
            if let Some(tgt) = target {
                let raw_nid = tgt.strip_prefix("node:").unwrap_or(&tgt);
                if let Ok(valid_nid) = validate_id("working_on node id", raw_nid) {
                    let dst = Handle::Node(valid_nid.to_string()).as_str();
                    tx.execute(
                        "INSERT OR IGNORE INTO edges (src, dst, kind, created_at) VALUES (?1, ?2, 'working_on', ?3)",
                        params![&actor_id, &dst, ts],
                    )?;
                }
            }
        }
    }

    // 5. Drop deprecated legacy views and tables unconditionally.
    if has_v_agents {
        tx.execute_batch("DROP VIEW IF EXISTS v_agents;")?;
    }
    if has_agents_tbl {
        tx.execute_batch("DROP TABLE IF EXISTS agents;")?;
    }
    if has_node_tags_tbl {
        tx.execute_batch("DROP TABLE IF EXISTS node_tags;")?;
    }
    if has_edge_tags_tbl {
        tx.execute_batch("DROP TABLE IF EXISTS edge_tags;")?;
    }
    if has_tags_tbl {
        tx.execute_batch("DROP TABLE IF EXISTS tags;")?;
    }
    if has_schema_obj(&tx, "table", "_orm_tables")? {
        tx.execute(
            "DELETE FROM _orm_tables WHERE name IN ('agents', 'tags', 'node_tags', 'edge_tags')",
            [],
        )?;
    }

    // 6. Rewrite legacy bare `'human'` principal to `'human:owner'` idempotently.
    tx.execute(
        "UPDATE nodes SET owner = ?1 WHERE owner = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    tx.execute(
        "UPDATE node_tag_index SET source = ?1 WHERE source = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    tx.execute(
        "UPDATE edges SET src = ?1 WHERE src = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    tx.execute(
        "UPDATE edges SET dst = ?1 WHERE dst = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    tx.execute(
        "UPDATE events SET actor = ?1 WHERE actor = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    tx.execute(
        "UPDATE events SET target = ?1 WHERE target = 'human'",
        params![DEFAULT_HUMAN_PRINCIPAL],
    )?;
    // Drop any index artifacts for deleted nodes.
    tx.execute_batch(
        "DELETE FROM node_tag_index WHERE node_id IN (SELECT id FROM nodes WHERE deleted != 0);",
    )?;
    tx.commit()
}

/// Idempotent transactional migration upgrading existing v3 SQLite stores with:
/// - `events.client_op_id TEXT` for `client_op_id` SSE/event replay echo
/// - `store_meta['store_uid']` (immutable 128-bit lowercase hex minted once on first open),
///   `store_meta['events_floor_seq']` (`'0'`), and `store_meta['schema_version']` (`'1'`)
/// - caller-scoped `op_dedupe` table (`PRIMARY KEY (caller, client_op_id)`) + retention index
fn migrate_v4_sync_and_dedupe(
    conn: &mut Connection,
    candidate_uid: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let event_cols = table_columns(&tx, "events")?;
    if !event_cols.iter().any(|c| c == "client_op_id") {
        tx.execute_batch("ALTER TABLE events ADD COLUMN client_op_id TEXT;")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS store_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT OR IGNORE INTO store_meta (key, value) VALUES ('after_cursor', '0');
         INSERT OR IGNORE INTO store_meta (key, value) VALUES ('events_floor_seq', '0');
         INSERT OR IGNORE INTO store_meta (key, value) VALUES ('schema_version', '1');
         CREATE TABLE IF NOT EXISTS op_dedupe (
             caller TEXT NOT NULL,
             client_op_id TEXT NOT NULL,
             request_hash TEXT NOT NULL,
             status TEXT NOT NULL,
             seq INTEGER,
             outcome_json TEXT,
             error TEXT,
             boot_id TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL,
             updated_at INTEGER NOT NULL,
             lease_expires_at_ms INTEGER,
             PRIMARY KEY (caller, client_op_id)
         );
         CREATE INDEX IF NOT EXISTS idx_op_dedupe_created_at
             ON op_dedupe(created_at ASC, caller ASC, client_op_id ASC);",
    )?;
    let dedupe_cols = table_columns(&tx, "op_dedupe")?;
    if !dedupe_cols.iter().any(|c| c == "lease_expires_at_ms") {
        tx.execute_batch("ALTER TABLE op_dedupe ADD COLUMN lease_expires_at_ms INTEGER;")?;
    }
    let existing_uid: Option<String> = tx
        .query_row("SELECT value FROM store_meta WHERE key = 'store_uid'", [], |r| r.get(0))
        .optional()?;
    let had_existing_uid = existing_uid.as_deref().is_some_and(|u| !u.trim().is_empty());
    if !existing_uid.as_deref().is_some_and(|u| is_valid_store_uid(u.trim())) {
        tx.execute(
            "INSERT INTO store_meta (key, value) VALUES ('store_uid', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![candidate_uid],
        )?;
    }
    migrate_tenancy_v1_tx(&tx, had_existing_uid, now_ms)?;
    migrate_store_wide_state_v1_tx(&tx, had_existing_uid, now_ms)?;
    tx.commit()
}

/// Strips legacy tenancy fields/tags from `store:meta` (returning whether it
/// carried any legacy shared marker) and normalizes `policy:rbac` in place
/// (returning the solo seed-owner candidate computed before normalization).
fn strip_legacy_tenancy_nodes_tx(
    tx: &Transaction<'_>,
    now_ms: i64,
) -> rusqlite::Result<(bool, Option<String>)> {
    use crate::backend::{
        has_legacy_shared_store_meta, strip_legacy_store_meta_tenancy, LEGACY_MULTI_USER_META_TAG,
    };
    use impromptu_core::state::{
        normalize_policy_rbac_body, resolve_solo_seed_owner_from_rbac, POLICY_RBAC,
    };
    let meta_id = crate::policy::STORE_META_NODE_ID;
    let meta_row: Option<(String, String)> = tx
        .query_row(
            "SELECT tags, body FROM nodes WHERE id = ?1 AND deleted = 0",
            params![meta_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut was_shared = false;
    if let Some((tags_raw, body_raw)) = meta_row {
        let mut tags: Vec<String> = sq_row(
            serde_json::from_str(&tags_raw)
                .map_err(|e| format!("invalid {meta_id} tags JSON: {e}")),
        )?;
        let mut body: Value = sq_row(
            serde_json::from_str(&body_raw).map_err(|e| format!("invalid {meta_id} JSON: {e}")),
        )?;
        was_shared = has_legacy_shared_store_meta(&body, &tags);
        if strip_legacy_store_meta_tenancy(&mut body, &mut tags) {
            let tags_json = sq_row(
                serde_json::to_string(&tags)
                    .map_err(|e| format!("encode {meta_id} tags JSON: {e}")),
            )?;
            let body_json = sq_row(
                serde_json::to_string(&body).map_err(|e| format!("encode {meta_id} JSON: {e}")),
            )?;
            tx.execute(
                "UPDATE nodes SET tags = ?1, body = ?2, version = version + 1, updated_at = ?3 \
                 WHERE id = ?4",
                params![tags_json, body_json, now_ms, meta_id],
            )?;
        }
        tx.execute(
            "DELETE FROM node_tag_index WHERE node_id = ?1 AND lower(trim(tag)) = ?2",
            params![meta_id, LEGACY_MULTI_USER_META_TAG],
        )?;
    }

    let rbac_raw: Option<String> = tx
        .query_row(
            "SELECT body FROM nodes WHERE id = ?1 AND deleted = 0",
            params![POLICY_RBAC],
            |r| r.get(0),
        )
        .optional()?;
    let seed_owner = if let Some(raw) = rbac_raw {
        let mut rbac_body: Value = sq_row(
            serde_json::from_str(&raw).map_err(|e| format!("invalid {POLICY_RBAC} JSON: {e}")),
        )?;
        let owner = resolve_solo_seed_owner_from_rbac(Some(&rbac_body));
        if sq_row(normalize_policy_rbac_body(&mut rbac_body))? {
            let body_json = sq_row(
                serde_json::to_string(&rbac_body)
                    .map_err(|e| format!("encode {POLICY_RBAC} JSON: {e}")),
            )?;
            tx.execute(
                "UPDATE nodes SET body = ?1, version = version + 1, updated_at = ?2 \
                 WHERE id = ?3",
                params![body_json, now_ms, POLICY_RBAC],
            )?;
        }
        owner
    } else {
        resolve_solo_seed_owner_from_rbac(None)
    };
    Ok((was_shared, seed_owner))
}

/// One-shot, idempotent ADR 0001 Phase 1 tenancy migration executed atomically
/// inside the `Immediate` boot transaction alongside `store_uid` initialization:
/// - `O(1)` no-op when `store_meta['tenancy_migration_version'] == '1'`.
/// - Fresh stores record the marker and stay `S = 0` (`schema_version` unchanged).
/// - Existing stores strip all 5 legacy `store:meta` tenancy encodings (body keys
///   `profile`, `tenancy`, `multi_user` and tag `mode:multi-user`), normalize
///   `policy:rbac` (legacy owner-only flag stripped, `tenancy` ->
///   `roster`), and seed an explicit `active` `owner` row in `store_members`
///   strictly when `store_members` is absent/empty and the store carried no
///   legacy shared marker (never auto-seeding populated or previously-shared
///   stores).
fn migrate_tenancy_v1_tx(
    tx: &Transaction<'_>,
    had_existing_uid: bool,
    now_ms: i64,
) -> rusqlite::Result<()> {
    use crate::backend::{
        canonical_store_members_table_spec, STORE_MEMBERS_TABLE, TENANCY_MIGRATION_VERSION_KEY,
        TENANCY_MIGRATION_VERSION_V1,
    };

    let marker: Option<String> = tx
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![TENANCY_MIGRATION_VERSION_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(ver) = marker {
        if ver.trim() == TENANCY_MIGRATION_VERSION_V1 {
            return Ok(());
        }
        return sq_row(Err(format!(
            "unsupported store_meta.{TENANCY_MIGRATION_VERSION_KEY} '{ver}'"
        )));
    }

    let has_store_members = !table_columns(tx, STORE_MEMBERS_TABLE)?.is_empty();
    let table_non_empty = |sql: &str| -> rusqlite::Result<bool> {
        tx.query_row(sql, [], |r| r.get::<_, i64>(0)).map(|n| n != 0)
    };
    let is_existing = had_existing_uid
        || has_store_members
        || table_non_empty("SELECT EXISTS(SELECT 1 FROM nodes)")?
        || table_non_empty("SELECT EXISTS(SELECT 1 FROM events)")?
        || table_non_empty("SELECT EXISTS(SELECT 1 FROM edges)")?;

    if is_existing {
        let (was_shared, seed_owner) = strip_legacy_tenancy_nodes_tx(tx, now_ms)?;

        let members_populated =
            has_store_members && table_non_empty("SELECT EXISTS(SELECT 1 FROM store_members)")?;
        if !members_populated && !was_shared {
            if let Some(owner) = seed_owner {
                sq_row(sqlite_ensure_table_in_tx(
                    tx,
                    &canonical_store_members_table_spec(),
                ))?;
                tx.execute(
                    "INSERT OR IGNORE INTO store_members \
                     (principal, external_iss, external_sub, role, status, invited_by, \
                      joined_at_ms, updated_at_ms, version, updated_at) \
                     VALUES (?1, NULL, NULL, 'owner', 'active', NULL, ?2, ?2, 1, ?2)",
                    params![owner, now_ms],
                )?;
                sq_row(sqlite_bump_table_revs_tx(
                    tx,
                    &BTreeSet::from([STORE_MEMBERS_TABLE]),
                ))?;
            }
        }
    }

    tx.execute(
        "INSERT INTO store_meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![TENANCY_MIGRATION_VERSION_KEY, TENANCY_MIGRATION_VERSION_V1],
    )?;
    Ok(())
}

/// One-shot, idempotent ADR 0001 §5.4 migration of the six store-wide
/// `state:human:owner:*` operational keys (plus a final `store:meta`/`policy:rbac`
/// strip for stores that already ran Phase 1a, without ever auto-seeding `store_members`).
fn migrate_store_wide_state_v1_tx(
    tx: &Transaction<'_>,
    had_existing_uid: bool,
    now_ms: i64,
) -> rusqlite::Result<()> {
    use crate::backend::{
        merge_legacy_store_wide_state, LegacyStateKeyMerge, LEGACY_STORE_WIDE_STATE_KEYS,
        STORE_WIDE_STATE_MIGRATION_VERSION_KEY, STORE_WIDE_STATE_MIGRATION_VERSION_V1,
    };

    let marker: Option<String> = tx
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(ver) = marker {
        if ver.trim() == STORE_WIDE_STATE_MIGRATION_VERSION_V1 {
            return Ok(());
        }
        return sq_row(Err(format!(
            "unsupported store_meta.{STORE_WIDE_STATE_MIGRATION_VERSION_KEY} '{ver}'"
        )));
    }

    let has_nodes = had_existing_uid
        || tx.query_row("SELECT EXISTS(SELECT 1 FROM nodes)", [], |r| r.get::<_, i64>(0))? != 0;
    if has_nodes {
        let _ = strip_legacy_tenancy_nodes_tx(tx, now_ms)?;
        for entry in LEGACY_STORE_WIDE_STATE_KEYS {
            let legacy_row: Option<(String, String, i64)> = tx
                .query_row(
                    "SELECT tags, body, updated_at FROM nodes WHERE id = ?1 AND deleted = 0",
                    params![entry.legacy_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((legacy_tags_raw, legacy_body_raw, legacy_updated_at)) = legacy_row else {
                continue;
            };
            let legacy_body: Value = sq_row(
                serde_json::from_str(&legacy_body_raw)
                    .map_err(|e| format!("invalid {} JSON: {e}", entry.legacy_id)),
            )?;
            let target_row: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT body, updated_at, deleted FROM nodes WHERE id = ?1",
                    params![entry.target_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let target_live = match &target_row {
                Some((raw, ts, 0)) => {
                    let parsed: Value = sq_row(
                        serde_json::from_str(raw)
                            .map_err(|e| format!("invalid {} JSON: {e}", entry.target_id)),
                    )?;
                    Some((parsed, *ts))
                }
                _ => None,
            };
            if let Some(new_body) = sq_row(merge_legacy_store_wide_state(
                entry.merge,
                &legacy_body,
                legacy_updated_at,
                target_live.as_ref().map(|(b, ts)| (b, *ts)),
            ))? {
                let body_json = sq_row(
                    serde_json::to_string(&new_body)
                        .map_err(|e| format!("encode {} JSON: {e}", entry.target_id)),
                )?;
                let target_ts = now_ms.max(legacy_updated_at);
                if target_live.is_some() {
                    tx.execute(
                        "UPDATE nodes SET body = ?1, version = version + 1, updated_at = ?2 \
                         WHERE id = ?3",
                        params![body_json, target_ts, entry.target_id],
                    )?;
                } else {
                    let tags: Vec<String> = if entry.merge == LegacyStateKeyMerge::NewerNonEmpty {
                        let parsed: Vec<String> = sq_row(
                            serde_json::from_str(&legacy_tags_raw)
                                .map_err(|e| format!("invalid {} tags JSON: {e}", entry.legacy_id)),
                        )?;
                        if parsed.is_empty() {
                            vec![entry.target_tag.to_string()]
                        } else {
                            parsed
                        }
                    } else {
                        vec![entry.target_tag.to_string()]
                    };
                    let tags_json = sq_row(
                        serde_json::to_string(&tags)
                            .map_err(|e| format!("encode {} tags JSON: {e}", entry.target_id)),
                    )?;
                    if target_row.is_some() {
                        tx.execute(
                            "UPDATE nodes SET tags = ?1, owner = ?2, body = ?3, \
                             version = version + 1, updated_at = ?4, deleted = 0 WHERE id = ?5",
                            params![tags_json, STORE_PRINCIPAL, body_json, target_ts, entry.target_id],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted) \
                             VALUES (?1, ?2, ?3, ?4, 1, ?5, 0)",
                            params![entry.target_id, tags_json, STORE_PRINCIPAL, body_json, target_ts],
                        )?;
                    }
                    tx.execute(
                        "DELETE FROM node_tag_index WHERE node_id = ?1",
                        params![entry.target_id],
                    )?;
                    for tag in &tags {
                        tx.execute(
                            "INSERT OR IGNORE INTO node_tag_index (tag, node_id, source, created_at) \
                             VALUES (?1, ?2, ?3, ?4)",
                            params![tag, entry.target_id, STORE_PRINCIPAL, target_ts],
                        )?;
                    }
                }
            }
            tx.execute(
                "UPDATE nodes SET deleted = 1, version = version + 1, updated_at = ?1 WHERE id = ?2",
                params![now_ms, entry.legacy_id],
            )?;
            tx.execute(
                "DELETE FROM node_tag_index WHERE node_id = ?1",
                params![entry.legacy_id],
            )?;
        }
    }

    tx.execute(
        "INSERT INTO store_meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY, STORE_WIDE_STATE_MIGRATION_VERSION_V1],
    )?;
    Ok(())
}

struct DedupeRow {
    request_hash: String,
    status: OpStatusKind,
    seq: Option<u64>,
    outcome_json: Option<String>,
    error: Option<String>,
    boot_id: String,
    created_at: i64,
    updated_at: i64,
    lease_expires_at_ms: Option<i64>,
}

impl DedupeRow {
    fn into_status_record(self, client_op_id: &str, now_ms: i64) -> OpStatusRecord {
        let status = resolve_op_status(self.status, self.lease_expires_at_ms, now_ms);
        let outcome = self.outcome_json.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
        OpStatusRecord {
            client_op_id: client_op_id.to_string(),
            status,
            seq: self.seq,
            outcome,
            error: self.error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn load_op_dedupe_row(
    c: &Connection,
    caller: &str,
    client_op_id: &str,
) -> Result<Option<DedupeRow>, String> {
    let parse_row = |r: &rusqlite::Row<'_>, lease_expires_at_ms: Option<i64>| {
        let status_raw: String = r.get(1)?;
        let status = sq_row(OpStatusKind::parse_stored(&status_raw))?;
        let seq = r.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64);
        Ok(DedupeRow {
            request_hash: r.get(0)?,
            status,
            seq,
            outcome_json: r.get(3)?,
            error: r.get(4)?,
            boot_id: r.get(5)?,
            created_at: r.get(6)?,
            updated_at: r.get(7)?,
            lease_expires_at_ms,
        })
    };
    let res = c
        .query_row(
            "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms \
             FROM op_dedupe WHERE caller = ?1 AND client_op_id = ?2",
            params![caller, client_op_id],
            |r| parse_row(r, r.get::<_, Option<i64>>(8)?),
        )
        .optional();
    match res {
        Ok(row) => Ok(row),
        // Unmigrated databases opened via `open_read_only` skip DDL; treat a missing
        // `lease_expires_at_ms` column as NULL (expired for `pending` rows).
        Err(
            rusqlite::Error::SqliteFailure(_, Some(ref msg))
            | rusqlite::Error::SqlInputError { ref msg, .. },
        ) if msg.contains("no such column: lease_expires_at_ms") =>
        {
            c.query_row(
                "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at \
                 FROM op_dedupe WHERE caller = ?1 AND client_op_id = ?2",
                params![caller, client_op_id],
                |r| parse_row(r, None),
            )
            .optional()
            .map_err(sq("load op_dedupe"))
        }
        Err(e) => Err(sq("load op_dedupe")(e)),
    }
}

fn seal_expired_op_tx(
    tx: &Transaction<'_>,
    caller: &str,
    op_id: &str,
    now: i64,
) -> Result<(), CommitError> {
    tx.execute(
        "UPDATE op_dedupe SET status = 'unknown', updated_at = ?3 \
         WHERE caller = ?1 AND client_op_id = ?2",
        params![caller, op_id, now],
    )
    .map(|_| ())
    .map_err(csq("seal stale pending op"))
}

fn eval_existing_commit_dedupe(
    row: DedupeRow,
    client_op_id: &str,
    request_hash: &str,
) -> Result<CommitResult, CommitError> {
    if !row.boot_id.is_empty() {
        return Err(CommitError::IdempotencyConflict(format!(
            "client_op_id '{client_op_id}' was already reserved as a two-phase operation"
        )));
    }
    if row.request_hash != request_hash {
        return Err(CommitError::IdempotencyConflict(format!(
            "client_op_id '{client_op_id}' was already used with a different request payload"
        )));
    }
    match row.status {
        OpStatusKind::Committed => {
            let seq = row.seq.unwrap_or(0);
            let raw = row.outcome_json.as_deref().unwrap_or("{}");
            Ok(decode_commit_outcome(raw, seq, client_op_id))
        }
        OpStatusKind::Pending => Err(CommitError::IdempotencyConflict(format!(
            "client_op_id '{client_op_id}' is currently pending"
        ))),
        OpStatusKind::Rejected => Err(CommitError::IdempotencyConflict(format!(
            "client_op_id '{client_op_id}' was already rejected: {}",
            row.error.as_deref().unwrap_or("rejected")
        ))),
        OpStatusKind::Unknown => Err(CommitError::IdempotencyConflict(format!(
            "client_op_id '{client_op_id}' has unknown outcome from a prior server boot"
        ))),
    }
}

/// Bounded opportunistic GC of `op_dedupe` before inserting one new row: removes up to
/// [`OP_DEDUPE_PRUNE_BATCH`] expired rows (`created_at <= now - ttl_ms`) and trims the oldest rows
/// when `COUNT(*) >= max_rows` (preferring terminal rows before `pending` reservations).
fn prune_op_dedupe_before_insert_tx(
    tx: &Transaction<'_>,
    now: i64,
    limits: OpDedupeLimits,
) -> Result<(), CommitError> {
    if limits.ttl_ms >= 0 {
        let cutoff = now.saturating_sub(limits.ttl_ms);
        tx.execute(
            "DELETE FROM op_dedupe WHERE rowid IN ( \
                 SELECT rowid FROM op_dedupe \
                 WHERE created_at <= ?1 \
                 ORDER BY created_at ASC, caller ASC, client_op_id ASC \
                 LIMIT ?2 \
             )",
            params![cutoff, OP_DEDUPE_PRUNE_BATCH as i64],
        )
        .map_err(csq("prune op_dedupe ttl"))?;
    }
    let max_rows = limits.max_rows.max(1);
    let count: usize = tx
        .query_row("SELECT COUNT(*) FROM op_dedupe", [], |r| u64_col(r, 0))
        .map_err(csq("count op_dedupe"))? as usize;
    if count >= max_rows {
        let need = count + 1 - max_rows;
        let deleted = tx
            .execute(
                "DELETE FROM op_dedupe WHERE rowid IN ( \
                     SELECT rowid FROM op_dedupe \
                     WHERE status != 'pending' \
                     ORDER BY created_at ASC, caller ASC, client_op_id ASC \
                     LIMIT ?1 \
                 )",
                params![need as i64],
            )
            .map_err(csq("prune op_dedupe cap terminal"))?;
        let rem = need.saturating_sub(deleted);
        if rem > 0 {
            tx.execute(
                "DELETE FROM op_dedupe WHERE rowid IN ( \
                     SELECT rowid FROM op_dedupe \
                     ORDER BY created_at ASC, caller ASC, client_op_id ASC \
                     LIMIT ?1 \
                 )",
                params![rem as i64],
            )
            .map_err(csq("prune op_dedupe cap fallback"))?;
        }
    }
    Ok(())
}

const SQLITE_STMT_CACHE_CAPACITY: usize = 64;

fn wait_or_recover<'a, T>(
    cv: &Condvar,
    guard: std::sync::MutexGuard<'a, T>,
) -> std::sync::MutexGuard<'a, T> {
    cv.wait(guard).unwrap_or_else(|e| e.into_inner())
}

fn configure_reader_conn(conn: &Connection, has_file: bool) -> Result<(), String> {
    conn.set_prepared_statement_cache_capacity(SQLITE_STMT_CACHE_CAPACITY);
    let sql = sqlite_reader_pragma_sql(has_file);
    retry_if(|| conn.execute_batch(&sql), is_sqlite_lock_err).map_err(sq("reader pragma init"))
}

fn is_wal_journal_mode(conn: &Connection) -> Result<bool, String> {
    let mode: String = retry_if(
        || conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)),
        is_sqlite_lock_err,
    )
    .map_err(sq("journal_mode"))?;
    Ok(mode.trim().eq_ignore_ascii_case("wal"))
}

fn default_read_pool_capacity() -> usize {
    let par = std::thread::available_parallelism().map_or(0, usize::from);
    sqlite_read_pool_size(par)
}

struct ReadPoolState {
    idle: VecDeque<(Connection, u64)>,
    total_open: usize,
    in_flight: usize,
    draining: bool,
    generation: u64,
}

/// Bounded lazy pool of `SQLITE_OPEN_READ_ONLY` connections for WAL-mode file-backed stores.
///
/// Connections are checked out in LIFO order to keep page and statement caches hot under light
/// load while scaling out to `capacity` (`4..=8`) under concurrent read bursts. Every returned
/// connection is guaranteed to be in autocommit mode so idle readers never pin WAL read marks or
/// block checkpoints, and [`Self::drain_for_maintenance`] temporarily closes pooled handles during
/// `VACUUM` / `wal_checkpoint(TRUNCATE)`.
struct SqliteReadPool {
    target: PathBuf,
    flags: OpenFlags,
    capacity: usize,
    schema_gen: AtomicU64,
    state: Mutex<ReadPoolState>,
    cv: Condvar,
}

impl SqliteReadPool {
    fn new(target: PathBuf, extra_flags: OpenFlags, capacity: usize) -> Self {
        let cap = sqlite_read_pool_size(capacity);
        Self {
            target,
            flags: OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | extra_flags,
            capacity: cap,
            schema_gen: AtomicU64::new(0),
            state: Mutex::new(ReadPoolState {
                idle: VecDeque::with_capacity(cap),
                total_open: 0,
                in_flight: 0,
                draining: false,
                generation: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    #[cfg(test)]
    fn open_count(&self) -> usize {
        lock_or_recover(&self.state).total_open
    }

    fn bump_schema_gen(&self) {
        self.schema_gen.fetch_add(1, Ordering::Release);
    }

    fn open_reader(&self) -> Result<Connection, String> {
        let conn = retry_if(
            || Connection::open_with_flags(&self.target, self.flags),
            is_sqlite_lock_err,
        )
        .map_err(sq("open reader"))?;
        configure_reader_conn(&conn, true)?;
        Ok(conn)
    }

    fn acquire(&self) -> Result<PooledReader<'_>, String> {
        let mut st = lock_or_recover(&self.state);
        loop {
            if st.draining {
                st = wait_or_recover(&self.cv, st);
                continue;
            }
            if let Some((conn, seen_schema)) = st.idle.pop_back() {
                st.in_flight += 1;
                let generation = st.generation;
                drop(st);
                let cur_schema = self.schema_gen.load(Ordering::Acquire);
                if seen_schema != cur_schema {
                    conn.flush_prepared_statement_cache();
                }
                return Ok(PooledReader {
                    pool: self,
                    conn: Some(conn),
                    generation,
                    schema_gen: cur_schema,
                });
            }
            if st.total_open < self.capacity {
                st.total_open += 1;
                st.in_flight += 1;
                let generation = st.generation;
                drop(st);
                let cur_schema = self.schema_gen.load(Ordering::Acquire);
                return match self.open_reader() {
                    Ok(conn) => Ok(PooledReader {
                        pool: self,
                        conn: Some(conn),
                        generation,
                        schema_gen: cur_schema,
                    }),
                    Err(e) => {
                        let mut st = lock_or_recover(&self.state);
                        st.total_open -= 1;
                        st.in_flight -= 1;
                        self.cv.notify_all();
                        Err(e)
                    }
                };
            }
            st = wait_or_recover(&self.cv, st);
        }
    }

    fn release(&self, conn: Connection, generation: u64, schema_gen: u64) {
        let healthy = if conn.is_autocommit() {
            true
        } else {
            let _ = conn.execute_batch("ROLLBACK;");
            conn.is_autocommit()
        };
        let mut st = lock_or_recover(&self.state);
        if healthy && !st.draining && st.generation == generation {
            st.in_flight -= 1;
            st.idle.push_back((conn, schema_gen));
            self.cv.notify_one();
            return;
        }
        drop(st);
        // Close the underlying SQLite FD before updating counters so maintenance waiters only
        // wake once all reader file descriptors and `-shm` mappings are fully released.
        drop(conn);
        let mut st = lock_or_recover(&self.state);
        st.in_flight -= 1;
        st.total_open -= 1;
        self.cv.notify_all();
    }

    fn drain_for_maintenance(&self) -> ReadPoolDrainGuard<'_> {
        let mut st = lock_or_recover(&self.state);
        while st.draining {
            st = wait_or_recover(&self.cv, st);
        }
        st.draining = true;
        st.generation = st.generation.wrapping_add(1);
        loop {
            if !st.idle.is_empty() {
                let to_close: Vec<(Connection, u64)> = st.idle.drain(..).collect();
                let closed = to_close.len();
                drop(st);
                drop(to_close);
                st = lock_or_recover(&self.state);
                st.total_open -= closed;
                continue;
            }
            if st.in_flight == 0 && st.total_open == 0 {
                break;
            }
            st = wait_or_recover(&self.cv, st);
        }
        ReadPoolDrainGuard { pool: self }
    }
}

struct PooledReader<'a> {
    pool: &'a SqliteReadPool,
    conn: Option<Connection>,
    generation: u64,
    schema_gen: u64,
}

impl Deref for PooledReader<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("pooled reader active")
    }
}

impl DerefMut for PooledReader<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("pooled reader active")
    }
}

impl Drop for PooledReader<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.release(conn, self.generation, self.schema_gen);
        }
    }
}

struct ReadPoolDrainGuard<'a> {
    pool: &'a SqliteReadPool,
}

impl Drop for ReadPoolDrainGuard<'_> {
    fn drop(&mut self) {
        let mut st = lock_or_recover(&self.pool.state);
        st.draining = false;
        self.pool.cv.notify_all();
    }
}

struct WalWatcherGuard {
    shutdown: Arc<AtomicBool>,
    once: Once,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for WalWatcherGuard {
    fn default() -> Self {
        Self {
            shutdown: Arc::new(AtomicBool::new(false)),
            once: Once::new(),
            join: Mutex::new(None),
        }
    }
}

impl Drop for WalWatcherGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = lock_or_recover(&self.join).take() {
            handle.thread().unpark();
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

#[derive(Clone)]
pub struct SqliteBackend {
    // Declared before `conn` so the read-only WAL watcher and pooled read-only connections close
    // before the primary connection drops (allowing clean last-connection WAL shutdown without a
    // `strong_count` race).
    wal_watcher: Arc<WalWatcherGuard>,
    readers: Option<Arc<SqliteReadPool>>,
    conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
    wal_watch_target: Option<(PathBuf, OpenFlags)>,
    read_only: bool,
    hub: Arc<PublishHub>,
    clock: ClockFn,
    last_notified_seq: Arc<AtomicU64>,
    tables: Arc<RwLock<HashMap<String, EnsuredTableSpec>>>,
    mem_files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    siblings: Arc<Mutex<HashMap<String, Arc<SqliteBackend>>>>,
    dedupe_limits: Arc<RwLock<OpDedupeLimits>>,
}
impl SqliteBackend {
    pub fn open(p: impl AsRef<Path>) -> Result<Self, String> {
        Self::init(Some(p.as_ref()), false)
    }
    /// Opens an existing file-backed SQLite store strictly read-only (`SQLITE_OPEN_READ_ONLY`,
    /// `PRAGMA query_only = ON`) without creating files or running DDL/migrations. Enables the
    /// bounded WAL reader pool automatically when the database is in WAL mode.
    pub fn open_read_only(p: impl AsRef<Path>) -> Result<Self, String> {
        Self::init(Some(p.as_ref()), true)
    }
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(None, false)
    }
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }
    /// Returns the bounded WAL read-only pool capacity (`4..=8`) for file-backed WAL stores, or
    /// `0` when reader pooling is disabled (`:memory:` and non-WAL stores).
    pub fn read_pool_capacity(&self) -> usize {
        self.readers.as_deref().map_or(0, SqliteReadPool::capacity)
    }
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }
    pub fn with_dedupe_limits(self, limits: OpDedupeLimits) -> Self {
        self.set_dedupe_limits(limits);
        self
    }
    pub fn set_dedupe_limits(&self, limits: OpDedupeLimits) {
        *rw_write(&self.dedupe_limits) = limits;
    }
    pub fn op_dedupe_len(&self) -> Result<usize, String> {
        self.with_read_conn(|c| {
            c.query_row("SELECT COUNT(*) FROM op_dedupe", [], |r| u64_col(r, 0))
                .map(|n| n as usize)
                .map_err(sq("op_dedupe_len"))
        })
    }
    fn check_writable(&self, op: &'static str) -> Result<(), String> {
        if self.read_only {
            return Err(format!("sqlite {op}: store is read-only"));
        }
        Ok(())
    }
    fn bump_reader_schema_gen(&self) {
        if let Some(ref pool) = self.readers {
            pool.bump_schema_gen();
        }
    }
    fn init(path: Option<&Path>, force_read_only: bool) -> Result<Self, String> {
        let clock: ClockFn = Arc::new(epoch_now_ms);
        let kind = classify_sqlite_path(path);
        let read_only = force_read_only || matches!(kind, SqlitePathKind::ReadOnlyUri { .. });
        if read_only {
            let (open_target, extra_flags, fs_path, immutable) = match kind {
                SqlitePathKind::Memory | SqlitePathKind::MemoryUri(_) => {
                    return Err(
                        "sqlite open read-only: in-memory store cannot be opened read-only".into(),
                    );
                }
                SqlitePathKind::File(p) => (p.clone(), OpenFlags::empty(), Some(p), false),
                SqlitePathKind::ReadOnlyUri { uri, db_path, immutable } => {
                    (PathBuf::from(uri), OpenFlags::SQLITE_OPEN_URI, db_path, immutable)
                }
                SqlitePathKind::ReadWriteUri { uri, db_path, .. } => {
                    (PathBuf::from(uri), OpenFlags::SQLITE_OPEN_URI, db_path, false)
                }
            };
            let ro_flags =
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra_flags;
            let conn = retry_if(
                || Connection::open_with_flags(&open_target, ro_flags),
                is_sqlite_lock_err,
            )
            .map_err(sq("open read-only"))?;
            configure_reader_conn(&conn, true)?;
            let head = retry_if(
                || {
                    let has_core: bool = conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nodes') \
                             AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='events') \
                             AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='store_meta')",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(sq("open read-only schema check"))?;
                    if !has_core {
                        return Err(
                            "sqlite open read-only: store schema is not initialized".into(),
                        );
                    }
                    query_head_seq(&conn)
                },
                |e| is_sqlite_busy(e),
            )?;
            let use_wal_pool =
                !immutable && fs_path.is_some() && is_wal_journal_mode(&conn).unwrap_or(false);
            let readers = use_wal_pool.then(|| {
                Arc::new(SqliteReadPool::new(
                    open_target.clone(),
                    extra_flags,
                    default_read_pool_capacity(),
                ))
            });
            let wal_watch_target =
                (!immutable && fs_path.is_some()).then_some((open_target, extra_flags));
            return Ok(Self {
                wal_watcher: Arc::new(WalWatcherGuard::default()),
                readers,
                conn: Arc::new(Mutex::new(conn)),
                path: fs_path,
                wal_watch_target,
                read_only: true,
                hub: Arc::new(PublishHub::default()),
                clock,
                last_notified_seq: Arc::new(AtomicU64::new(head)),
                tables: Arc::new(RwLock::new(HashMap::new())),
                mem_files: Arc::new(Mutex::new(HashMap::new())),
                siblings: Arc::new(Mutex::new(HashMap::new())),
                dedupe_limits: Arc::new(RwLock::new(OpDedupeLimits::default())),
            });
        }

        let candidate_uid = generate_store_uid()?;
        ensure_sqlite_parent_dir(path)?;
        let (mut conn, fs_path, pool_target): (
            Connection,
            Option<PathBuf>,
            Option<(PathBuf, OpenFlags)>,
        ) = match kind {
            SqlitePathKind::Memory => {
                (Connection::open_in_memory().map_err(sq("open"))?, None, None)
            }
            SqlitePathKind::MemoryUri(uri) => {
                let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                (Connection::open_with_flags(&uri, flags).map_err(sq("open"))?, None, None)
            }
            SqlitePathKind::File(p) => {
                let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let c = Connection::open_with_flags(&p, flags).map_err(sq("open"))?;
                (c, Some(p.clone()), Some((p, OpenFlags::empty())))
            }
            SqlitePathKind::ReadWriteUri { uri, db_path, create } => {
                let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                if create {
                    flags |= OpenFlags::SQLITE_OPEN_CREATE;
                }
                let c = Connection::open_with_flags(&uri, flags).map_err(sq("open"))?;
                let target =
                    db_path.as_ref().map(|_| (PathBuf::from(uri), OpenFlags::SQLITE_OPEN_URI));
                (c, db_path, target)
            }
            SqlitePathKind::ReadOnlyUri { .. } => unreachable!("handled by read_only branch"),
        };
        conn.set_prepared_statement_cache_capacity(SQLITE_STMT_CACHE_CAPACITY);
        let has_file = pool_target.is_some();
        let sql = sqlite_wal_init_sql(has_file, SCHEMA_SQL);
        retry_if(|| conn.execute_batch(&sql), is_sqlite_lock_err).map_err(sq("schema init"))?;
        retry_if(|| migrate_edges_kind(&mut conn), is_sqlite_lock_err)
            .map_err(sq("edges.kind migration"))?;
        retry_if(|| migrate_v3_tags_and_actors(&mut conn), is_sqlite_lock_err)
            .map_err(sq("v3 tags/actors migration"))?;
        let migrate_now = clock();
        retry_if(
            || migrate_v4_sync_and_dedupe(&mut conn, &candidate_uid, migrate_now),
            is_sqlite_lock_err,
        )
        .map_err(sq("v4 sync/dedupe migration"))?;
        let head = query_head_seq(&conn)?;
        // Enable the read-only pool strictly when the file-backed database confirmed WAL mode
        // (skipping pooling for `:memory:` and non-WAL rollback-journal stores).
        let readers = match &pool_target {
            Some((target, extra_flags)) if is_wal_journal_mode(&conn)? => Some(Arc::new(
                SqliteReadPool::new(target.clone(), *extra_flags, default_read_pool_capacity()),
            )),
            _ => None,
        };
        Ok(Self {
            wal_watcher: Arc::new(WalWatcherGuard::default()),
            readers,
            conn: Arc::new(Mutex::new(conn)),
            path: fs_path,
            wal_watch_target: pool_target,
            read_only: false,
            hub: Arc::new(PublishHub::default()),
            clock,
            last_notified_seq: Arc::new(AtomicU64::new(head)),
            tables: Arc::new(RwLock::new(HashMap::new())),
            mem_files: Arc::new(Mutex::new(HashMap::new())),
            siblings: Arc::new(Mutex::new(HashMap::new())),
            dedupe_limits: Arc::new(RwLock::new(OpDedupeLimits::default())),
        })
    }
    fn table_spec_on_conn(&self, c: &Connection, table: &str) -> Result<TableSpec, String> {
        validate_noncore_table(table)?;
        if let Some(entry) = rw_read(&self.tables).get(table) {
            return Ok(entry.spec.clone());
        }
        if let Some(spec) = sqlite_introspect_table(c, table)? {
            let mut g = rw_write(&self.tables);
            return Ok(g
                .entry(table.to_owned())
                .or_insert(EnsuredTableSpec { spec, fully_declared: false })
                .spec
                .clone());
        }
        Err(format!("table '{table}' is not registered; call ensure_table first"))
    }
    /// Atomically deletes all `events` with `seq <= min(through_seq, head_seq)` and monotonically
    /// advances `store_meta['events_floor_seq']` in the same `BEGIN IMMEDIATE` transaction.
    fn prune_events_before_or_at(&self, through_seq: u64) -> Result<u64, String> {
        self.check_writable("prune_events")?;
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sq("prune_events tx"))?;
                let head = query_head_seq(&tx)?;
                let target_floor = through_seq.min(head);
                let deleted = tx
                    .execute(
                        "DELETE FROM events WHERE seq <= ?1",
                        params![target_floor.min(i64::MAX as u64) as i64],
                    )
                    .map_err(sq("prune_events delete"))? as u64;
                if target_floor > 0 {
                    advance_meta_u64_conn(&tx, "events_floor_seq", target_floor)?;
                }
                tx.commit().map_err(sq("prune_events commit"))?;
                Ok::<_, String>(deleted)
            },
            |e: &String| is_sqlite_busy(e),
        )
    }
    fn read_single_conn(&self, c: &Connection, req: StoreRead) -> Result<StoreReadResult, String> {
        use StoreReadResult as R;
        match req {
            StoreRead::Node { id } => {
                let id = validate_id("node id", &id)?;
                let mut stmt = c
                    .prepare_cached(
                        "SELECT id,tags,owner,body,version,updated_at,deleted FROM nodes WHERE id=?1 AND deleted=0",
                    )
                    .map_err(sq("node"))?;
                stmt.query_row(params![id], row_to_node).optional().map_err(sq("node")).map(R::Node)
            }
            StoreRead::Nodes { owner, tags, any_tags, exclude_tags, order_by, limit } => {
                let req_tags = normalize_tag_filter(&tags)?;
                let any_tags = normalize_tag_filter(&any_tags)?;
                let excl_tags = normalize_tag_filter(&exclude_tags)?;
                let mut a: Vec<Sv> = Vec::new();
                let mut driven_req_idx: Option<usize> = None;
                let mut drive_any = false;
                if opt_trimmed(owner.as_deref()).is_none() {
                    if !req_tags.is_empty() {
                        let mut best: Option<(usize, usize)> = None;
                        for (i, t) in req_tags.iter().enumerate() {
                            let cnt = count_tag_capped(c, t, SPARSE_NODES_DRIVE_LIMIT)?;
                            if cnt == 0 {
                                return Ok(R::Nodes(Vec::new()));
                            }
                            if cnt <= SPARSE_NODES_DRIVE_LIMIT
                                && best.is_none_or(|(_, bc)| cnt < bc)
                            {
                                best = Some((i, cnt));
                            }
                        }
                        driven_req_idx = best.map(|(i, _)| i);
                    } else if !any_tags.is_empty() && any_tags.len() <= 8 {
                        let mut sum = 0usize;
                        for t in &any_tags {
                            let rem = SPARSE_ANY_TAGS_DRIVE_LIMIT.saturating_sub(sum);
                            let cnt = count_tag_capped(c, t, rem)?;
                            sum += cnt;
                            if sum > SPARSE_ANY_TAGS_DRIVE_LIMIT {
                                break;
                            }
                        }
                        if sum == 0 {
                            return Ok(R::Nodes(Vec::new()));
                        }
                        drive_any = sum <= SPARSE_ANY_TAGS_DRIVE_LIMIT;
                    }
                }
                let mut s = if let Some(idx) = driven_req_idx {
                    a.push(Sv::Text(req_tags[idx].clone()));
                    format!(
                        "SELECT n.id,n.tags,n.owner,n.body,n.version,n.updated_at,n.deleted FROM node_tag_index d CROSS JOIN nodes n ON n.id = d.node_id AND n.deleted=0 WHERE d.tag = ?{}",
                        a.len()
                    )
                } else if drive_any {
                    let ph = push_text_in(&mut a, &any_tags);
                    format!(
                        "SELECT n.id,n.tags,n.owner,n.body,n.version,n.updated_at,n.deleted FROM (SELECT DISTINCT node_id FROM node_tag_index WHERE tag IN ({ph})) d CROSS JOIN nodes n ON n.id = d.node_id AND n.deleted=0 WHERE 1=1"
                    )
                } else {
                    "SELECT n.id,n.tags,n.owner,n.body,n.version,n.updated_at,n.deleted FROM nodes n WHERE n.deleted=0"
                        .to_string()
                };
                push_eq(&mut s, &mut a, "n.owner", owner.as_deref());
                for (i, t) in req_tags.iter().enumerate() {
                    if driven_req_idx == Some(i) {
                        continue;
                    }
                    a.push(Sv::Text(t.clone()));
                    s.push_str(&format!(
                        " AND EXISTS (SELECT 1 FROM node_tag_index nti WHERE nti.tag = ?{} AND nti.node_id = n.id)",
                        a.len()
                    ));
                }
                if !any_tags.is_empty() && !drive_any {
                    let ph = push_text_in(&mut a, &any_tags);
                    s.push_str(&format!(
                        " AND EXISTS (SELECT 1 FROM node_tag_index nti WHERE nti.node_id = n.id AND nti.tag IN ({ph}))"
                    ));
                }
                for t in &excl_tags {
                    a.push(Sv::Text(t.clone()));
                    s.push_str(&format!(
                        " AND NOT EXISTS (SELECT 1 FROM node_tag_index nti WHERE nti.tag = ?{} AND nti.node_id = n.id)",
                        a.len()
                    ));
                }
                let ord = order_by.unwrap_or_default().sql_order_clause_aliased();
                a.push(Sv::Integer(limit.unwrap_or(100).clamp(1, 500) as i64));
                s.push_str(&format!(" ORDER BY {ord} LIMIT ?{}", a.len()));
                query_rows(c, &s, a, "nodes", row_to_node).map(R::Nodes)
            }
            StoreRead::TagCounts { prefix } => {
                let pfx = opt_trimmed(prefix.as_deref()).map(|s| s.to_ascii_lowercase());
                let (sql, args) = match &pfx {
                    Some(p) => (
                        "SELECT tag, COUNT(*) AS cnt, MIN(created_at) FROM node_tag_index WHERE substr(tag, 1, ?2) = ?1 GROUP BY tag ORDER BY cnt DESC, tag ASC",
                        vec![Sv::Text(p.clone()), Sv::Integer(p.chars().count() as i64)],
                    ),
                    None => (
                        "SELECT tag, COUNT(*) AS cnt, MIN(created_at) FROM node_tag_index GROUP BY tag ORDER BY cnt DESC, tag ASC",
                        vec![],
                    ),
                };
                query_rows(c, sql, args, "tag_counts", |r| {
                    let cnt: i64 = r.get(1)?;
                    let created_at: i64 = r.get(2)?;
                    Ok(TagCount { tag: r.get(0)?, count: cnt.max(0) as usize, created_at })
                })
                .map(R::TagCounts)
            }
            StoreRead::NodeTagEntries { id, tag, before_ts, before_id, limit } => {
                let tag_norm = opt_trimmed(tag.as_deref()).map(|s| s.to_ascii_lowercase());
                let bid_norm = opt_trimmed(before_id.as_deref());
                let lim = limit.unwrap_or(200).clamp(1, 5000);
                let map_entry = |r: &Row<'_>| {
                    Ok(NodeTagEntry {
                        tag: r.get(0)?,
                        node_id: r.get(1)?,
                        source: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                };
                let run_slice =
                    |eq_ts: Option<(i64, &str)>, lt_ts: Option<i64>, take: usize| -> Result<Vec<NodeTagEntry>, String> {
                        let mut s =
                            "SELECT tag, node_id, source, created_at FROM node_tag_index WHERE 1=1"
                                .to_string();
                        let mut a: Vec<Sv> = Vec::new();
                        push_eq(&mut s, &mut a, "node_id", id.as_deref());
                        push_eq(&mut s, &mut a, "tag", tag_norm.as_deref());
                        if let Some((ts, bid)) = eq_ts {
                            a.push(Sv::Integer(ts));
                            let ts_i = a.len();
                            a.push(Sv::Text(bid.to_string()));
                            let bid_i = a.len();
                            s.push_str(&format!(" AND created_at = ?{ts_i} AND node_id < ?{bid_i}"));
                        } else if let Some(ts) = lt_ts {
                            a.push(Sv::Integer(ts));
                            s.push_str(&format!(" AND created_at < ?{}", a.len()));
                        }
                        a.push(Sv::Integer(take as i64));
                        s.push_str(&format!(
                            " ORDER BY created_at DESC, node_id DESC, tag ASC LIMIT ?{}",
                            a.len()
                        ));
                        query_rows(c, &s, a, "node_tag_entries", map_entry)
                    };
                let rows = match (before_ts, bid_norm.as_deref()) {
                    (Some(ts), Some(bid)) => {
                        let mut rows = run_slice(Some((ts, bid)), None, lim)?;
                        if rows.len() < lim {
                            let rem = lim - rows.len();
                            rows.extend(run_slice(None, Some(ts), rem)?);
                        }
                        rows
                    }
                    (Some(ts), None) => run_slice(None, Some(ts), lim)?,
                    (None, _) => run_slice(None, None, lim)?,
                };
                Ok(R::NodeTagEntries(rows))
            }
            StoreRead::Edges { src, dst, kind } => {
                let kind_filter =
                    kind.as_deref().map(|k| validate_edge_kind(Some(k))).transpose()?;
                let (mut s, mut a) =
                    ("SELECT src,dst,kind,created_at FROM edges WHERE 1=1".into(), vec![]);
                push_eq(&mut s, &mut a, "src", src.as_deref());
                push_eq(&mut s, &mut a, "dst", dst.as_deref());
                if let Some(ref k) = kind_filter {
                    a.push(Sv::Text(k.clone()));
                    s.push_str(&format!(" AND kind = ?{}", a.len()));
                }
                s.push_str(" ORDER BY created_at ASC, src ASC, dst ASC, kind ASC");
                query_rows(c, &s, a, "edges", row_to_edge).map(R::Edges)
            }
            StoreRead::EventsSince { since_seq, limit } => {
                let lim = limit.unwrap_or(500).clamp(1, 5000);
                query_events_since(c, since_seq, lim).map(R::Events)
            }
            StoreRead::EventsQuery { query } => query_events_filtered(c, &query).map(R::Events),
            StoreRead::HeadSeq => query_head_seq(c).map(R::HeadSeq),
            StoreRead::AfterCursor => read_after_cursor_conn(c).map(R::AfterCursor),
            StoreRead::SyncMeta => read_sync_meta_conn(c).map(R::SyncMeta),
            StoreRead::Snapshot { .. } => {
                Err("nested StoreRead::Snapshot is not allowed".into())
            }
            StoreRead::TableGet { table, pk } => {
                let spec = self.table_spec_on_conn(c, &table)?;
                match orm_table_get(c, &spec, pk.clone()) {
                    Err(e) if e.contains("no such column") => {
                        match sqlite_introspect_table(c, &table)? {
                            Some(existing) => {
                                orm_table_get_with(c, &spec, pk, Some(&existing)).map(R::TableRow)
                            }
                            None => Err(e),
                        }
                    }
                    other => other.map(R::TableRow),
                }
            }
            StoreRead::TableQuery { table, query } => {
                let spec = self.table_spec_on_conn(c, &table)?;
                match orm_table_query(c, &spec, &query) {
                    Err(e) if e.contains("unknown column") => {
                        match sqlite_introspect_table(c, &table)? {
                            Some(fresh) => {
                                let has_new = (fresh.versioned && !spec.versioned)
                                    || fresh.columns.iter().any(|col| spec.find_col(&col.name).is_none());
                                if !has_new {
                                    return Err(e);
                                }
                                let merged = {
                                    let mut g = rw_write(&self.tables);
                                    let mut base = g
                                        .get(&table)
                                        .map_or_else(|| spec.clone(), |entry| entry.spec.clone());
                                    let mut added = false;
                                    for col in &fresh.columns {
                                        if base.find_col(&col.name).is_none() {
                                            base.columns.push(col.clone());
                                            added = true;
                                        }
                                    }
                                    let version_added = fresh.versioned && !base.versioned;
                                    base.versioned |= fresh.versioned;
                                    if added || version_added || !g.contains_key(&table) {
                                        g.insert(
                                            table.clone(),
                                            EnsuredTableSpec {
                                                spec: base.clone(),
                                                fully_declared: false,
                                            },
                                        );
                                    }
                                    base
                                };
                                orm_table_query_with(c, &merged, &query, Some(&fresh))
                                    .map(R::TableRows)
                            }
                            None => {
                                rw_write(&self.tables).remove(&table);
                                Err(format!(
                                    "table '{table}' is not registered; call ensure_table first"
                                ))
                            }
                        }
                    }
                    Err(e) if e.contains("no such column") => {
                        match sqlite_introspect_table(c, &table)? {
                            Some(existing) => orm_table_query_with(c, &spec, &query, Some(&existing))
                                .map(R::TableRows),
                            None => Err(e),
                        }
                    }
                    other => other.map(R::TableRows),
                }
            }
        }
    }
    fn tables_snapshot(&self) -> HashMap<String, TableSpec> {
        rw_read(&self.tables)
            .iter()
            .map(|(k, v)| (k.clone(), v.spec.clone()))
            .collect()
    }
    fn declared_tables_snapshot(&self) -> HashMap<String, TableSpec> {
        rw_read(&self.tables)
            .iter()
            .filter(|(_, v)| v.fully_declared)
            .map(|(k, v)| (k.clone(), v.spec.clone()))
            .collect()
    }
    fn with_read_conn<T>(
        &self,
        mut f: impl FnMut(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        retry_sqlite_busy(|| match &self.readers {
            Some(pool) => {
                let reader = pool.acquire()?;
                f(&reader)
            }
            None => f(&lock_or_recover(&self.conn)),
        })
    }
    fn with_read_tx<T>(
        &self,
        op: &'static str,
        mut f: impl FnMut(&Transaction<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        retry_sqlite_busy(|| match &self.readers {
            Some(pool) => {
                let mut reader = pool.acquire()?;
                let tx = reader
                    .transaction_with_behavior(TransactionBehavior::Deferred)
                    .map_err(sq(op))?;
                f(&tx)
            }
            None => {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Deferred)
                    .map_err(sq(op))?;
                f(&tx)
            }
        })
    }
    fn with_write_conn<T>(
        &self,
        op: &'static str,
        mut f: impl FnMut(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        self.check_writable(op)?;
        retry_sqlite_busy(|| f(&lock_or_recover(&self.conn)))
    }
    fn sub_inner(
        &self,
        hs: &[Handle],
        all: bool,
        filter: Option<crate::pubsub::WatchFilter>,
    ) -> StoreSubscription {
        let sub = self.hub.subscribe_filtered(hs, all, filter);
        if let Some((p, extra_flags)) = self.wal_watch_target.clone() {
            let (h, s, st) = (
                self.hub.clone(),
                self.last_notified_seq.clone(),
                self.wal_watcher.shutdown.clone(),
            );
            let watcher = &self.wal_watcher;
            watcher.once.call_once(|| {
                *lock_or_recover(&watcher.join) =
                    spawn_wal_wakeup_with_flags(p, extra_flags, h, s, st);
            });
        }
        sub
    }
}

fn resolve_existing_noncore_table_spec<'a>(
    tx: &Transaction<'_>,
    tables: &'a HashMap<String, TableSpec>,
    table: &str,
    introspected: &'a mut Option<TableSpec>,
) -> Result<&'a TableSpec, CommitError> {
    validate_noncore_table(table).map_err(CommitError::Validation)?;
    if let Some(spec) = tables.get(table) {
        return Ok(spec);
    }
    let spec = sqlite_introspect_table(tx, table)
        .map_err(CommitError::Validation)?
        .ok_or_else(|| {
            CommitError::Validation(format!(
                "table '{table}' is not registered; call ensure_table first"
            ))
        })?;
    *introspected = Some(spec);
    Ok(introspected.as_ref().expect("just assigned"))
}

fn chk_ver(
    tx: &Transaction<'_>,
    sql: &str,
    kind: &str,
    id: &str,
    exp: u64,
) -> Result<(), CommitError> {
    let cur = tx
        .query_row(sql, params![id], |r| u64_col(r, 0))
        .optional()
        .map_err(csq("version"))?
        .unwrap_or(0);
    (cur == exp)
        .then_some(())
        .ok_or_else(|| CommitError::PreconditionFailed(cas_conflict(kind, id, exp, cur)))
}
fn check_pre(
    tx: &Transaction<'_>,
    p: &Precondition,
    tables: &HashMap<String, TableSpec>,
) -> Result<(), CommitError> {
    use CommitError::PreconditionFailed as Pf;
    match p {
        Precondition::NodeVersion { id, expected: e } => {
            let id = id.trim();
            chk_ver(tx, "SELECT version FROM nodes WHERE id=?1 AND deleted=0", "node", id, *e)
        }
        Precondition::EdgeExists { src, dst, kind, exists } => {
            let src = src.trim();
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            let f = tx
                .query_row(
                    "SELECT 1 FROM edges WHERE src=?1 AND dst=?2 AND kind=?3",
                    params![src, dst.as_str(), &k],
                    |_| Ok(()),
                )
                .optional()
                .map_err(csq("edge"))?
                .is_some();
            (f == *exists).then_some(()).ok_or_else(|| {
                Pf(format!("edge {src} -> {} ({k}) exists={f}, expected {exists}", dst.as_str()))
            })
        }
        Precondition::TableVersion { table, pk, expected } => {
            let mut introspected = None;
            let spec = resolve_existing_noncore_table_spec(tx, tables, table, &mut introspected)?;
            let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
            let sv = sql_val_to_sv(&pk).map_err(CommitError::Validation)?;
            if !spec.versioned {
                if *expected == 0 {
                    let sql =
                        format!("SELECT 1 FROM {} WHERE {} = ?1", spec.name, spec.primary_key);
                    let exists = tx
                        .query_row(&sql, params![sv], |_| Ok(()))
                        .optional()
                        .map_err(csq("table exists"))?
                        .is_some();
                    return (!exists).then_some(()).ok_or_else(|| {
                        Pf(cas_conflict(table, &pk.display_key(), 0, 1))
                    });
                }
                return Err(CommitError::Validation(format!(
                    "table '{table}' is not versioned"
                )));
            }
            let sql = format!("SELECT version FROM {} WHERE {} = ?1", spec.name, spec.primary_key);
            let cur = tx
                .query_row(&sql, params![sv], |r| u64_col(r, 0))
                .optional()
                .map_err(csq("table version"))?
                .unwrap_or(0);
            (cur == *expected).then_some(()).ok_or_else(|| {
                Pf(cas_conflict(table, &pk.display_key(), *expected, cur))
            })
        }
    }
}
pub(crate) struct EventStamp<'a> {
    pub kind: &'a str,
    pub actor: &'a str,
    pub target: &'a str,
    pub payload: &'a Value,
    pub now: i64,
    pub client_op_id: Option<&'a str>,
}
pub(crate) fn push_ev(
    tx: &Transaction<'_>,
    r: &mut CommitResult,
    ev: EventStamp<'_>,
) -> Result<(), CommitError> {
    let enc = serde_json::to_string(ev.payload).map_err(|e| CommitError::Backend(e.to_string()))?;
    let sql = "INSERT INTO events (kind,actor,target,payload,created_at,client_op_id) VALUES (?1,?2,?3,?4,?5,?6)";
    tx.execute(sql, params![ev.kind, ev.actor, ev.target, &enc, ev.now, ev.client_op_id])
        .map_err(csq("insert event"))?;
    let seq = tx.last_insert_rowid().max(0) as u64;
    r.events.push(StoreEvent {
        seq,
        kind: ev.kind.into(),
        actor: ev.actor.into(),
        target: ev.target.into(),
        payload: ev.payload.clone(),
        created_at: ev.now,
        client_op_id: ev.client_op_id.map(str::to_owned),
    });
    Ok(())
}
struct ApplyCtx<'a> {
    pre: &'a [Precondition],
    now: i64,
    tables: &'a HashMap<String, TableSpec>,
    client_op_id: Option<&'a str>,
    fallback_caller: &'a str,
}
fn apply_op(
    tx: &Transaction<'_>,
    op: &CommitOp,
    ctx: &ApplyCtx<'_>,
    r: &mut CommitResult,
) -> Result<(), CommitError> {
    let now = ctx.now;
    let tables = ctx.tables;
    let client_op_id = ctx.client_op_id;
    let stamp = |kind, actor, target, payload, r: &mut CommitResult| {
        push_ev(tx, r, EventStamp { kind, actor, target, payload, now, client_op_id })
    };
    use StoreEventKind::*;
    match op {
        CommitOp::PutNode { id, tags, owner, body } => {
            let id = opt_trimmed(id.as_deref()).unwrap_or_else(|| next_node_id(now));
            let raw_owner = owner.trim();
            let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
            let enc = enc_val(body, "node body")?;
            let has_tags: i64 = i64::from(!norm_tags.is_empty());
            let enc_tags =
                serde_json::to_string(&norm_tags).map_err(|e| CommitError::Validation(e.to_string()))?;
            let insert_owner = if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                ctx.fallback_caller
            } else {
                raw_owner
            };
            let sql = "INSERT INTO nodes (id,tags,owner,body,version,updated_at,deleted) VALUES (?1,?2,?3,?4,1,?5,0) \
                       ON CONFLICT(id) DO UPDATE SET \
                         tags = CASE WHEN ?6 != 0 THEN excluded.tags WHEN nodes.deleted = 1 THEN '[]' ELSE nodes.tags END, \
                         owner = CASE WHEN nodes.deleted = 1 THEN excluded.owner ELSE nodes.owner END, \
                         body = excluded.body, \
                         version = nodes.version + 1, \
                         updated_at = excluded.updated_at, \
                         deleted = 0";
            tx.execute(sql, params![&id, &enc_tags, insert_owner, &enc, now, has_tags])
                .map_err(csq("put node"))?;
            let n = tx
                .query_row(
                    &format!("SELECT {NODE_COLS} FROM nodes WHERE id=?1"),
                    params![&id],
                    row_to_node,
                )
                .map_err(csq("get node"))?;
            let event_actor = if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                n.owner.as_str()
            } else {
                raw_owner
            };
            sync_node_tag_index_tx(tx, &n.id, &n.tags, event_actor, now)
                .map_err(csq("sync node_tag_index"))?;
            let mut pl = node_put_event_payload(&n.id, &n.tags, &n.owner, n.version, &n.body);
            crate::policy::stamp_event_payload_scope(&mut pl, &n.id, &n.tags);
            stamp(NodePut.as_str(), event_actor, &n.id, &pl, r)?;
            r.nodes.push(n);
        }
        CommitOp::PatchNode { id, patch, actor } => {
            let id = id.trim();
            let raw_actor = actor.trim();
            let existing = tx
                .query_row(
                    &format!("SELECT {NODE_COLS} FROM nodes WHERE id=?1"),
                    params![id],
                    row_to_node,
                )
                .optional()
                .map_err(csq("get node for patch"))?;
            let n = match existing {
                Some(mut cur) if !cur.deleted => {
                    apply_json_merge_patch(&mut cur.body, patch)
                        .map_err(CommitError::Validation)?;
                    let enc = enc_val(&cur.body, "node body")?;
                    let next_ver = cur.version + 1;
                    tx.execute(
                        "UPDATE nodes SET body=?1, version=?2, updated_at=?3 WHERE id=?4 AND deleted=0",
                        params![&enc, next_ver as i64, now, id],
                    )
                    .map_err(csq("patch node"))?;
                    cur.version = next_ver;
                    cur.updated_at = now;
                    cur
                }
                prev => {
                    if !has_create_if_absent_node_pre(ctx.pre, id) {
                        return Err(CommitError::PreconditionFailed(format!(
                            "node '{id}' does not exist"
                        )));
                    }
                    let mut body = serde_json::json!({});
                    apply_json_merge_patch(&mut body, patch).map_err(CommitError::Validation)?;
                    let enc = enc_val(&body, "node body")?;
                    let insert_owner = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                        ctx.fallback_caller
                    } else {
                        raw_actor
                    };
                    let next_ver = prev.as_ref().map_or(1, |d| d.version + 1);
                    tx.execute(
                        "INSERT INTO nodes (id,tags,owner,body,version,updated_at,deleted) \
                         VALUES (?1,'[]',?2,?3,?4,?5,0) \
                         ON CONFLICT(id) DO UPDATE SET \
                           tags='[]', owner=excluded.owner, body=excluded.body, \
                           version=excluded.version, updated_at=excluded.updated_at, deleted=0",
                        params![id, insert_owner, &enc, next_ver as i64, now],
                    )
                    .map_err(csq("patch create node"))?;
                    sync_node_tag_index_tx(tx, id, &[], insert_owner, now)
                        .map_err(csq("sync node_tag_index"))?;
                    Node {
                        id: id.to_owned(),
                        tags: Vec::new(),
                        owner: insert_owner.to_owned(),
                        body,
                        version: next_ver,
                        updated_at: now,
                        deleted: false,
                    }
                }
            };
            let event_actor = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                n.owner.as_str()
            } else {
                raw_actor
            };
            let mut pl = node_put_event_payload(&n.id, &n.tags, &n.owner, n.version, &n.body);
            crate::policy::stamp_event_payload_scope(&mut pl, &n.id, &n.tags);
            stamp(NodePut.as_str(), event_actor, &n.id, &pl, r)?;
            r.nodes.push(n);
        }
        CommitOp::DeleteNode { id, actor } => {
            let id = id.trim();
            let deleted: Option<(String, String, String)> = tx
                .query_row(
                    "UPDATE nodes SET deleted=1,version=version+1,updated_at=?2 WHERE id=?1 AND deleted=0 RETURNING tags,owner,body",
                    params![id, now],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(csq("del node"))?;
            if let Some((raw_tags, owner, raw_body)) = deleted {
                let tags: Vec<String> = serde_json::from_str(&raw_tags).map_err(|e| {
                    CommitError::Backend(format!("decode deleted node '{id}' tags: {e}"))
                })?;
                let body: Value = serde_json::from_str(&raw_body).map_err(|e| {
                    CommitError::Backend(format!("decode deleted node '{id}' body: {e}"))
                })?;
                tx.execute("DELETE FROM node_tag_index WHERE node_id=?1", params![id])
                    .map_err(csq("del node_tag_index"))?;
                let mut pl = node_deleted_payload(id, None, &tags, &owner, &body);
                crate::policy::stamp_event_payload_scope(&mut pl, id, &tags);
                stamp(NodeDeleted.as_str(), actor.trim(), id, &pl, r)?;
            }
        }
        CommitOp::AddTags { id, tags, actor } => {
            let (id, actor) = (id.trim(), actor.trim());
            let add = normalize_tags(tags).map_err(CommitError::Validation)?;
            let cur = tx
                .query_row(
                    &format!("SELECT {NODE_COLS} FROM nodes WHERE id=?1 AND deleted=0"),
                    params![id],
                    row_to_node,
                )
                .optional()
                .map_err(csq("get node for add_tags"))?
                .ok_or_else(|| CommitError::Validation(format!("node '{id}' does not exist")))?;
            let mut added = Vec::new();
            let mut merged = cur.tags.clone();
            for t in add {
                if !merged.contains(&t) {
                    added.push(t.clone());
                    merged.push(t);
                }
            }
            merged.sort();
            merged.dedup();
            if added.is_empty() {
                r.nodes.push(cur);
            } else {
                let enc_tags = serde_json::to_string(&merged)
                    .map_err(|e| CommitError::Validation(e.to_string()))?;
                let next_ver = cur.version + 1;
                tx.execute(
                    "UPDATE nodes SET tags=?1, version=?2, updated_at=?3 WHERE id=?4 AND deleted=0",
                    params![&enc_tags, next_ver as i64, now, id],
                )
                .map_err(csq("add_tags update"))?;
                {
                    let mut ins = tx
                        .prepare_cached(
                            "INSERT OR IGNORE INTO node_tag_index (tag, node_id, source, created_at) VALUES (?1, ?2, ?3, ?4)",
                        )
                        .map_err(csq("add_tags index prep"))?;
                    for t in &added {
                        ins.execute(params![t, id, actor, now]).map_err(csq("add_tags index"))?;
                    }
                }
                let node = Node { tags: merged, version: next_ver, updated_at: now, ..cur };
                let mut pl = node_tags_event_payload(&node.id, &added, &node.tags, node.version);
                crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                stamp(NodeTagsAdded.as_str(), actor, &node.id, &pl, r)?;
                r.nodes.push(node);
            }
        }
        CommitOp::RemoveTags { id, tags, actor } => {
            let (id, actor) = (id.trim(), actor.trim());
            let rem = normalize_tags(tags).map_err(CommitError::Validation)?;
            let cur = tx
                .query_row(
                    &format!("SELECT {NODE_COLS} FROM nodes WHERE id=?1 AND deleted=0"),
                    params![id],
                    row_to_node,
                )
                .optional()
                .map_err(csq("get node for remove_tags"))?
                .ok_or_else(|| CommitError::Validation(format!("node '{id}' does not exist")))?;
            let mut removed = Vec::new();
            let mut kept = Vec::with_capacity(cur.tags.len());
            for t in &cur.tags {
                if rem.contains(t) {
                    removed.push(t.clone());
                } else {
                    kept.push(t.clone());
                }
            }
            if removed.is_empty() {
                r.nodes.push(cur);
            } else {
                let enc_tags = serde_json::to_string(&kept)
                    .map_err(|e| CommitError::Validation(e.to_string()))?;
                let next_ver = cur.version + 1;
                tx.execute(
                    "UPDATE nodes SET tags=?1, version=?2, updated_at=?3 WHERE id=?4 AND deleted=0",
                    params![&enc_tags, next_ver as i64, now, id],
                )
                .map_err(csq("remove_tags update"))?;
                {
                    let mut del = tx
                        .prepare_cached(
                            "DELETE FROM node_tag_index WHERE tag=?1 AND node_id=?2",
                        )
                        .map_err(csq("remove_tags index prep"))?;
                    for t in &removed {
                        del.execute(params![t, id]).map_err(csq("remove_tags index"))?;
                    }
                }
                let node = Node { tags: kept, version: next_ver, updated_at: now, ..cur };
                let mut pl = node_tags_event_payload(&node.id, &removed, &node.tags, node.version);
                crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                stamp(NodeTagsRemoved.as_str(), actor, &node.id, &pl, r)?;
                r.nodes.push(node);
            }
        }
        CommitOp::PutEdge { actor, src, dst, kind } => {
            let (s, d) = (src.trim(), dst.as_str());
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            tx.execute(
                "INSERT OR REPLACE INTO edges (src,dst,kind,created_at) VALUES (?1,?2,?3,?4)",
                params![s, &d, &k, now],
            )
            .map_err(csq("put edge"))?;
            let e = tx
                .query_row(
                    "SELECT src,dst,kind,created_at FROM edges WHERE src=?1 AND dst=?2 AND kind=?3",
                    params![s, &d, &k],
                    row_to_edge,
                )
                .map_err(csq("get edge"))?;
            let mut pl = edge_event_payload(&e.src, &e.dst, &e.kind);
            let raw_src_tags: Option<String> = tx
                .query_row("SELECT tags FROM nodes WHERE id=?1", params![&e.src], |row| row.get(0))
                .optional()
                .map_err(csq("get edge src tags"))?;
            let src_tags: Vec<String> = match raw_src_tags {
                Some(rt) => serde_json::from_str(&rt).map_err(|err| {
                    CommitError::Backend(format!("decode edge src '{}' tags: {err}", e.src))
                })?,
                None => Vec::new(),
            };
            crate::policy::stamp_event_payload_scope(&mut pl, &e.src, &src_tags);
            stamp(EdgePut.as_str(), actor.trim(), &d, &pl, r)?;
            r.edges.push(e);
        }
        CommitOp::DeleteEdge { actor, src, dst, kind } => {
            let (s, d) = (src.trim(), dst.as_str());
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            if tx
                .execute(
                    "DELETE FROM edges WHERE src=?1 AND dst=?2 AND kind=?3",
                    params![s, &d, &k],
                )
                .map_err(csq("del edge"))?
                > 0
            {
                let mut pl = edge_event_payload(s, &d, &k);
                let raw_src_tags: Option<String> = tx
                    .query_row("SELECT tags FROM nodes WHERE id=?1", params![s], |row| row.get(0))
                    .optional()
                    .map_err(csq("get edge src tags"))?;
                let src_tags: Vec<String> = match raw_src_tags {
                    Some(rt) => serde_json::from_str(&rt).map_err(|err| {
                        CommitError::Backend(format!("decode edge src '{s}' tags: {err}"))
                    })?,
                    None => Vec::new(),
                };
                crate::policy::stamp_event_payload_scope(&mut pl, s, &src_tags);
                stamp(EdgeDeleted.as_str(), actor.trim(), &d, &pl, r)?;
            }
        }
        CommitOp::EmitEvent { kind, actor, target, payload } => {
            stamp(kind, actor, target, payload, r)?;
        }
        CommitOp::TablePut { table, pk, values, actor, silent } => {
            let spec = tables.get(table).ok_or_else(|| {
                CommitError::Validation(format!("table '{table}' is not registered; call ensure_table first"))
            })?;
            apply_table_put(tx, spec, pk, values, (actor, *silent, now, client_op_id), r)?;
        }
        CommitOp::TablePatch { table, pk, fields, actor, silent } => {
            let spec = tables.get(table).ok_or_else(|| {
                CommitError::Validation(format!("table '{table}' is not registered; call ensure_table first"))
            })?;
            apply_table_patch(tx, spec, pk, fields, (actor, *silent, now, client_op_id), r)?;
        }
        CommitOp::TableDelete { table, pk, actor, silent } => {
            let mut introspected = None;
            let spec = resolve_existing_noncore_table_spec(tx, tables, table, &mut introspected)?;
            let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
            let sv = sql_val_to_sv(&pk).map_err(CommitError::Validation)?;
            let deleted_scope = if !silent
                && spec
                    .find_col(crate::policy::SCOPE_ID_FIELD)
                    .is_some_and(|c| c.ty == crate::orm::ColType::Text)
            {
                let scope_sql = format!(
                    "SELECT {} FROM {} WHERE {}=?1",
                    crate::policy::SCOPE_ID_FIELD,
                    spec.name,
                    spec.primary_key
                );
                match tx
                    .query_row(&scope_sql, params![&sv], |row| row.get::<_, Sv>(0))
                    .optional()
                    .map_err(csq("get table_delete scope_id"))?
                {
                    Some(Sv::Text(s)) => Some(crate::orm::SqlVal::Text(s)),
                    _ => None,
                }
            } else {
                None
            };
            let sql = format!("DELETE FROM {} WHERE {}=?1", spec.name, spec.primary_key);
            if tx.execute(&sql, params![sv]).map_err(csq("table_delete"))? > 0 {
                r.deleted_rows.push(DeletedRowRef { table: spec.name.clone(), pk: pk.clone() });
                if !silent {
                    let mut pl = table_event_payload(&spec.name, &pk, None, None);
                    crate::policy::stamp_table_event_payload_scope(&mut pl, deleted_scope.as_ref());
                    let target = table_event_target(&spec.name, &pk);
                    stamp(TableDeleted.as_str(), actor.trim(), &target, &pl, r)?;
                }
            }
        }
    }
    Ok(())
}

impl StoreBackend for SqliteBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.check_writable("ensure_table")?;
        spec.validate()?;
        if rw_read(&self.tables)
            .get(&spec.name)
            .is_some_and(|e| e.fully_declared && e.spec == *spec)
        {
            return Ok(());
        }
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let ensured = sqlite_ensure_table_tx(&mut conn, spec)?;
                rw_write(&self.tables).insert(spec.name.clone(), ensured);
                self.bump_reader_schema_gen();
                Ok::<_, String>(())
            },
            |e| is_sqlite_busy(e),
        )?;
        Ok(())
    }
    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        validate_commit_actors(None, ops)?;
        self.commit_with_meta(STORE_PRINCIPAL, pre, ops, &CommitMeta::default())
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.check_writable("commit").map_err(CommitError::Backend)?;
        validate_commit_actors(Some(caller), ops)?;
        let dedupe_key = match meta.client_op_id.as_deref() {
            Some(raw_id) => {
                let caller_clean =
                    validate_id("caller", caller).map_err(CommitError::Validation)?;
                let op_id = validate_client_op_id(raw_id).map_err(CommitError::Validation)?;
                let req_hash = match meta.request_hash.as_deref() {
                    Some(h) => validate_request_hash(h).map_err(CommitError::Validation)?,
                    None => compute_commit_request_hash(pre, ops, None),
                };
                Some((caller_clean.to_owned(), op_id, req_hash))
            }
            None => None,
        };
        validate_commit_inputs(pre, ops)?;
        let tables = self.tables_snapshot();
        let limits = *rw_read(&self.dedupe_limits);
        let now = (self.clock)();
        let res = retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("tx"))?;
                if let Some((ref c_id, ref op_id, ref req_hash)) = dedupe_key {
                    if let Some(existing) =
                        load_op_dedupe_row(&tx, c_id, op_id).map_err(CommitError::Backend)?
                    {
                        return eval_existing_commit_dedupe(existing, op_id, req_hash);
                    }
                }
                for p in pre {
                    check_pre(&tx, p, &tables)?;
                }
                let ctx = ApplyCtx {
                    pre,
                    now,
                    tables: &tables,
                    client_op_id: dedupe_key.as_ref().map(|(_, op_id, _)| op_id.as_str()),
                    fallback_caller: caller,
                };
                let mut r = CommitResult::default();
                for op in ops {
                    apply_op(&tx, op, &ctx, &mut r)?;
                }
                let mutated = mutated_tables_from_result(&r);
                if !mutated.is_empty() {
                    sqlite_bump_table_revs_tx(&tx, &mutated).map_err(CommitError::Backend)?;
                }
                r.head_seq =
                    r.events.last().map_or_else(|| query_head_seq(&tx).unwrap_or(0), |e| e.seq);
                if let Some((ref c_id, ref op_id, ref req_hash)) = dedupe_key {
                    r.client_op_id = Some(op_id.clone());
                    prune_op_dedupe_before_insert_tx(&tx, now, limits)?;
                    let outcome_json = encode_bounded_commit_outcome(&r);
                    tx.execute(
                        "INSERT INTO op_dedupe \
                         (caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, 'committed', ?4, ?5, NULL, '', ?6, ?6)",
                        params![
                            c_id,
                            op_id,
                            req_hash,
                            r.head_seq.min(i64::MAX as u64) as i64,
                            &outcome_json,
                            now,
                        ],
                    )
                    .map_err(csq("insert op_dedupe"))?;
                }
                tx.commit().map_err(csq("commit"))?;
                Ok(r)
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )?;
        if !res.deduped && !res.events.is_empty() {
            self.last_notified_seq.fetch_max(res.head_seq, Ordering::AcqRel);
            notify_events(&self.hub, res.head_seq, &res.events);
        }
        Ok(res)
    }
    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let row = self
            .with_read_conn(|c| load_op_dedupe_row(c, caller, &op_id))
            .map_err(CommitError::Backend)?;
        row.map(|r| eval_existing_commit_dedupe(r, &op_id, &req_hash)).transpose()
    }
    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.check_writable("reserve_op").map_err(CommitError::Backend)?;
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let limits = *rw_read(&self.dedupe_limits);
        let now = (self.clock)();
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("reserve_op tx"))?;
                if let Some(mut existing) =
                    load_op_dedupe_row(&tx, caller, &op_id).map_err(CommitError::Backend)?
                {
                    if existing.boot_id.is_empty() {
                        return Err(CommitError::IdempotencyConflict(format!(
                            "client_op_id '{op_id}' was already used for a store commit"
                        )));
                    }
                    if existing.request_hash != req_hash {
                        return Err(CommitError::IdempotencyConflict(format!(
                            "client_op_id '{op_id}' was already used with a different request payload"
                        )));
                    }
                    let resolved =
                        resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
                    if existing.status == OpStatusKind::Pending && resolved == OpStatusKind::Unknown
                    {
                        seal_expired_op_tx(&tx, caller, &op_id, now)?;
                        existing.status = OpStatusKind::Unknown;
                        existing.updated_at = now;
                        tx.commit().map_err(csq("seal stale pending op commit"))?;
                    }
                    return Ok(OpReserveResult::Existing {
                        record: existing.into_status_record(&op_id, now),
                    });
                }
                prune_op_dedupe_before_insert_tx(&tx, now, limits)?;
                let lease_expires_at = op_lease_expires_at(now);
                tx.execute(
                    "INSERT INTO op_dedupe \
                     (caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms) \
                     VALUES (?1, ?2, ?3, 'pending', NULL, NULL, NULL, ?4, ?5, ?5, ?6)",
                    params![caller, &op_id, &req_hash, &boot_id, now, lease_expires_at],
                )
                .map_err(csq("insert pending op"))?;
                tx.commit().map_err(csq("reserve_op commit"))?;
                Ok(OpReserveResult::Reserved)
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )
    }
    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        self.check_writable("renew_op").map_err(CommitError::Backend)?;
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let lease_expires_at = op_lease_expires_at(now);
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("renew_op tx"))?;
                let mut existing = load_op_dedupe_row(&tx, caller, &op_id)
                    .map_err(CommitError::Backend)?
                    .ok_or_else(|| {
                        CommitError::PreconditionFailed(format!(
                            "operation '{op_id}' is not reserved"
                        ))
                    })?;
                let resolved =
                    resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
                let boot_mismatch = existing.boot_id != boot_id;
                if !boot_mismatch
                    && existing.status == OpStatusKind::Pending
                    && resolved == OpStatusKind::Unknown
                {
                    seal_expired_op_tx(&tx, caller, &op_id, now)?;
                    tx.commit().map_err(csq("seal stale pending op commit"))?;
                } else if resolved == OpStatusKind::Pending && !boot_mismatch {
                    tx.execute(
                        "UPDATE op_dedupe SET lease_expires_at_ms = ?3, updated_at = ?4 \
                         WHERE caller = ?1 AND client_op_id = ?2",
                        params![caller, &op_id, lease_expires_at, now],
                    )
                    .map_err(csq("renew_op update"))?;
                    tx.commit().map_err(csq("renew_op commit"))?;
                    existing.lease_expires_at_ms = Some(lease_expires_at);
                    existing.updated_at = now;
                    return Ok(existing.into_status_record(&op_id, now));
                }
                Err(CommitError::IdempotencyConflict(format!(
                    "operation '{op_id}' cannot be renewed (status={}, boot mismatch={boot_mismatch})",
                    resolved.as_str(),
                )))
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )
    }
    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.check_writable("complete_op").map_err(CommitError::Backend)?;
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let (status, seq_opt, outcome_str, err_opt) = match completion {
            OpCompletion::Committed { seq, outcome } => {
                (OpStatusKind::Committed, seq, Some(encode_bounded_op_outcome(&outcome)), None)
            }
            OpCompletion::Rejected { error, outcome } => {
                let bounded_err: String = error.chars().take(2048).collect();
                (
                    OpStatusKind::Rejected,
                    None,
                    outcome.as_ref().map(encode_bounded_op_outcome),
                    Some(bounded_err),
                )
            }
        };
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("complete_op tx"))?;
                let existing = load_op_dedupe_row(&tx, caller, &op_id)
                    .map_err(CommitError::Backend)?
                    .ok_or_else(|| {
                        CommitError::PreconditionFailed(format!(
                            "operation '{op_id}' is not reserved"
                        ))
                    })?;
                let resolved =
                    resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
                let boot_mismatch = existing.boot_id != boot_id;
                if resolved != OpStatusKind::Pending || boot_mismatch {
                    if !boot_mismatch
                        && existing.status == OpStatusKind::Pending
                        && resolved == OpStatusKind::Unknown
                    {
                        seal_expired_op_tx(&tx, caller, &op_id, now)?;
                        tx.commit().map_err(csq("seal stale pending op commit"))?;
                    }
                    return Err(CommitError::IdempotencyConflict(format!(
                        "operation '{op_id}' cannot be finalized (status={}, boot mismatch={boot_mismatch})",
                        resolved.as_str(),
                    )));
                }
                let seq_sql = seq_opt.map(|s| s.min(i64::MAX as u64) as i64);
                tx.execute(
                    "UPDATE op_dedupe \
                     SET status = ?3, seq = ?4, outcome_json = ?5, error = ?6, updated_at = ?7 \
                     WHERE caller = ?1 AND client_op_id = ?2",
                    params![
                        caller,
                        &op_id,
                        status.as_str(),
                        seq_sql,
                        outcome_str.as_deref(),
                        err_opt.as_deref(),
                        now,
                    ],
                )
                .map_err(csq("complete_op update"))?;
                tx.commit().map_err(csq("complete_op commit"))?;
                let outcome =
                    outcome_str.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
                Ok(OpStatusRecord {
                    client_op_id: op_id.clone(),
                    status,
                    seq: seq_opt,
                    outcome,
                    error: err_opt.clone(),
                    created_at: existing.created_at,
                    updated_at: now,
                })
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )
    }
    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        self.check_writable("fail_op_unknown").map_err(CommitError::Backend)?;
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("fail_op_unknown tx"))?;
                let Some(mut existing) =
                    load_op_dedupe_row(&tx, caller, &op_id).map_err(CommitError::Backend)?
                else {
                    return Ok(None);
                };
                if existing.status != OpStatusKind::Pending || existing.boot_id != boot_id {
                    return Ok(None);
                }
                let resolved =
                    resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
                seal_expired_op_tx(&tx, caller, &op_id, now)?;
                tx.commit().map_err(csq("fail_op_unknown commit"))?;
                if resolved == OpStatusKind::Unknown {
                    return Ok(None);
                }
                existing.status = OpStatusKind::Unknown;
                existing.updated_at = now;
                Ok(Some(existing.into_status_record(&op_id, now)))
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )
    }
    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let caller = validate_id("caller", caller)?;
        let op_id = validate_client_op_id(client_op_id)?;
        if !current_boot_id.is_empty() {
            validate_boot_id(current_boot_id)?;
        }
        let now = (self.clock)();
        self.with_read_conn(|c| {
            Ok(load_op_dedupe_row(c, caller, &op_id)?
                .map(|row| row.into_status_record(&op_id, now)))
        })
    }
    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        self.prune_events_before_or_at(through_seq)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        match req {
            StoreRead::Snapshot { reads } => {
                validate_snapshot_reads(&reads)?;
                self.with_read_tx("snapshot read tx", |tx| {
                    // First SELECT pins the repeatable-read WAL snapshot for all reads below.
                    let meta = read_sync_meta_conn(tx)?;
                    let mut results = Vec::with_capacity(reads.len());
                    for sub in &reads {
                        results.push(self.read_single_conn(tx, sub.clone())?);
                    }
                    Ok(StoreReadResult::Snapshot(StoreSnapshot {
                        store_uid: meta.store_uid,
                        schema_version: meta.schema_version,
                        seq: meta.head_seq,
                        events_floor_seq: meta.events_floor_seq,
                        results,
                    }))
                })
            }
            single => self.with_read_conn(|c| self.read_single_conn(c, single.clone())),
        }
    }
    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        let cap = limit.clamp(1, 5000) as i64;
        self.with_read_conn(|c| match after_id {
            Some(cursor) => query_rows(
                c,
                "SELECT id,tags,owner,body,version,updated_at,deleted FROM nodes WHERE deleted=0 AND id>?1 ORDER BY id ASC LIMIT ?2",
                vec![Sv::Text(cursor.to_string()), Sv::Integer(cap)],
                "active_nodes_page",
                row_to_node,
            ),
            None => query_rows(
                c,
                "SELECT id,tags,owner,body,version,updated_at,deleted FROM nodes WHERE deleted=0 ORDER BY id ASC LIMIT ?1",
                vec![Sv::Integer(cap)],
                "active_nodes_page",
                row_to_node,
            ),
        })
    }
    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        self.with_read_tx("tagged_page tx", |tx| sqlite_query_tagged_page(tx, req))
    }
    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        self.with_read_tx("incoming_tree tx", |tx| sqlite_query_incoming_tree(tx, req))
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        spec.validate()?;
        let req_table = match &req {
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => table,
            _ => return Err("try_read_table only supports TableGet and TableQuery".into()),
        };
        if *req_table != spec.name {
            return Err(format!("table mismatch: expected '{}', got '{req_table}'", spec.name));
        }
        self.with_read_conn(|c| {
            let Some(existing) = sqlite_introspect_table(c, &spec.name)? else {
                return Ok(None);
            };
            match &req {
                StoreRead::TableGet { pk, .. } => {
                    orm_table_get_with(c, spec, pk.clone(), Some(&existing))
                        .map(|row| Some(StoreReadResult::TableRow(row)))
                }
                StoreRead::TableQuery { query, .. } => {
                    orm_table_query_with(c, spec, query, Some(&existing))
                        .map(|rows| Some(StoreReadResult::TableRows(rows)))
                }
                _ => unreachable!(),
            }
        })
    }
    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let clean = validate_table_revs_request(tables)?;
        if clean.is_empty() {
            return Ok(Some(BTreeMap::new()));
        }
        self.with_read_conn(|c| sqlite_read_table_revs(c, &clean)).map(Some)
    }
    fn subscribe(&self, hs: &[Handle]) -> StoreSubscription {
        self.sub_inner(hs, false, None)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.sub_inner(&[], true, None)
    }
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        self.sub_inner(handles.unwrap_or(&[]), handles.is_none(), Some(filter.clone()))
    }
    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        let id = id.trim();
        if id.is_empty() {
            return None;
        }
        self.with_read_conn(|c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT tags FROM nodes WHERE id=?1 AND deleted=1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sq("deleted_node_tags"))?;
            Ok(raw.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok()))
        })
        .ok()
        .flatten()
    }
    fn isolate_edge_kind(&self, kind: &str) {
        self.hub.isolate_edge_kind(kind);
    }
    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.hub.isolated_edge_kinds()
    }
    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn now_ms(&self) -> i64 {
        (self.clock)()
    }
    fn after_cursor(&self) -> Result<u64, String> {
        self.with_read_conn(read_after_cursor_conn)
    }
    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let clamped = seq.min(i64::MAX as u64) as i64;
        self.with_write_conn("advance_after_cursor", |c| {
            c.execute(
                "INSERT INTO store_meta (key, value) VALUES ('after_cursor', CAST(?1 AS TEXT)) \
                 ON CONFLICT(key) DO UPDATE SET value = CAST(MAX(CAST(store_meta.value AS INTEGER), ?1) AS TEXT)",
                params![clamped],
            )
            .map_err(sq("advance_after_cursor"))?;
            let raw: String = c
                .query_row(
                    "SELECT value FROM store_meta WHERE key = 'after_cursor'",
                    [],
                    |r| r.get(0),
                )
                .map_err(sq("read after_cursor"))?;
            Ok(raw.trim().parse::<u64>().unwrap_or(seq))
        })
    }
    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        self.check_writable("advance_after_cursor_fenced").map_err(CommitError::Backend)?;
        let key = validate_lease_fence_args(lease_key, fencing_token)?;
        let clamped = seq.min(i64::MAX as u64) as i64;
        let now = (self.clock)();
        retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(csq("advance_after_cursor_fenced tx"))?;
                let lease_row: Option<(Vec<String>, Value)> = tx
                    .query_row(
                        "SELECT tags, body FROM nodes WHERE id=?1 AND deleted=0",
                        params![key],
                        |r| {
                            let tags_raw: String = r.get(0)?;
                            let body_raw: String = r.get(1)?;
                            let tags: Vec<String> =
                                sq_row(serde_json::from_str(&tags_raw).map_err(|e| e.to_string()))?;
                            let body: Value =
                                sq_row(serde_json::from_str(&body_raw).map_err(|e| e.to_string()))?;
                            Ok((tags, body))
                        },
                    )
                    .optional()
                    .map_err(csq("read lease node"))?;
                verify_lease_fence(
                    key,
                    fencing_token,
                    lease_row.as_ref().map(|(t, b)| (t.as_slice(), b)),
                    now,
                )?;
                tx.execute(
                    "INSERT INTO store_meta (key, value) VALUES ('after_cursor', CAST(?1 AS TEXT)) \
                     ON CONFLICT(key) DO UPDATE SET value = CAST(MAX(CAST(store_meta.value AS INTEGER), ?1) AS TEXT)",
                    params![clamped],
                )
                .map_err(csq("advance_after_cursor_fenced"))?;
                let raw: String = tx
                    .query_row(
                        "SELECT value FROM store_meta WHERE key = 'after_cursor'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(csq("read after_cursor"))?;
                let next = raw.trim().parse::<u64>().map_err(|e| {
                    CommitError::Backend(format!("invalid store_meta.after_cursor '{raw}': {e}"))
                })?;
                tx.commit().map_err(csq("advance_after_cursor_fenced commit"))?;
                Ok(next)
            },
            |e| matches!(e, CommitError::Backend(m) if is_sqlite_busy(m)),
        )
    }
    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &crate::scratch::ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        crate::scratch::simulate_scratch_on_backend(Some(self), known_tables, req)
    }
    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &crate::scratch::ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        crate::scratch::simulate_scratch_on_backend(None, known_tables, req)
    }
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        if matches!(action, StoreFileAction::Write { .. } | StoreFileAction::Delete) {
            self.check_writable("file_action")?;
        }
        let rel = crate::backend::validate_store_relative_path(path)?;
        if let StoreFileAction::Write { ref data, .. } = action {
            if data.len() > crate::backend::MAX_STORE_FILE_ACTION_BYTES {
                return Err(format!(
                    "store file_action write exceeds {} bytes limit (got {})",
                    crate::backend::MAX_STORE_FILE_ACTION_BYTES,
                    data.len()
                ));
            }
        }
        let Some(base_dir) = self.path.as_deref().and_then(Path::parent) else {
            let mut files = lock_or_recover(&self.mem_files);
            return Ok(match action {
                StoreFileAction::Write { data, overwrite } => {
                    if !overwrite {
                        if let Some(existing) = files.get(&rel) {
                            return Ok(StoreFileResult::Written {
                                wrote: false,
                                size_bytes: u64::try_from(existing.len()).unwrap_or(u64::MAX),
                            });
                        }
                    }
                    let size_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
                    files.insert(rel, data);
                    StoreFileResult::Written { wrote: true, size_bytes }
                }
                StoreFileAction::Read => StoreFileResult::Bytes { data: files.get(&rel).cloned() },
                StoreFileAction::Delete => {
                    StoreFileResult::Deleted { deleted: files.remove(&rel).is_some() }
                }
                StoreFileAction::Exists => {
                    StoreFileResult::Exists { exists: files.contains_key(&rel) }
                }
            });
        };
        sqlite_file_action_on_disk(base_dir, &rel, action)
    }
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let primary_base =
            self.path.as_deref().and_then(|p| p.file_name()).and_then(|s| s.to_str());
        let clean = validate_sibling_filename(filename, primary_base)?;
        {
            let guard = lock_or_recover(&self.siblings);
            if let Some(cached) = guard.get(&clean) {
                return Ok(Some(Arc::clone(cached) as Arc<dyn StoreBackend>));
            }
            if guard.len() >= crate::backend::MAX_SIBLING_STORES {
                return Err(format!(
                    "sibling store limit ({}) exceeded; cannot open '{clean}'",
                    crate::backend::MAX_SIBLING_STORES
                ));
            }
        }
        let opened = match self.path.as_deref() {
            Some(p) => {
                let base_dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                let target = ensure_no_symlink_components(base_dir, &clean)?;
                if let Ok(m) = std::fs::symlink_metadata(&target) {
                    if !m.is_file() {
                        return Err(format!(
                            "sibling store target '{}' exists and is not a regular file",
                            target.display()
                        ));
                    }
                }
                let existed = target.exists();
                if self.read_only {
                    if !existed {
                        return Ok(None);
                    }
                    let mut sib = SqliteBackend::open_read_only(&target)?;
                    if base_dir.exists() {
                        verify_parent_within_base(base_dir, base_dir)?;
                    }
                    sib.clock = Arc::clone(&self.clock);
                    Arc::new(sib)
                } else {
                    let mut sib = SqliteBackend::open(&target)?;
                    if base_dir.exists() {
                        verify_parent_within_base(base_dir, base_dir)?;
                    }
                    if !existed {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(
                                &target,
                                std::fs::Permissions::from_mode(0o600),
                            );
                        }
                    }
                    sib.clock = Arc::clone(&self.clock);
                    Arc::new(sib)
                }
            }
            None => {
                if self.read_only {
                    return Ok(None);
                }
                let mut sib = SqliteBackend::open_in_memory()?;
                sib.clock = Arc::clone(&self.clock);
                Arc::new(sib)
            }
        };
        let mut guard = lock_or_recover(&self.siblings);
        if let Some(existing) = guard.get(&clean) {
            return Ok(Some(Arc::clone(existing) as Arc<dyn StoreBackend>));
        }
        if guard.len() >= crate::backend::MAX_SIBLING_STORES {
            return Err(format!(
                "sibling store limit ({}) exceeded; cannot open '{clean}'",
                crate::backend::MAX_SIBLING_STORES
            ));
        }
        let entry = guard.entry(clean).or_insert(opened);
        Ok(Some(Arc::clone(entry) as Arc<dyn StoreBackend>))
    }
    fn drop_table(&self, table: &str) -> Result<bool, String> {
        self.check_writable("drop_table")?;
        let clean = crate::backend::validate_droppable_table(table)?;
        let existed = retry_if(
            || {
                let mut conn = lock_or_recover(&self.conn);
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sq("drop_table tx"))?;
                let had = sqlite_introspect_table(&tx, &clean)?.is_some();
                if had {
                    tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{clean}\""))
                        .map_err(sq("drop_table"))?;
                    tx.execute(
                        "DELETE FROM store_meta WHERE key = ?1",
                        params![crate::export::table_spec_meta_key(&clean)],
                    )
                    .map_err(sq("drop_table meta"))?;
                    sqlite_bump_table_revs_tx(&tx, &BTreeSet::from([clean.as_str()]))?;
                    bump_schema_version_conn(&tx)?;
                }
                tx.commit().map_err(sq("drop_table commit"))?;
                rw_write(&self.tables).remove(&clean);
                if had {
                    self.bump_reader_schema_gen();
                }
                Ok::<_, String>(had)
            },
            |e| is_sqlite_busy(e),
        )?;
        Ok(existed)
    }
    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        use crate::export::StoreExportRequest;
        match req {
            StoreExportRequest::Blobs { after_path, limit } => {
                let files = lock_or_recover(&self.mem_files);
                crate::sqlite_export::sqlite_export_blobs(
                    self.path.as_deref(),
                    &files,
                    after_path.as_deref(),
                    limit,
                )
            }
            StoreExportRequest::Manifest { include_blobs } => {
                let blob_count = if include_blobs {
                    let files = lock_or_recover(&self.mem_files);
                    Some(crate::sqlite_export::sqlite_count_blobs(self.path.as_deref(), &files)?)
                } else {
                    None
                };
                let registered = self.declared_tables_snapshot();
                self.with_read_tx("export manifest", |tx| {
                    crate::sqlite_export::sqlite_export_db(
                        tx,
                        &registered,
                        StoreExportRequest::Manifest { include_blobs },
                        blob_count,
                    )
                })
            }
            other => {
                let registered = self.declared_tables_snapshot();
                self.with_read_conn(|c| {
                    crate::sqlite_export::sqlite_export_db(c, &registered, other.clone(), None)
                })
            }
        }
    }
}

fn ensure_no_symlink_components(base_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    if let Ok(m) = std::fs::metadata(base_dir) {
        if !m.is_dir() {
            return Err(format!("store base dir '{}' must be a directory", base_dir.display()));
        }
    }
    let mut cur = base_dir.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(format!("refusing symlink in store path '{}'", cur.display()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("stat '{}': {e}", cur.display())),
        }
    }
    Ok(cur)
}

fn verify_parent_within_base(base_dir: &Path, parent: &Path) -> Result<(), String> {
    let base_canon = std::fs::canonicalize(base_dir)
        .map_err(|e| format!("canonicalize base_dir '{}': {e}", base_dir.display()))?;
    let parent_canon = std::fs::canonicalize(parent)
        .map_err(|e| format!("canonicalize parent '{}': {e}", parent.display()))?;
    if !parent_canon.starts_with(&base_canon) {
        return Err(format!(
            "store file path '{}' escapes state dir '{}'",
            parent_canon.display(),
            base_canon.display()
        ));
    }
    Ok(())
}

fn sqlite_file_action_on_disk(
    base_dir: &Path,
    rel: &str,
    action: StoreFileAction,
) -> Result<StoreFileResult, String> {
    use std::io::{Read, Write};
    let target = ensure_no_symlink_components(base_dir, rel)?;
    match action {
        StoreFileAction::Write { data, overwrite } => {
            if !overwrite {
                match std::fs::symlink_metadata(&target) {
                    Ok(m) => {
                        if m.file_type().is_symlink() || !m.is_file() {
                            return Err(format!(
                                "store target '{}' exists and is not a regular file",
                                target.display()
                            ));
                        }
                        return Ok(StoreFileResult::Written { wrote: false, size_bytes: m.len() });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("stat '{}': {e}", target.display())),
                }
            }
            let parent = target
                .parent()
                .ok_or_else(|| format!("missing parent for '{}'", target.display()))?;
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all '{}': {e}", parent.display()))?;
            // Re-check no symlink along created components and verify canonical confinement.
            let _ = ensure_no_symlink_components(base_dir, rel)?;
            verify_parent_within_base(base_dir, parent)?;

            let mut tmp = tempfile::Builder::new()
                .prefix(".store_file_")
                .tempfile_in(parent)
                .map_err(|e| format!("create temp file in '{}': {e}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
            }
            tmp.write_all(&data).map_err(|e| format!("write temp file: {e}"))?;
            tmp.as_file().sync_all().map_err(|e| format!("sync temp file: {e}"))?;
            let size_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
            if overwrite {
                tmp.persist(&target).map_err(|e| format!("persist '{}': {}", target.display(), e.error))?;
                Ok(StoreFileResult::Written { wrote: true, size_bytes })
            } else {
                match tmp.persist_noclobber(&target) {
                    Ok(_) => Ok(StoreFileResult::Written { wrote: true, size_bytes }),
                    Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let m = std::fs::symlink_metadata(&target)
                            .map_err(|err| format!("stat existing '{}': {err}", target.display()))?;
                        if m.file_type().is_symlink() || !m.is_file() {
                            return Err(format!(
                                "store target '{}' exists and is not a regular file",
                                target.display()
                            ));
                        }
                        Ok(StoreFileResult::Written { wrote: false, size_bytes: m.len() })
                    }
                    Err(e) => Err(format!("persist_noclobber '{}': {}", target.display(), e.error)),
                }
            }
        }
        StoreFileAction::Read => {
            let sym_meta = match std::fs::symlink_metadata(&target) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(StoreFileResult::Bytes { data: None });
                }
                Err(e) => return Err(format!("stat '{}': {e}", target.display())),
            };
            if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
                return Err(format!("store target '{}' is not a regular file", target.display()));
            }
            if let Some(parent) = target.parent() {
                verify_parent_within_base(base_dir, parent)?;
            }
            if sym_meta.len() > u64::try_from(crate::backend::MAX_STORE_FILE_ACTION_BYTES).unwrap_or(u64::MAX) {
                return Err(format!("store file '{}' exceeds max read size", target.display()));
            }
            let mut f = std::fs::File::open(&target)
                .map_err(|e| format!("open '{}': {e}", target.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let fd_meta = f.metadata().map_err(|e| format!("fstat '{}': {e}", target.display()))?;
                if fd_meta.dev() != sym_meta.dev() || fd_meta.ino() != sym_meta.ino() {
                    return Err(format!("store file '{}' changed across open", target.display()));
                }
            }
            let mut buf = Vec::with_capacity(usize::try_from(sym_meta.len()).unwrap_or(0));
            f.read_to_end(&mut buf).map_err(|e| format!("read '{}': {e}", target.display()))?;
            Ok(StoreFileResult::Bytes { data: Some(buf) })
        }
        StoreFileAction::Delete => {
            let sym_meta = match std::fs::symlink_metadata(&target) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(StoreFileResult::Deleted { deleted: false });
                }
                Err(e) => return Err(format!("stat '{}': {e}", target.display())),
            };
            if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
                return Err(format!("store target '{}' is not a regular file", target.display()));
            }
            if let Some(parent) = target.parent() {
                verify_parent_within_base(base_dir, parent)?;
            }
            match std::fs::remove_file(&target) {
                Ok(()) => Ok(StoreFileResult::Deleted { deleted: true }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Ok(StoreFileResult::Deleted { deleted: false })
                }
                Err(e) => Err(format!("remove '{}': {e}", target.display())),
            }
        }
        StoreFileAction::Exists => match std::fs::symlink_metadata(&target) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(format!("refusing symlink in store path '{}'", target.display()));
                }
                if let Some(parent) = target.parent() {
                    verify_parent_within_base(base_dir, parent)?;
                }
                Ok(StoreFileResult::Exists { exists: m.is_file() })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(StoreFileResult::Exists { exists: false })
            }
            Err(e) => Err(format!("stat '{}': {e}", target.display())),
        },
    }
}

/// Options controlling domain-free [`SqliteBackend::compact`] pruning and reclamation.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompactOptions {
    pub event_kind: Option<String>,
    pub target_prefix: Option<String>,
    pub keep_latest_per_target: Option<usize>,
    pub prune_node_ids: Vec<String>,
    pub purge_deleted_nodes: bool,
    pub purge_orphan_edges: bool,
    #[serde(default)]
    pub drop_empty_tables: Vec<String>,
    pub vacuum: bool,
    pub dry_run: bool,
}

/// Summary report emitted by [`SqliteBackend::compact`] and [`compact_sqlite_store`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompactReport {
    pub dry_run: bool,
    pub nodes_before: u64,
    pub nodes_after: u64,
    pub nodes_deleted: u64,
    pub orphan_tag_index_deleted: u64,
    pub edges_deleted: u64,
    pub events_before: u64,
    pub events_after: u64,
    pub events_deleted: u64,
    pub head_seq_before: u64,
    pub head_seq_after: u64,
    pub after_cursor: u64,
    pub db_bytes_before: u64,
    pub db_bytes_after: u64,
    pub wal_bytes_before: u64,
    pub wal_bytes_after: u64,
    pub vacuumed: bool,
    pub wal_checkpoint_busy: bool,
    #[serde(default)]
    pub tables_dropped: Vec<String>,
}

struct ValidatedCompactOptions {
    event_kind: Option<String>,
    target_prefix: Option<String>,
    keep_latest_per_target: Option<usize>,
    prune_node_ids: Vec<String>,
    purge_deleted_nodes: bool,
    purge_orphan_edges: bool,
    drop_empty_tables: Vec<String>,
    vacuum: bool,
    dry_run: bool,
}

fn validate_opt_non_empty(flag: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(format!("{flag} must not be empty"))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

fn validate_compact_options(opts: &CompactOptions) -> Result<ValidatedCompactOptions, String> {
    let event_kind = validate_opt_non_empty("--event-kind", opts.event_kind.as_deref())?;
    let target_prefix = validate_opt_non_empty("--target-prefix", opts.target_prefix.as_deref())?;
    if opts.keep_latest_per_target.is_some() && event_kind.is_none() && target_prefix.is_none() {
        return Err("--keep-latest-per-target requires --event-kind or --target-prefix".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut prune_node_ids = Vec::with_capacity(opts.prune_node_ids.len());
    for raw in &opts.prune_node_ids {
        let id = validate_id("prune node id", raw)?;
        if seen.insert(id.to_string()) {
            prune_node_ids.push(id.to_string());
        }
    }
    let mut seen_tbls = std::collections::BTreeSet::new();
    let mut drop_empty_tables = Vec::with_capacity(opts.drop_empty_tables.len());
    for raw in &opts.drop_empty_tables {
        let tbl = validate_sql_ident("drop empty table", raw.trim())?;
        if crate::orm::is_builtin_store_table(tbl) {
            return Err(format!("cannot drop core store table '{tbl}'"));
        }
        if seen_tbls.insert(tbl.to_string()) {
            drop_empty_tables.push(tbl.to_string());
        }
    }
    Ok(ValidatedCompactOptions {
        event_kind,
        target_prefix,
        keep_latest_per_target: opts.keep_latest_per_target,
        prune_node_ids,
        purge_deleted_nodes: opts.purge_deleted_nodes,
        purge_orphan_edges: opts.purge_orphan_edges,
        drop_empty_tables,
        vacuum: opts.vacuum,
        dry_run: opts.dry_run,
    })
}

fn build_event_filter_sql(
    kind: Option<&str>,
    prefix: Option<&str>,
    start_idx: usize,
) -> (String, Vec<Sv>) {
    let mut clauses = Vec::new();
    let mut args = Vec::new();
    if let Some(k) = kind {
        args.push(Sv::Text(k.to_string()));
        clauses.push(format!("kind = ?{}", start_idx + args.len() - 1));
    }
    if let Some(p) = prefix {
        let char_len = p.chars().count() as i64;
        args.push(Sv::Integer(char_len));
        let len_idx = start_idx + args.len() - 1;
        args.push(Sv::Text(p.to_string()));
        let pfx_idx = start_idx + args.len() - 1;
        clauses.push(format!("substr(target, 1, ?{len_idx}) = ?{pfx_idx}"));
    }
    (clauses.join(" AND "), args)
}

fn sql_in_placeholders(start_idx: usize, count: usize) -> String {
    (0..count)
        .map(|i| format!("?{}", start_idx + i))
        .collect::<Vec<_>>()
        .join(",")
}

fn file_sizes(path: Option<&Path>) -> (u64, u64) {
    let Some(p) = path else {
        return (0, 0);
    };
    let db = std::fs::metadata(p).map_or(0, |m| m.len());
    let wal_path = PathBuf::from(format!("{}-wal", p.display()));
    let wal = std::fs::metadata(&wal_path).map_or(0, |m| m.len());
    (db, wal)
}

fn read_after_cursor_conn(c: &Connection) -> Result<u64, String> {
    let raw: Option<String> = c
        .query_row("SELECT value FROM store_meta WHERE key = 'after_cursor'", [], |r| r.get(0))
        .optional()
        .map_err(sq("after_cursor"))?;
    Ok(raw.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0))
}

fn count_query_u64(c: &Connection, sql: &str, args: Vec<Sv>, lbl: &'static str) -> Result<u64, String> {
    c.query_row(sql, params_from_iter(args), |r| u64_col(r, 0)).map_err(sq(lbl))
}

fn compact_dry_run_conn(
    c: &Connection,
    path: Option<&Path>,
    opts: &ValidatedCompactOptions,
) -> Result<CompactReport, String> {
    let (db_bytes_before, wal_bytes_before) = file_sizes(path);
    let nodes_before = count_query_u64(c, "SELECT COUNT(*) FROM nodes", vec![], "nodes_before")?;
    let events_before = count_query_u64(c, "SELECT COUNT(*) FROM events", vec![], "events_before")?;
    let head_seq_before = query_head_seq(c)?;
    let after_cursor = read_after_cursor_conn(c)?;

    let mut node_clauses = Vec::new();
    let mut node_args = Vec::new();
    if !opts.prune_node_ids.is_empty() {
        let ph = sql_in_placeholders(1, opts.prune_node_ids.len());
        node_args.extend(opts.prune_node_ids.iter().cloned().map(Sv::Text));
        node_clauses.push(format!("id IN ({ph})"));
    }
    if opts.purge_deleted_nodes {
        node_clauses.push("deleted != 0".to_string());
    }
    let nodes_deleted = if node_clauses.is_empty() {
        0
    } else {
        let sql = format!("SELECT COUNT(*) FROM nodes WHERE {}", node_clauses.join(" OR "));
        count_query_u64(c, &sql, node_args, "dry_run nodes_deleted")?
    };

    let mut nti_clauses = Vec::new();
    let mut nti_args = Vec::new();
    if !opts.prune_node_ids.is_empty() {
        let ph = sql_in_placeholders(1, opts.prune_node_ids.len());
        nti_args.extend(opts.prune_node_ids.iter().cloned().map(Sv::Text));
        nti_clauses.push(format!("node_id IN ({ph})"));
    }
    if opts.purge_deleted_nodes {
        nti_clauses.push("node_id NOT IN (SELECT id FROM nodes WHERE deleted = 0)".to_string());
    }
    let orphan_tag_index_deleted = if nti_clauses.is_empty() {
        0
    } else {
        let sql = format!("SELECT COUNT(*) FROM node_tag_index WHERE {}", nti_clauses.join(" OR "));
        count_query_u64(c, &sql, nti_args, "dry_run orphan_tag_index")?
    };

    let mut edge_clauses = Vec::new();
    let mut edge_args = Vec::new();
    if !opts.prune_node_ids.is_empty() {
        let ph_src = sql_in_placeholders(1, opts.prune_node_ids.len());
        edge_args.extend(opts.prune_node_ids.iter().cloned().map(Sv::Text));
        let ph_dst = sql_in_placeholders(edge_args.len() + 1, opts.prune_node_ids.len());
        edge_args.extend(opts.prune_node_ids.iter().map(|id| Sv::Text(format!("node:{id}"))));
        edge_clauses.push(format!("src IN ({ph_src}) OR dst IN ({ph_dst})"));
    }
    if opts.purge_orphan_edges {
        edge_clauses.push(
            "src NOT IN (SELECT id FROM nodes WHERE deleted = 0) \
             OR (substr(dst, 1, 5) = 'node:' AND substr(dst, 6) NOT IN (SELECT id FROM nodes WHERE deleted = 0))"
                .to_string(),
        );
    }
    let edges_deleted = if edge_clauses.is_empty() {
        0
    } else {
        let sql = format!("SELECT COUNT(*) FROM edges WHERE {}", edge_clauses.join(" OR "));
        count_query_u64(c, &sql, edge_args, "dry_run edges_deleted")?
    };

    let (events_deleted, head_seq_after) =
        if opts.event_kind.is_some() || opts.target_prefix.is_some() {
            let (where_sql, mut ev_args) =
                build_event_filter_sql(opts.event_kind.as_deref(), opts.target_prefix.as_deref(), 1);
            let keep = opts.keep_latest_per_target.unwrap_or(0);
            if keep > 0 {
                ev_args.push(Sv::Integer(i64::try_from(keep).unwrap_or(i64::MAX)));
                let keep_idx = ev_args.len();
                let cnt_sql = format!(
                    "WITH ranked AS (\
                        SELECT seq, ROW_NUMBER() OVER (PARTITION BY kind, target ORDER BY seq DESC) AS rn \
                        FROM events WHERE {where_sql}\
                     ) SELECT COUNT(*) FROM ranked WHERE rn > ?{keep_idx}"
                );
                let del = count_query_u64(c, &cnt_sql, ev_args.clone(), "dry_run events_deleted")?;
                let head_sql = format!(
                    "WITH ranked AS (\
                        SELECT seq, ROW_NUMBER() OVER (PARTITION BY kind, target ORDER BY seq DESC) AS rn \
                        FROM events WHERE {where_sql}\
                     ) SELECT COALESCE(MAX(seq), 0) FROM events WHERE seq NOT IN (SELECT seq FROM ranked WHERE rn > ?{keep_idx})"
                );
                let head_after = count_query_u64(c, &head_sql, ev_args, "dry_run head_seq_after")?;
                (del, head_after)
            } else {
                let cnt_sql = format!("SELECT COUNT(*) FROM events WHERE {where_sql}");
                let del = count_query_u64(c, &cnt_sql, ev_args.clone(), "dry_run events_deleted")?;
                let head_sql =
                    format!("SELECT COALESCE(MAX(seq), 0) FROM events WHERE NOT ({where_sql})");
                let head_after = count_query_u64(c, &head_sql, ev_args, "dry_run head_seq_after")?;
                (del, head_after)
            }
        } else {
            (0, head_seq_before)
        };

    let mut tables_dropped = Vec::new();
    for tbl in &opts.drop_empty_tables {
        let exists: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![tbl],
                |r| r.get(0),
            )
            .map_err(sq("dry_run table_exists"))?;
        if exists > 0 {
            let cnt = count_query_u64(
                c,
                &format!("SELECT COUNT(*) FROM \"{tbl}\""),
                vec![],
                "dry_run drop_empty_table count",
            )?;
            if cnt > 0 {
                return Err(format!("cannot drop non-empty table '{tbl}' ({cnt} rows remain)"));
            }
            tables_dropped.push(tbl.clone());
        }
    }

    Ok(CompactReport {
        dry_run: true,
        nodes_before,
        nodes_after: nodes_before.saturating_sub(nodes_deleted),
        nodes_deleted,
        orphan_tag_index_deleted,
        edges_deleted,
        events_before,
        events_after: events_before.saturating_sub(events_deleted),
        events_deleted,
        head_seq_before,
        head_seq_after,
        after_cursor,
        db_bytes_before,
        db_bytes_after: db_bytes_before,
        wal_bytes_before,
        wal_bytes_after: wal_bytes_before,
        vacuumed: false,
        wal_checkpoint_busy: false,
        tables_dropped,
    })
}

fn compact_apply_tx(
    conn: &mut Connection,
    opts: &ValidatedCompactOptions,
) -> Result<CompactReport, String> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sq("compact tx"))?;
    let nodes_before = count_query_u64(&tx, "SELECT COUNT(*) FROM nodes", vec![], "nodes_before")?;
    let events_before = count_query_u64(&tx, "SELECT COUNT(*) FROM events", vec![], "events_before")?;
    let head_seq_before = query_head_seq(&tx)?;

    let mut nodes_deleted = 0u64;
    let mut orphan_tag_index_deleted = 0u64;
    let mut edges_deleted = 0u64;

    for id in &opts.prune_node_ids {
        orphan_tag_index_deleted += tx
            .execute("DELETE FROM node_tag_index WHERE node_id = ?1", params![id])
            .map_err(sq("prune node_tag_index"))? as u64;
        let node_dst = format!("node:{id}");
        edges_deleted += tx
            .execute("DELETE FROM edges WHERE src = ?1 OR dst = ?2", params![id, &node_dst])
            .map_err(sq("prune edges"))? as u64;
        nodes_deleted += tx
            .execute("DELETE FROM nodes WHERE id = ?1", params![id])
            .map_err(sq("prune node"))? as u64;
    }

    if opts.purge_deleted_nodes {
        orphan_tag_index_deleted += tx
            .execute(
                "DELETE FROM node_tag_index WHERE node_id NOT IN (SELECT id FROM nodes WHERE deleted = 0)",
                [],
            )
            .map_err(sq("purge orphan node_tag_index"))? as u64;
        nodes_deleted += tx
            .execute("DELETE FROM nodes WHERE deleted != 0", [])
            .map_err(sq("purge deleted nodes"))? as u64;
    }

    if opts.purge_orphan_edges {
        edges_deleted += tx
            .execute(
                "DELETE FROM edges WHERE src NOT IN (SELECT id FROM nodes WHERE deleted = 0) \
                 OR (substr(dst, 1, 5) = 'node:' AND substr(dst, 6) NOT IN (SELECT id FROM nodes WHERE deleted = 0))",
                [],
            )
            .map_err(sq("purge orphan edges"))? as u64;
    }

    let events_deleted = if opts.event_kind.is_some() || opts.target_prefix.is_some() {
        let (where_sql, mut ev_args) =
            build_event_filter_sql(opts.event_kind.as_deref(), opts.target_prefix.as_deref(), 1);
        let keep = opts.keep_latest_per_target.unwrap_or(0);
        let (max_deleted_seq, deleted) = if keep > 0 {
            ev_args.push(Sv::Integer(i64::try_from(keep).unwrap_or(i64::MAX)));
            let keep_idx = ev_args.len();
            let max_sql = format!(
                "WITH ranked AS (\
                    SELECT seq, ROW_NUMBER() OVER (PARTITION BY kind, target ORDER BY seq DESC) AS rn \
                    FROM events WHERE {where_sql}\
                 ) SELECT COALESCE(MAX(seq), 0) FROM ranked WHERE rn > ?{keep_idx}"
            );
            let max_del =
                count_query_u64(&tx, &max_sql, ev_args.clone(), "max deleted event seq ranked")?;
            let del_sql = format!(
                "WITH ranked AS (\
                    SELECT seq, ROW_NUMBER() OVER (PARTITION BY kind, target ORDER BY seq DESC) AS rn \
                    FROM events WHERE {where_sql}\
                 ) DELETE FROM events WHERE seq IN (SELECT seq FROM ranked WHERE rn > ?{keep_idx})"
            );
            let del = tx
                .execute(&del_sql, params_from_iter(ev_args))
                .map_err(sq("prune events ranked"))? as u64;
            (max_del, del)
        } else {
            let max_sql = format!("SELECT COALESCE(MAX(seq), 0) FROM events WHERE {where_sql}");
            let max_del =
                count_query_u64(&tx, &max_sql, ev_args.clone(), "max deleted event seq")?;
            let del_sql = format!("DELETE FROM events WHERE {where_sql}");
            let del =
                tx.execute(&del_sql, params_from_iter(ev_args)).map_err(sq("prune events"))? as u64;
            (max_del, del)
        };
        if max_deleted_seq > 0 {
            advance_meta_u64_conn(&tx, "events_floor_seq", max_deleted_seq)?;
        }
        deleted
    } else {
        0
    };

    let mut tables_dropped = Vec::new();
    for tbl in &opts.drop_empty_tables {
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![tbl],
                |r| r.get(0),
            )
            .map_err(sq("drop_empty_table exists"))?;
        if exists > 0 {
            let cnt = count_query_u64(
                &tx,
                &format!("SELECT COUNT(*) FROM \"{tbl}\""),
                vec![],
                "drop_empty_table count",
            )?;
            if cnt > 0 {
                return Err(format!("cannot drop non-empty table '{tbl}' ({cnt} rows remain)"));
            }
            tx.execute(&format!("DROP TABLE IF EXISTS \"{tbl}\""), [])
                .map_err(sq("drop empty table"))?;
            tx.execute(
                "DELETE FROM store_meta WHERE key = ?1",
                params![crate::export::table_spec_meta_key(tbl)],
            )
            .map_err(sq("drop empty table meta"))?;
            tables_dropped.push(tbl.clone());
        }
    }
    if !tables_dropped.is_empty() {
        let dropped: BTreeSet<&str> = tables_dropped.iter().map(String::as_str).collect();
        sqlite_bump_table_revs_tx(&tx, &dropped)?;
        bump_schema_version_conn(&tx)?;
    }

    let nodes_after = count_query_u64(&tx, "SELECT COUNT(*) FROM nodes", vec![], "nodes_after")?;
    let events_after = count_query_u64(&tx, "SELECT COUNT(*) FROM events", vec![], "events_after")?;
    let head_seq_after = query_head_seq(&tx)?;
    let after_cursor = read_after_cursor_conn(&tx)?;
    tx.commit().map_err(sq("compact commit"))?;
    Ok(CompactReport {
        dry_run: false,
        nodes_before,
        nodes_after,
        nodes_deleted,
        orphan_tag_index_deleted,
        edges_deleted,
        events_before,
        events_after,
        events_deleted,
        head_seq_before,
        head_seq_after,
        after_cursor,
        tables_dropped,
        ..Default::default()
    })
}

impl SqliteBackend {
    /// Idempotently prunes matching `events`, soft-deleted/specified `nodes`, and optional orphan
    /// `edges`, then runs `VACUUM` + `PRAGMA wal_checkpoint(TRUNCATE)` outside the transaction.
    pub fn compact(&self, opts: &CompactOptions) -> Result<CompactReport, String> {
        let v = validate_compact_options(opts)?;
        if v.dry_run {
            return self.with_read_conn(|c| compact_dry_run_conn(c, self.path.as_deref(), &v));
        }
        self.check_writable("compact")?;
        let (db_bytes_before, wal_bytes_before) = file_sizes(self.path.as_deref());
        let mut report = retry_sqlite_busy(|| {
            let mut conn = lock_or_recover(&self.conn);
            compact_apply_tx(&mut conn, &v)
        })?;
        if !report.tables_dropped.is_empty() {
            let mut guard = rw_write(&self.tables);
            for tbl in &report.tables_dropped {
                guard.remove(tbl);
            }
            self.bump_reader_schema_gen();
        }
        report.db_bytes_before = db_bytes_before;
        report.wal_bytes_before = wal_bytes_before;
        if v.vacuum {
            let _drained = self.readers.as_deref().map(SqliteReadPool::drain_for_maintenance);
            let mut wal_checkpoint_busy = false;
            retry_sqlite_busy(|| {
                let conn = lock_or_recover(&self.conn);
                conn.execute_batch("VACUUM;").map_err(sq("vacuum"))?;
                if self.readers.is_some() || self.path.is_some() {
                    let busy: i64 = conn
                        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                        .map_err(sq("wal_checkpoint"))?;
                    wal_checkpoint_busy = busy != 0;
                }
                Ok(())
            })?;
            self.bump_reader_schema_gen();
            report.vacuumed = true;
            report.wal_checkpoint_busy = wal_checkpoint_busy;
        }
        let (db_bytes_after, wal_bytes_after) = file_sizes(self.path.as_deref());
        report.db_bytes_after = db_bytes_after;
        report.wal_bytes_after = wal_bytes_after;
        Ok(report)
    }
}

/// Compacts a file-backed SQLite store using [`CompactOptions`]. In `dry_run` mode, opens with
/// `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` and performs zero writes.
pub fn compact_sqlite_store(
    p: impl AsRef<Path>,
    opts: &CompactOptions,
) -> Result<CompactReport, String> {
    let v = validate_compact_options(opts)?;
    let path = p.as_ref();
    if v.dry_run {
        if !path.exists() {
            return Err(format!("sqlite compact: store '{}' does not exist", path.display()));
        }
        let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        return retry_sqlite_busy(|| {
            let conn = Connection::open_with_flags(path, ro_flags).map_err(sq("open dry-run"))?;
            configure_reader_conn(&conn, true)?;
            compact_dry_run_conn(&conn, Some(path), &v)
        });
    }
    SqliteBackend::open(path)?.compact(opts)
}

/// Opens a file-backed [`SqliteBackend`] [`crate::Store`].
pub fn open_sqlite_store(p: impl AsRef<Path>) -> Result<crate::Store, String> {
    Ok(crate::Store::from_backend(Arc::new(SqliteBackend::open(p)?)))
}

/// Opens an in-memory [`SqliteBackend`] [`crate::Store`].
pub fn open_sqlite_in_memory() -> Result<crate::Store, String> {
    Ok(crate::Store::from_backend(Arc::new(
        SqliteBackend::open_in_memory()?,
    )))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultStoreOpener;

impl crate::StoreOpener for DefaultStoreOpener {
    fn open(&self, target: &crate::StoreTarget) -> Result<crate::Store, String> {
        match target {
            crate::StoreTarget::Sqlite(p) => open_sqlite_store(p),
            crate::StoreTarget::Memory => Ok(crate::in_memory_store()),
            crate::StoreTarget::Uri(u) => Err(format!(
                "unsupported store URI target '{}'",
                crate::adapter::redact_store_url_secrets(u)
            )),
        }
    }
}

fn spawn_wal_wakeup_with_flags(
    path: PathBuf,
    extra_flags: OpenFlags,
    hub: Arc<PublishHub>,
    last_seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let dv = |c: &Connection| -> rusqlite::Result<i64> {
        c.execute_batch("BEGIN DEFERRED; SELECT 1 FROM sqlite_schema LIMIT 1;")?;
        let v = c.query_row("PRAGMA data_version", [], |r| r.get(0));
        let _ = c.execute_batch("COMMIT;");
        v
    };
    let fl = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra_flags;
    match std::thread::Builder::new()
        .name("store-wal-wakeup".into())
        .spawn(move || {
            let Ok(c) = Connection::open_with_flags(&path, fl) else {
                let _ = tx.send(());
                return;
            };
            let _ = (
                c.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS)),
                c.pragma_update(None, "query_only", "ON"),
                c.pragma_update(None, "temp_store", "MEMORY"),
            );
            let mut last = dv(&c).unwrap_or(0);
            let _ = tx.send(());
            while !stop.load(Ordering::Acquire) {
                std::thread::park_timeout(Duration::from_millis(25));
                if stop.load(Ordering::Acquire) || !hub.has_subscribers() {
                    continue;
                }
                let Some(cur) = dv(&c).ok().filter(|&v| v != last) else {
                    continue;
                };
                last = cur;
                if let Ok(evs) = query_events_since(&c, last_seq.load(Ordering::Acquire), 500) {
                    if let Some(h) = evs.last().map(|e| e.seq) {
                        let prev = last_seq.fetch_max(h, Ordering::AcqRel);
                        if h > prev {
                            notify_events(&hub, h, &evs[evs.partition_point(|e| e.seq <= prev)..]);
                        }
                    }
                }
            }
        }) {
        Ok(handle) => {
            let _ = rx.recv();
            Some(handle)
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::NodePutReq;
    use serde_json::json;
    use crate::{Caller, Store};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test] // allow_core_test
    fn sqlite_busy_and_poisoned_mutex_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let (db, alice) = (dir.path().join("busy.db"), Caller::new("agent:alice"));
        let backend = Arc::new(SqliteBackend::open(&db).unwrap());
        backend.conn.lock().unwrap().pragma_update(None, "busy_timeout", 0i64).unwrap();
        let s = Store::from_backend(backend);
        let hold = |p: &Path| {
            let ((tx, rx), p) = (mpsc::channel(), p.to_path_buf());
            std::thread::spawn(move || {
                let c = Connection::open(p).unwrap();
                c.execute_batch("BEGIN IMMEDIATE;").unwrap();
                let _ = tx.send(());
                std::thread::sleep(Duration::from_millis(75));
                c.execute_batch("COMMIT;").unwrap();
            });
            rx.recv().unwrap();
        };
        hold(&db);
        let nr = |id: &str, body| NodePutReq {
            id: Some(id.into()),
            tags: Vec::new(),
            body,
            expected_version: None,
        };
        s.node_put(&alice, nr("n1", json!({"ok": true}))).unwrap();
        hold(&db);
        let op = CommitOp::PutEdge {
            actor: "agent:alice".into(),
            src: "n1".into(),
            dst: Handle::Agent("alice".into()),
            kind: None,
        };
        s.commit_as(&alice, &[], &[op]).unwrap();
        hold(&db);
        assert_eq!(s.node_get("n1").unwrap().unwrap().id, "n1");
        let mem_b = Arc::new(SqliteBackend::open_in_memory().unwrap());
        let p = Arc::clone(&mem_b);
        let j = std::thread::spawn(move || {
            let _g = p.conn.lock().unwrap();
            panic!("p");
        });
        assert!(j.join().is_err());
        let ms = Store::from_backend(mem_b);
        ms.node_put(&alice, nr("p1", json!({"recovered": true}))).unwrap();
        assert!(ms.node_get("p1").unwrap().is_some() && ms.events_since(0, None).is_ok());
    }

    #[test] // allow_core_test
    fn sqlite_v3_migration_is_transactional_complete_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("legacy_v2.db");
        {
            let c = Connection::open(&db).unwrap();
            c.execute_batch(
                "CREATE TABLE nodes (id TEXT PRIMARY KEY, kind TEXT NOT NULL DEFAULT '', owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
                 CREATE INDEX idx_nodes_kind_deleted_updated ON nodes(kind, deleted, updated_at DESC, id ASC);
                 CREATE TABLE edges (src TEXT NOT NULL, dst TEXT NOT NULL, kind TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, PRIMARY KEY (src, dst, kind));
                 CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE tags (tag TEXT PRIMARY KEY, alias_of TEXT, version INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE node_tags (id TEXT PRIMARY KEY, node_id TEXT NOT NULL, tag TEXT NOT NULL, source TEXT NOT NULL, created_at INTEGER NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE edge_tags (id TEXT PRIMARY KEY, src TEXT NOT NULL, dst TEXT NOT NULL, kind TEXT NOT NULL, tag TEXT NOT NULL, source TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE agents (id TEXT PRIMARY KEY, handles TEXT NOT NULL, working_on TEXT, spec TEXT NOT NULL, meta TEXT NOT NULL, heartbeat_ms INTEGER, offline INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE VIEW v_agents AS SELECT id FROM agents;
                 INSERT INTO tags VALUES ('bugfix', 'bug', 1, 10), ('defect', 'bugfix', 1, 10);
                 INSERT INTO nodes VALUES ('t-1', 'task', 'human', '{\"title\":\"fix\"}', 2, 100, 0);
                 INSERT INTO nodes VALUES ('t-del', 'task', 'human', '{}', 3, 120, 1);
                 INSERT INTO node_tags VALUES ('t-1::defect', 't-1', 'defect', 'human', 110, 1, 110);
                 INSERT INTO node_tags VALUES ('t-1::p0', 't-1', 'status:todo', 'agent:w1', 115, 1, 115);
                 INSERT INTO node_tags VALUES ('t-del::bug', 't-del', 'bug', 'human', 120, 1, 120);
                 INSERT INTO agents VALUES ('w1', '[\"agent:w1\",\"role:coder\"]', 't-1', '{\"model\":\"m1\"}', '{\"host\":\"h1\"}', 500, 0, 4, 505);
                 INSERT INTO agents VALUES ('w2', '[\"agent:w2\",\"role:reviewer\"]', NULL, 'null', '{}', 300, 1, 1, 305);
                 INSERT INTO events (kind, actor, target, payload, created_at) VALUES ('steer', 'human', 'human', '{}', 90);",
            )
            .unwrap();
        }

        // First open migrates; second open is a no-op (strictly idempotent).
        for pass in 0..2 {
            let s = Store::from_backend(Arc::new(SqliteBackend::open(&db).unwrap()));
            let t1 = s.node_get("t-1").unwrap().unwrap();
            assert_eq!(t1.owner, "human:owner");
            assert_eq!(t1.tags, vec!["bug", "status:todo", "task"]);
            assert!(s.node_get("t-del").unwrap().is_none());
            // Deleted node must have zero entries in `node_tag_index`.
            assert!(s.tag_entries(Some("t-del"), None, None).unwrap().is_empty());
            let entries = s.tag_entries(Some("t-1"), Some("bug"), None).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].source, "human:owner");

            let w1 = s.node_get("agent:w1").unwrap().unwrap();
            assert!(w1.has_tag("actor") && w1.has_tag("agent") && w1.has_tag("role:coder"));
            assert!(!w1.has_tag("offline"));
            assert_eq!(w1.body["heartbeat_ms"], json!(500));
            assert_eq!(w1.body["meta"]["host"], "h1");
            let edges = s.edge_list_kind(Some("agent:w1"), None, Some("working_on")).unwrap();
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].dst, "node:t-1");

            let w2 = s.node_get("agent:w2").unwrap().unwrap();
            assert!(w2.has_tag("offline") && w2.has_tag("role:reviewer"));

            let evs = s.events_since(0, None).unwrap();
            assert_eq!(evs[0].actor, "human:owner");
            assert_eq!(evs[0].target, "human:owner");
            assert_eq!(s.after_cursor().unwrap(), if pass == 0 { 0 } else { 5 });
            assert_eq!(s.advance_after_cursor(5).unwrap(), 5);
            assert_eq!(s.advance_after_cursor(2).unwrap(), 5);
        }

        // Verify dropped columns, indexes, views, and legacy tables.
        let c = Connection::open(&db).unwrap();
        let cols: Vec<String> = c
            .prepare("PRAGMA table_info(nodes)")
            .unwrap()
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(!cols.iter().any(|col| col == "kind"), "nodes.kind must be dropped: {cols:?}");
        assert!(cols.iter().any(|col| col == "tags"));
        for dropped in [
            "agents",
            "tags",
            "node_tags",
            "edge_tags",
            "v_agents",
            "idx_nodes_kind_deleted_updated",
        ] {
            let exists: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                    params![dropped],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!exists, "legacy schema object '{dropped}' must be dropped");
        }
    }

    #[cfg(target_os = "linux")]
    fn open_fds_under(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .filter(|target| {
                let s = target.to_string_lossy();
                let clean = s.strip_suffix(" (deleted)").unwrap_or(&s);
                Path::new(clean).starts_with(dir)
            })
            .collect()
    }

    #[test] // allow_core_test
    fn wal_read_pool_pragmas_parallel_checkout_fallbacks_and_fd_cleanup() {
        use crate::sqlite_util::{
            SQLITE_BUSY_TIMEOUT_MS, SQLITE_CACHE_SIZE_KIB, SQLITE_MMAP_SIZE_BYTES,
            SQLITE_READ_POOL_MAX_SIZE, SQLITE_READ_POOL_MIN_SIZE,
        };
        use std::sync::Barrier;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("pooled.db");
        let backend = Arc::new(SqliteBackend::open(&db).unwrap());
        let cap = backend.read_pool_capacity();
        assert!(
            (SQLITE_READ_POOL_MIN_SIZE..=SQLITE_READ_POOL_MAX_SIZE).contains(&cap),
            "unexpected pool capacity {cap}"
        );
        // Lazy pool opens zero readers until first read.
        assert_eq!(backend.readers.as_ref().unwrap().open_count(), 0);

        // Verify tuned writer PRAGMAs.
        {
            let w = backend.conn.lock().unwrap();
            let jmode: String = w.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            let sync: i64 = w.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
            let cache: i64 = w.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
            let mmap: i64 = w.query_row("PRAGMA mmap_size", [], |r| r.get(0)).unwrap();
            let temp: i64 = w.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
            let busy: i64 = w.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
            assert_eq!(jmode.to_ascii_lowercase(), "wal");
            assert_eq!(sync, 1, "writer synchronous must be NORMAL (1)");
            assert_eq!(cache, SQLITE_CACHE_SIZE_KIB);
            assert_eq!(mmap, SQLITE_MMAP_SIZE_BYTES as i64);
            assert_eq!(temp, 2, "writer temp_store must be MEMORY (2)");
            assert_eq!(busy, SQLITE_BUSY_TIMEOUT_MS as i64);
        }

        // Verify tuned read-only PRAGMAs and hard SQLITE_OPEN_READ_ONLY enforcement on reader.
        backend
            .with_read_conn(|r| {
                let cache: i64 = r.query_row("PRAGMA cache_size", [], |row| row.get(0)).unwrap();
                let mmap: i64 = r.query_row("PRAGMA mmap_size", [], |row| row.get(0)).unwrap();
                let temp: i64 = r.query_row("PRAGMA temp_store", [], |row| row.get(0)).unwrap();
                let busy: i64 = r.query_row("PRAGMA busy_timeout", [], |row| row.get(0)).unwrap();
                let qonly: i64 = r.query_row("PRAGMA query_only", [], |row| row.get(0)).unwrap();
                assert_eq!(cache, SQLITE_CACHE_SIZE_KIB);
                assert_eq!(mmap, SQLITE_MMAP_SIZE_BYTES as i64);
                assert_eq!(temp, 2, "reader temp_store must be MEMORY (2)");
                assert_eq!(busy, SQLITE_BUSY_TIMEOUT_MS as i64);
                assert_eq!(qonly, 1, "reader query_only must be ON");
                let err = r
                    .execute("INSERT INTO store_meta (key, value) VALUES ('ro_probe', '1')", [])
                    .unwrap_err();
                assert_eq!(err.sqlite_error_code(), Some(ErrorCode::ReadOnly));
                Ok(())
            })
            .unwrap();
        assert_eq!(backend.readers.as_ref().unwrap().open_count(), 1);

        // Prove `cap` readers execute simultaneously even while the writer mutex is held, and
        // total open reader connections never exceed `cap` under `12` concurrent reader threads.
        let barrier = Arc::new(Barrier::new(cap + 1));
        let mut handles = Vec::new();
        for _ in 0..cap {
            let b = Arc::clone(&backend);
            let bar = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.with_read_conn(|c| {
                    let seq = query_head_seq(c)?;
                    bar.wait();
                    bar.wait();
                    Ok(seq)
                })
                .unwrap()
            }));
        }
        {
            let _writer_guard = backend.conn.lock().unwrap();
            barrier.wait();
            assert_eq!(backend.readers.as_ref().unwrap().open_count(), cap);
            barrier.wait();
        }
        for h in handles {
            assert_eq!(h.join().unwrap(), 0);
        }

        let oversub: Vec<_> = (0..12)
            .map(|_| {
                let b = Arc::clone(&backend);
                std::thread::spawn(move || {
                    for _ in 0..16 {
                        let _ = b.read(StoreRead::HeadSeq).unwrap();
                    }
                })
            })
            .collect();
        for h in oversub {
            h.join().unwrap();
        }
        assert!(backend.readers.as_ref().unwrap().open_count() <= cap);

        // Attach a sibling store + WAL subscription, run VACUUM+TRUNCATE compaction (must drain
        // readers cleanly without checkpoint busy), then drop everything and verify 0 open FDs.
        let sib = backend.open_sibling("aux.db").unwrap().unwrap();
        sib.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("aux-1".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: json!({"v": 1}),
            }],
        )
        .unwrap();
        assert!(matches!(
            sib.read(StoreRead::Node { id: "aux-1".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));
        assert!(matches!(
            backend.read(StoreRead::Node { id: "aux-1".into() }).unwrap(),
            StoreReadResult::Node(None)
        ));

        let report = backend
            .compact(&CompactOptions { dry_run: false, vacuum: true, ..Default::default() })
            .unwrap();
        assert!(report.vacuumed && !report.wal_checkpoint_busy);
        assert_eq!(backend.readers.as_ref().unwrap().open_count(), 0);
        // Reads after maintenance lazily reopen and see consistent state.
        assert!(matches!(backend.read(StoreRead::HeadSeq).unwrap(), StoreReadResult::HeadSeq(0)));
        assert_eq!(backend.readers.as_ref().unwrap().open_count(), 1);

        let sub = backend.subscribe_all();
        drop(sub);
        drop(sib);
        drop(backend);
        #[cfg(target_os = "linux")]
        {
            let leaked = open_fds_under(dir.path());
            assert!(leaked.is_empty(), "leaked FDs after SqliteBackend drop: {leaked:?}");
        }

        // Fallback cases: `:memory:`, in-memory URIs, non-WAL DELETE journal DB, and immutable URI.
        let mem1 = SqliteBackend::open_in_memory().unwrap();
        assert_eq!(mem1.read_pool_capacity(), 0);
        let mem2 = SqliteBackend::open(Path::new(":memory:")).unwrap();
        assert_eq!(mem2.read_pool_capacity(), 0);
        assert!(mem2.path().is_none());
        let mem_uri = SqliteBackend::open(Path::new("file:s1a_mem?mode=memory")).unwrap();
        assert_eq!(mem_uri.read_pool_capacity(), 0);
        assert!(mem_uri.path().is_none());
        for m in [&mem1, &mem2, &mem_uri] {
            let m_cache: i64 =
                m.conn.lock().unwrap().query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
            let m_mmap: i64 = m
                .conn
                .lock()
                .unwrap()
                .query_row("PRAGMA mmap_size", [], |r| r.get(0))
                .optional()
                .unwrap()
                .unwrap_or(0);
            assert_eq!(m_cache, SQLITE_CACHE_SIZE_KIB);
            assert_eq!(m_mmap, 0, "in-memory DB must skip mmap_size");
            m.commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("m1".into()),
                    tags: vec!["t".into()],
                    owner: "human:owner".into(),
                    body: json!({"ok": true}),
                }],
            )
            .unwrap();
            assert!(matches!(
                m.read(StoreRead::Node { id: "m1".into() }).unwrap(),
                StoreReadResult::Node(Some(_))
            ));
        }

        // Convert an initialized store to DELETE rollback journal and open read-only (`mode=ro`
        // and `open_read_only`): pooling is skipped cleanly while reads succeed and writes fail.
        let rollback_db = dir.path().join("rollback.db");
        {
            let b = SqliteBackend::open(&rollback_db).unwrap();
            b.commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("rb-1".into()),
                    tags: vec!["doc".into()],
                    owner: "human:owner".into(),
                    body: json!({"mode": "delete"}),
                }],
            )
            .unwrap();
        }
        {
            let c = Connection::open(&rollback_db).unwrap();
            let jm: String = c.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0)).unwrap();
            assert_eq!(jm.to_ascii_lowercase(), "delete");
        }
        let ro_delete = SqliteBackend::open_read_only(&rollback_db).unwrap();
        assert!(ro_delete.is_read_only());
        assert_eq!(ro_delete.read_pool_capacity(), 0);
        assert!(matches!(
            ro_delete.read(StoreRead::Node { id: "rb-1".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));
        assert!(ro_delete
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("rb-2".into()),
                    tags: vec![],
                    owner: "human:owner".into(),
                    body: json!({}),
                }],
            )
            .is_err());

        let imm_uri = format!("file:{}?immutable=1", rollback_db.display());
        let ro_imm = SqliteBackend::open(Path::new(&imm_uri)).unwrap();
        assert!(ro_imm.is_read_only());
        assert_eq!(ro_imm.read_pool_capacity(), 0);
        assert!(matches!(
            ro_imm.read(StoreRead::Node { id: "rb-1".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));

        drop(ro_imm);
        drop(ro_delete);
        #[cfg(target_os = "linux")]
        {
            let leaked = open_fds_under(dir.path());
            assert!(leaked.is_empty(), "leaked FDs after read-only drop: {leaked:?}");
        }
    }

    #[test]
    fn phase1a_tenancy_migration_v1_solo_shared_populated_and_rbac() {
        use crate::adapter::{resolve_store_profile, StoreProfile};
        use crate::backend::{
            inspect_sovereign_roster, SovereignRosterSummary, SqlVal, LEGACY_MULTI_USER_META_TAG,
            TENANCY_MIGRATION_VERSION_KEY, TENANCY_MIGRATION_VERSION_V1,
        };
        use crate::policy::{PolicyRbacDoc, POLICY_EDGE_RULES, POLICY_RBAC, STORE_META_NODE_ID};

        let open_store =
            |path: &Path| Store::from_backend(Arc::new(SqliteBackend::open(path).unwrap()));

        let dir = tempfile::tempdir().unwrap();
        let read_marker = |path: &Path| -> Option<String> {
            let c = Connection::open(path).unwrap();
            c.query_row(
                "SELECT value FROM store_meta WHERE key = ?1",
                params![TENANCY_MIGRATION_VERSION_KEY],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
        };
        let clear_marker = |path: &Path| {
            let c = Connection::open(path).unwrap();
            c.execute(
                "DELETE FROM store_meta WHERE key = ?1",
                params![TENANCY_MIGRATION_VERSION_KEY],
            )
            .unwrap();
        };

        // 1. Fresh store.db writes marker '1' and stays S = 0 (no auto-seed).
        let fresh_path = dir.path().join("fresh.db");
        {
            let be = SqliteBackend::open(&fresh_path).unwrap();
            assert_eq!(inspect_sovereign_roster(&be).unwrap(), SovereignRosterSummary::Empty);
        }
        assert_eq!(read_marker(&fresh_path).as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));

        // 2. Existing solo store.db (no store_members, no multi-user marker, no migration marker)
        //    seeds `human:owner` once (S = 1), keeps StoreProfile::Personal, denies
        //    `human:stranger` Owner actions, and does not re-seed on Boot 2.
        let solo_path = dir.path().join("solo.db");
        {
            let st = open_store(&solo_path);
            st.commit_as(
                &Caller::human_owner(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("note:1".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({ "ok": true }),
                }],
            )
            .unwrap();
            st.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "profile": "personal", "multi_user": false, "keep": 7 }),
                }],
            )
            .unwrap();
        }
        clear_marker(&solo_path);
        {
            let st = open_store(&solo_path);
            let summary = inspect_sovereign_roster(st.backend().as_ref()).unwrap();
            assert_eq!(summary.sole_active_owner(), Some("human:owner"));
            assert_eq!(
                resolve_store_profile(&st, true, false, None, None),
                StoreProfile::Personal
            );
            assert_eq!(st.node_get(STORE_META_NODE_ID).unwrap().unwrap().body, json!({ "keep": 7 }));

            let policy_op = [CommitOp::PutNode {
                id: Some(POLICY_EDGE_RULES.into()),
                tags: vec!["policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "rules": {} }),
            }];
            assert!(st.commit_as(&Caller::human_owner(), &[], &policy_op).is_ok());
            assert!(matches!(
                st.commit_as(&Caller::new("human:stranger"), &[], &policy_op),
                Err(CommitError::PermissionDenied(_))
            ));
            for bad in ["", OMITTED_ACTOR, "human"] {
                let err = st
                    .backend()
                    .commit_with_meta(
                        bad,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some("note:bad".into()),
                            tags: vec!["note".into()],
                            owner: OMITTED_ACTOR.into(),
                            body: json!({}),
                        }],
                        &CommitMeta::default(),
                    )
                    .expect_err("omitted/bare human must be rejected on SQLite");
                assert!(matches!(err, CommitError::PermissionDenied(_)), "{bad:?}: {err:?}");
            }
        }
        assert_eq!(read_marker(&solo_path).as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));
        {
            // Boot 2 is idempotent and keeps S = 1; deleting the row never triggers re-seed.
            let be = SqliteBackend::open(&solo_path).unwrap();
            assert_eq!(inspect_sovereign_roster(&be).unwrap().sole_active_owner(), Some("human:owner"));
        }
        {
            let c = Connection::open(&solo_path).unwrap();
            c.execute("DELETE FROM store_members", []).unwrap();
        }
        {
            let be = SqliteBackend::open(&solo_path).unwrap();
            assert_eq!(inspect_sovereign_roster(&be).unwrap(), SovereignRosterSummary::Empty);
        }

        // 3. Empty-roster previously-shared store.db (all 5 legacy encodings) strips markers,
        //    writes `tenancy_migration_version = '1'`, and stays S = 0 across Boot 1 & Boot 2.
        let shared_cases: [(&str, &[&str], Value); 5] = [
            ("profile", &["kind:policy"], json!({ "profile": "SHARED", "keep": "a" })),
            ("tenancy-str", &["kind:policy"], json!({ "tenancy": "multi_user", "keep": "b" })),
            (
                "tenancy-obj",
                &["kind:policy"],
                json!({ "tenancy": { "mode": "multi_user" }, "keep": "c" }),
            ),
            ("multi-user-bool", &["kind:policy"], json!({ "multi_user": true, "keep": "d" })),
            ("mode-tag", &["kind:policy", "MODE:MULTI-USER"], json!({ "keep": "e" })),
        ];
        for (label, tags, body) in shared_cases {
            let p = dir.path().join(format!("shared-{label}.db"));
            {
                let st = open_store(&p);
                st.commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: tags.iter().map(|s| (*s).to_string()).collect(),
                        owner: STORE_PRINCIPAL.into(),
                        body,
                    }],
                )
                .unwrap();
            }
            clear_marker(&p);
            for boot in [1, 2] {
                let st = open_store(&p);
                let summary = inspect_sovereign_roster(st.backend().as_ref()).unwrap();
                assert_eq!(summary, SovereignRosterSummary::Empty, "{label} boot {boot}");
                assert_eq!(summary.sole_active_owner(), None, "{label} boot {boot}");
                let meta = st.node_get(STORE_META_NODE_ID).unwrap().unwrap();
                assert!(meta.body.get("profile").is_none(), "{label} boot {boot}");
                assert!(meta.body.get("tenancy").is_none(), "{label} boot {boot}");
                assert!(meta.body.get("multi_user").is_none(), "{label} boot {boot}");
                assert!(meta.body.get("keep").is_some(), "{label} boot {boot}");
                assert!(
                    !meta
                        .tags
                        .iter()
                        .any(|t| t.trim().eq_ignore_ascii_case(LEGACY_MULTI_USER_META_TAG)),
                    "{label} boot {boot}: {:?}",
                    meta.tags
                );
            }
            assert_eq!(read_marker(&p).as_deref(), Some(TENANCY_MIGRATION_VERSION_V1), "{label}");
            let c = Connection::open(&p).unwrap();
            let idx_cnt: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM node_tag_index WHERE node_id = ?1 AND lower(trim(tag)) = ?2",
                    params![STORE_META_NODE_ID, LEGACY_MULTI_USER_META_TAG],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(idx_cnt, 0, "{label} node_tag_index");
        }

        // 4. Populated store_members store NEVER auto-seeds `human:owner`.
        let pop_path = dir.path().join("populated.db");
        {
            let st = open_store(&pop_path);
            st.ensure_table_spec(&crate::backend::canonical_store_members_table_spec())
                .unwrap();
            st.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: crate::backend::STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
        }
        clear_marker(&pop_path);
        {
            let be = SqliteBackend::open(&pop_path).unwrap();
            let summary = inspect_sovereign_roster(&be).unwrap();
            assert_eq!(summary.sole_active_owner(), Some("human:alice"));
        }
        assert_eq!(read_marker(&pop_path).as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));

        // 5. Legacy policy:rbac with `enforce_owner_only_in_multi_user` and `tenancy.mode`
        //    normalizes to `roster`, strips legacy fields, and seeds `human:alice`.
        let rbac_path = dir.path().join("rbac.db");
        {
            let st = open_store(&rbac_path);
            st.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({
                        "enabled": true,
                        "enforce_owner_only_in_multi_user": true,
                        "tenancy": { "mode": "single_user", "owner": "human:alice" }
                    }),
                }],
            )
            .unwrap();
        }
        clear_marker(&rbac_path);
        {
            let st = open_store(&rbac_path);
            let summary = inspect_sovereign_roster(st.backend().as_ref()).unwrap();
            assert_eq!(summary.sole_active_owner(), Some("human:alice"));
            let body = st.node_get(POLICY_RBAC).unwrap().unwrap().body;
            assert!(body.get("enforce_owner_only_in_multi_user").is_none(), "{body}");
            assert!(body.get("tenancy").is_none(), "{body}");
            assert_eq!(body["roster"]["owners"], json!(["human:alice"]));
            let parsed: PolicyRbacDoc = serde_json::from_value(body).unwrap();
            assert!(parsed.roster.as_ref().unwrap().is_owner("human:alice"));
        }

        // 6. Unsupported future migration marker fails closed.
        {
            let c = Connection::open(&fresh_path).unwrap();
            c.execute(
                "UPDATE store_meta SET value = '99' WHERE key = ?1",
                params![TENANCY_MIGRATION_VERSION_KEY],
            )
            .unwrap();
        }
        let err = SqliteBackend::open(&fresh_path)
            .err()
            .expect("unsupported tenancy_migration_version must fail closed");
        assert!(err.contains(TENANCY_MIGRATION_VERSION_KEY), "{err}");
    }

    #[test]
    fn migrate_store_wide_state_v1_merges_latches_fail_safe_and_is_idempotent() {
        use crate::backend::{
            LEGACY_STORE_WIDE_STATE_KEYS, STORE_WIDE_STATE_MIGRATION_VERSION_KEY,
            STORE_WIDE_STATE_MIGRATION_VERSION_V1,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latches.db");
        {
            let _be = SqliteBackend::open(&path).unwrap();
        }
        let insert_node = |c: &Connection, id: &str, tags: &[&str], body: Value, ts: i64| {
            c.execute(
                "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted)                  VALUES (?1, ?2, ?3, ?4, 1, ?5, 0)",
                params![
                    id,
                    serde_json::to_string(tags).unwrap(),
                    STORE_PRINCIPAL,
                    serde_json::to_string(&body).unwrap(),
                    ts,
                ],
            )
            .unwrap();
            for tag in tags {
                c.execute(
                    "INSERT INTO node_tag_index (tag, node_id, source, created_at)                      VALUES (?1, ?2, ?3, ?4)",
                    params![tag, id, STORE_PRINCIPAL, ts],
                )
                .unwrap();
            }
        };

        {
            let c = Connection::open(&path).unwrap();
            // 1. PauseOr: older paused legacy MUST override newer unpaused target (and strip reset_circuit).
            insert_node(
                &c,
                "state:human:owner:swarm.task_dispatch.pause",
                &["state"],
                json!({ "paused": true, "reason": "incident", "reset_circuit": true }),
                100,
            );
            insert_node(
                &c,
                "policy:swarm.task_dispatch.pause",
                &["kind:policy"],
                json!({ "paused": false, "reason": "stale-resume" }),
                500,
            );
            // 2. PoolStoppedUnion: unions stopped roles (picking newer stopped_at_ms on overlap) + deleted_legacy.
            insert_node(
                &c,
                "state:human:owner:swarm.pool.stopped",
                &["state"],
                json!({
                    "stopped": {
                        "worker": { "stopped_at_ms": 100, "by": "legacy" },
                        "reviewer": { "stopped_at_ms": 900, "by": "legacy-newer" }
                    },
                    "deleted_legacy": ["old-a"]
                }),
                100,
            );
            insert_node(
                &c,
                "policy:swarm.pool.stopped",
                &["kind:policy"],
                json!({
                    "stopped": {
                        "reviewer": { "stopped_at_ms": 200, "by": "target-older" },
                        "shepherd": { "stopped_at_ms": 300, "by": "target" }
                    },
                    "deleted_legacy": ["old-b", "old-a"]
                }),
                500,
            );
            // 3-6. NewerNonEmpty across remaining 4 operational keys.
            insert_node(
                &c,
                "state:human:owner:swarm.task_dispatch.state",
                &["state"],
                json!({ "cursor": 42 }),
                300,
            );
            insert_node(
                &c,
                "state:store:swarm.task_dispatch.state",
                &["state"],
                json!({}),
                900,
            );
            insert_node(
                &c,
                "state:human:owner:flywheel.merge_train.state",
                &["state", "flywheel"],
                json!({ "next_batch_seq": 7 }),
                200,
            );
            insert_node(
                &c,
                "state:human:owner:flywheel.promote_train.state",
                &["state"],
                json!({ "last_promoted_rev": 10 }),
                100,
            );
            insert_node(
                &c,
                "state:store:flywheel.promote_train.state",
                &["state"],
                json!({ "last_promoted_rev": 25 }),
                400,
            );
            insert_node(
                &c,
                "state:human:owner:flywheel.ui_lane.state",
                &["state"],
                json!({ "lane": "green" }),
                150,
            );
            c.execute(
                "DELETE FROM store_meta WHERE key = ?1",
                params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY],
            )
            .unwrap();
        }

        // Open runs migration once; does NOT auto-seed store_members on an S = 0 Store.
        {
            let be = SqliteBackend::open(&path).unwrap();
            assert!(!crate::backend::store_members_is_populated(&be).unwrap());
        }

        let read_node = |c: &Connection, id: &str| -> (Value, i64, i64) {
            let (raw, ver, del): (String, i64, i64) = c
                .query_row(
                    "SELECT body, version, deleted FROM nodes WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            (serde_json::from_str(&raw).unwrap(), ver, del)
        };
        let versions_after_first: Vec<i64> = {
            let c = Connection::open(&path).unwrap();
            let (pause, _, del) = read_node(&c, "policy:swarm.task_dispatch.pause");
            assert_eq!(del, 0);
            assert_eq!(pause["paused"], true);
            assert_eq!(pause["reason"], "incident");
            assert!(pause.get("reset_circuit").is_none(), "{pause}");

            let (pool, _, del) = read_node(&c, "policy:swarm.pool.stopped");
            assert_eq!(del, 0);
            assert_eq!(pool["stopped"]["worker"]["by"], "legacy");
            assert_eq!(pool["stopped"]["reviewer"]["by"], "legacy-newer");
            assert_eq!(pool["stopped"]["shepherd"]["by"], "target");
            assert_eq!(pool["deleted_legacy"], json!(["old-a", "old-b"]));

            assert_eq!(read_node(&c, "state:store:swarm.task_dispatch.state").0, json!({ "cursor": 42 }));
            assert_eq!(read_node(&c, "state:store:flywheel.merge_train.state").0, json!({ "next_batch_seq": 7 }));
            assert_eq!(read_node(&c, "state:store:flywheel.promote_train.state").0, json!({ "last_promoted_rev": 25 }));
            assert_eq!(read_node(&c, "state:store:flywheel.ui_lane.state").0, json!({ "lane": "green" }));

            for entry in LEGACY_STORE_WIDE_STATE_KEYS {
                assert_eq!(read_node(&c, entry.legacy_id).2, 1, "{} tombstoned", entry.legacy_id);
                let idx_cnt: i64 = c
                    .query_row(
                        "SELECT COUNT(*) FROM node_tag_index WHERE node_id = ?1",
                        params![entry.legacy_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(idx_cnt, 0, "{} tag index cleared", entry.legacy_id);
            }
            let marker: String = c
                .query_row(
                    "SELECT value FROM store_meta WHERE key = ?1",
                    params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(marker, STORE_WIDE_STATE_MIGRATION_VERSION_V1);
            LEGACY_STORE_WIDE_STATE_KEYS
                .iter()
                .map(|e| read_node(&c, e.target_id).1)
                .collect()
        };

        // Re-opening is strictly idempotent (zero version bumps).
        {
            let _be = SqliteBackend::open(&path).unwrap();
        }
        {
            let c = Connection::open(&path).unwrap();
            let versions_after_second: Vec<i64> = LEGACY_STORE_WIDE_STATE_KEYS
                .iter()
                .map(|e| read_node(&c, e.target_id).1)
                .collect();
            assert_eq!(versions_after_first, versions_after_second);

            // Reverse PauseOr: newer unpaused legacy MUST NOT clear paused target.
            c.execute(
                "UPDATE nodes SET body = ?1, updated_at = 9999999999999, deleted = 0 WHERE id = ?2",
                params![
                    json!({ "paused": false, "reason": "legacy-unpaused" }).to_string(),
                    "state:human:owner:swarm.task_dispatch.pause",
                ],
            )
            .unwrap();
            c.execute(
                "DELETE FROM store_meta WHERE key = ?1",
                params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY],
            )
            .unwrap();
        }
        {
            let _be = SqliteBackend::open(&path).unwrap();
            let c = Connection::open(&path).unwrap();
            assert_eq!(read_node(&c, "policy:swarm.task_dispatch.pause").0["paused"], true);
            c.execute(
                "UPDATE store_meta SET value = '99' WHERE key = ?1",
                params![STORE_WIDE_STATE_MIGRATION_VERSION_KEY],
            )
            .unwrap();
        }
        let err = SqliteBackend::open(&path)
            .err()
            .expect("unsupported store_wide_state_migration_version must fail closed");
        assert!(err.contains(STORE_WIDE_STATE_MIGRATION_VERSION_KEY), "{err}");
    }
}
