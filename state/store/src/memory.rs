//! Pure-Rust in-memory ([`MemoryBackend`]) and null-sink ([`NoopBackend`]) [`StoreBackend`]s.

use crate::backend::{
    apply_json_merge_patch, cas_conflict, compute_commit_request_hash, decode_commit_outcome,
    edge_event_payload, encode_bounded_commit_outcome, encode_bounded_op_outcome, epoch_now_ms,
    generate_store_uid, has_create_if_absent_node_pre, mutated_tables_from_result, next_node_id,
    node_deleted_payload,
    node_put_event_payload, node_tags_delta_payload as node_tags_event_payload,
    normalize_filter_tags as normalize_tag_filter, normalize_tags, op_lease_expires_at, opt_trimmed,
    opt_trimmed_str, resolve_op_status, resolve_put_node_owner, table_event_payload,
    table_event_target, tags_match_query as node_matches_tag_filters, validate_boot_id,
    validate_caller_principal, validate_client_op_id, validate_commit_inputs, validate_edge_kind,
    validate_id,
    validate_lease_fence_args, validate_multi_user_commit, validate_request_hash,
    validate_sibling_filename, validate_snapshot_reads, validate_table_revs_request,
    verify_lease_fence, ClockFn,
    CommitError, CommitMeta, CommitOp, CommitResult, Edge, Handle, Node, NodeTagEntry,
    OpCompletion, OpDedupeLimits, OpReserveResult, OpStatusKind, OpStatusRecord, Precondition,
    StoreBackend, StoreEvent, StoreEventKind, StoreFileAction, StoreFileResult, StoreRead,
    StoreReadResult, StoreSnapshot, StoreSyncMeta, TagCount, DEFAULT_HUMAN_PRINCIPAL,
    OMITTED_ACTOR, OP_DEDUPE_PRUNE_BATCH, STORE_PRINCIPAL,
};
use crate::orm::{
    ColType, DeletedRowRef, FilterOp, RowData, SqlVal, TableQuery, TableRowResult, TableSchema,
    TableSpec,
};
use crate::pubsub::{notify_events, PublishHub, StoreSubscription};
use impromptu_core::lock_or_recover;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum MemKey {
    Int(i64),
    Text(String),
}

impl MemKey {
    fn from_pk(pk: &SqlVal, table: &str) -> Result<Self, String> {
        match pk {
            SqlVal::Int(i) => Ok(Self::Int(*i)),
            SqlVal::Text(s) => Ok(Self::Text(s.clone())),
            other => Err(format!("table '{table}' primary key must be Int or Text, got {other:?}")),
        }
    }
}

fn default_sql_val(ty: ColType, nullable: bool) -> SqlVal {
    if nullable {
        return SqlVal::Null;
    }
    match ty {
        ColType::Text => SqlVal::Text(String::new()),
        ColType::Int => SqlVal::Int(0),
        ColType::Real => SqlVal::Real(0.0),
        ColType::Bool => SqlVal::Bool(false),
        ColType::Blob => SqlVal::Blob(Vec::new()),
        ColType::Json => SqlVal::Json(Value::Null),
    }
}

fn cmp_non_null(a: &SqlVal, b: &SqlVal) -> Ordering {
    match (a, b) {
        (SqlVal::Int(x), SqlVal::Int(y)) => x.cmp(y),
        (SqlVal::Real(x), SqlVal::Real(y)) => x.total_cmp(y),
        (SqlVal::Int(x), SqlVal::Real(y)) => (*x as f64).total_cmp(y),
        (SqlVal::Real(x), SqlVal::Int(y)) => x.total_cmp(&(*y as f64)),
        (SqlVal::Text(x), SqlVal::Text(y)) => x.cmp(y),
        (SqlVal::Bool(x), SqlVal::Bool(y)) => x.cmp(y),
        (SqlVal::Blob(x), SqlVal::Blob(y)) => x.cmp(y),
        (SqlVal::Json(x), SqlVal::Json(y)) => {
            if x == y {
                Ordering::Equal
            } else {
                x.to_string().cmp(&y.to_string())
            }
        }
        _ => a.display_key().cmp(&b.display_key()),
    }
}

fn cmp_sql_val(a: &SqlVal, b: &SqlVal) -> Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => cmp_non_null(a, b),
    }
}

fn matches_filter_op(val: &SqlVal, op: &FilterOp) -> bool {
    match op {
        FilterOp::IsNull => val.is_null(),
        FilterOp::IsNotNull => !val.is_null(),
        FilterOp::Eq(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) == Ordering::Equal
        }
        FilterOp::Ne(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) != Ordering::Equal
        }
        FilterOp::Gt(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) == Ordering::Greater
        }
        FilterOp::Gte(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) != Ordering::Less
        }
        FilterOp::Lt(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) == Ordering::Less
        }
        FilterOp::Lte(target) => {
            !val.is_null() && !target.is_null() && cmp_non_null(val, target) != Ordering::Greater
        }
        FilterOp::In(targets) => {
            !val.is_null()
                && targets.iter().any(|t| !t.is_null() && cmp_non_null(val, t) == Ordering::Equal)
        }
    }
}

fn row_col_val(row: &RowData, col: &str, spec: &TableSpec) -> SqlVal {
    if col == "version" {
        return row.version.map_or(SqlVal::Null, |v| SqlVal::Int(v as i64));
    }
    if col == "updated_at" {
        return row.updated_at.map_or(SqlVal::Null, SqlVal::Int);
    }
    row.columns.get(col).cloned().unwrap_or_else(|| {
        spec.find_col(col).map_or(SqlVal::Null, |c| default_sql_val(c.ty, c.nullable))
    })
}

fn project_row(row: &RowData, spec: &TableSpec) -> RowData {
    let mut columns = BTreeMap::new();
    for c in &spec.columns {
        let val =
            row.columns.get(&c.name).cloned().unwrap_or_else(|| default_sql_val(c.ty, c.nullable));
        columns.insert(c.name.clone(), val);
    }
    let (version, updated_at) = if spec.versioned {
        (Some(row.version.unwrap_or(1)), Some(row.updated_at.unwrap_or(0)))
    } else {
        (None, None)
    };
    RowData { columns, version, updated_at }
}

#[derive(Clone)]
struct MemoryTable {
    spec: TableSpec,
    rows: BTreeMap<MemKey, RowData>,
}

impl MemoryTable {
    fn new(spec: TableSpec) -> Self {
        Self { spec, rows: BTreeMap::new() }
    }

    fn ensure_spec(&mut self, next: &TableSpec) -> Result<(), String> {
        if &self.spec == next {
            return Ok(());
        }
        if self.spec.primary_key != next.primary_key {
            return Err(format!(
                "schema drift on '{}': primary key mismatch (expected '{}', found '{}')",
                next.name, next.primary_key, self.spec.primary_key
            ));
        }
        for col in &next.columns {
            if let Some(cur) = self.spec.find_col(&col.name) {
                if cur.ty != col.ty {
                    return Err(format!(
                        "schema drift on '{}.{}': expected {:?}, found {:?}",
                        next.name, col.name, col.ty, cur.ty
                    ));
                }
            }
        }
        let new_cols: Vec<_> = next
            .columns
            .iter()
            .filter(|c| self.spec.find_col(&c.name).is_none())
            .cloned()
            .collect();
        let new_unique: Vec<_> = next
            .indexes
            .iter()
            .filter(|idx| idx.unique && !self.spec.indexes.iter().any(|e| e.name == idx.name))
            .collect();
        if !new_unique.is_empty() && self.rows.len() > 1 {
            let mut merged = self.spec.clone();
            merged.columns.extend(new_cols.iter().cloned());
            for idx in new_unique {
                let rows: Vec<_> = self.rows.values().map(|r| project_row(r, &merged)).collect();
                for i in 0..rows.len() {
                    let vals: Vec<_> =
                        idx.columns.iter().filter_map(|c| rows[i].columns.get(c)).collect();
                    if vals.len() != idx.columns.len() || vals.iter().any(|v| v.is_null()) {
                        continue;
                    }
                    for other in &rows[(i + 1)..] {
                        if idx
                            .columns
                            .iter()
                            .all(|c| other.columns.get(c) == rows[i].columns.get(c))
                        {
                            return Err(format!(
                                "UNIQUE constraint failed: {}.{}",
                                self.spec.name, idx.name
                            ));
                        }
                    }
                }
            }
        }
        for col in &new_cols {
            let fill = default_sql_val(col.ty, col.nullable);
            for row in self.rows.values_mut() {
                row.columns.entry(col.name.clone()).or_insert_with(|| fill.clone());
            }
            self.spec.columns.push(col.clone());
        }
        for idx in &next.indexes {
            if !self.spec.indexes.iter().any(|e| e.name == idx.name) {
                self.spec.indexes.push(idx.clone());
            }
        }
        if next.versioned && !self.spec.versioned {
            for row in self.rows.values_mut() {
                row.version.get_or_insert(1);
                row.updated_at.get_or_insert(0);
            }
            self.spec.versioned = true;
        }
        Ok(())
    }

    fn check_unique(&self, key: &MemKey, candidate: &RowData) -> Result<(), CommitError> {
        for idx in self.spec.indexes.iter().filter(|i| i.unique) {
            let vals: Vec<&SqlVal> =
                idx.columns.iter().filter_map(|c| candidate.columns.get(c)).collect();
            if vals.len() != idx.columns.len() || vals.iter().any(|v| v.is_null()) {
                continue;
            }
            for (other_k, other_row) in &self.rows {
                if other_k == key {
                    continue;
                }
                let collides = idx
                    .columns
                    .iter()
                    .all(|c| other_row.columns.get(c) == candidate.columns.get(c));
                if collides {
                    return Err(CommitError::Backend(format!(
                        "UNIQUE constraint failed: {}.{}",
                        self.spec.name, idx.name
                    )));
                }
            }
        }
        Ok(())
    }

    fn get(&self, spec: &TableSpec, pk: SqlVal) -> Result<Option<RowData>, String> {
        if self.spec.find_col(&spec.primary_key).is_none() {
            return Err(format!(
                "table '{}' is missing primary key column '{}'",
                spec.name, spec.primary_key
            ));
        }
        let pk = spec.validate_pk(pk)?;
        let key = MemKey::from_pk(&pk, &spec.name)?;
        Ok(self.rows.get(&key).map(|r| project_row(r, spec)))
    }

    fn query(&self, spec: &TableSpec, q: &TableQuery) -> Result<Vec<RowData>, String> {
        if self.spec.find_col(&spec.primary_key).is_none() {
            return Err(format!(
                "table '{}' is missing primary key column '{}'",
                spec.name, spec.primary_key
            ));
        }
        q.validate_against(spec)?;
        let mut matched: Vec<(&MemKey, RowData)> = self
            .rows
            .iter()
            .filter_map(|(k, r)| {
                let projected = project_row(r, spec);
                let ok = q.filters.iter().all(|f| {
                    let v = row_col_val(&projected, &f.column, spec);
                    matches_filter_op(&v, &f.op)
                });
                ok.then_some((k, projected))
            })
            .collect();
        if !q.order_by.is_empty() {
            matched.sort_by(|(ka, ra), (kb, rb)| {
                for o in &q.order_by {
                    let va = row_col_val(ra, &o.column, spec);
                    let vb = row_col_val(rb, &o.column, spec);
                    let c = cmp_sql_val(&va, &vb);
                    if c != Ordering::Equal {
                        return if o.desc { c.reverse() } else { c };
                    }
                }
                ka.cmp(kb)
            });
        }
        let lim = q.limit.unwrap_or(500).clamp(1, 5000);
        Ok(matched.into_iter().take(lim).map(|(_, r)| r).collect())
    }
}

#[derive(Clone)]
struct MemDedupeEntry {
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

impl MemDedupeEntry {
    fn to_status_record(&self, client_op_id: &str, now_ms: i64) -> OpStatusRecord {
        let status = resolve_op_status(self.status, self.lease_expires_at_ms, now_ms);
        let outcome =
            self.outcome_json.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
        OpStatusRecord {
            client_op_id: client_op_id.to_string(),
            status,
            seq: self.seq,
            outcome,
            error: self.error.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    fn eval_commit(
        &self,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<CommitResult, CommitError> {
        if !self.boot_id.is_empty() {
            return Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already reserved as a two-phase operation"
            )));
        }
        if self.request_hash != request_hash {
            return Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already used with a different request payload"
            )));
        }
        match self.status {
            OpStatusKind::Committed => {
                let raw = self.outcome_json.as_deref().unwrap_or("{}");
                Ok(decode_commit_outcome(raw, self.seq.unwrap_or(0), client_op_id))
            }
            OpStatusKind::Pending => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' is currently pending"
            ))),
            OpStatusKind::Rejected => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already rejected: {}",
                self.error.as_deref().unwrap_or("rejected")
            ))),
            OpStatusKind::Unknown => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' has unknown outcome from a prior server boot"
            ))),
        }
    }
}

#[derive(Clone)]
struct MemoryState {
    store_uid: String,
    schema_version: u64,
    next_seq: u64,
    events_floor_seq: u64,
    nodes: BTreeMap<String, Node>,
    /// Secondary tag index `(tag, node_id) -> (source, created_at)`, populated only for
    /// non-deleted (`deleted == false`) nodes.
    node_tag_index: BTreeMap<(String, String), (String, i64)>,
    edges: BTreeMap<(String, String, String), Edge>,
    events: Vec<StoreEvent>,
    tables: HashMap<String, MemoryTable>,
    /// Monotonic per-table mutation revisions, retained across `drop_table` + recreate.
    table_revs: BTreeMap<String, u64>,
    files: BTreeMap<String, Vec<u8>>,
    after_cursor: u64,
    op_dedupe: BTreeMap<(String, String), MemDedupeEntry>,
    dedupe_limits: OpDedupeLimits,
    active_client_op_id: Option<String>,
}

fn fresh_mem_uid() -> String {
    static FALLBACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    generate_store_uid().unwrap_or_else(|_| {
        format!("{:016x}{:016x}", epoch_now_ms() as u64, FALLBACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    })
}

impl Default for MemoryState {
    fn default() -> Self {
        Self {
            store_uid: fresh_mem_uid(),
            schema_version: 1,
            next_seq: 0,
            events_floor_seq: 0,
            nodes: BTreeMap::new(),
            node_tag_index: BTreeMap::new(),
            edges: BTreeMap::new(),
            events: Vec::new(),
            tables: HashMap::new(),
            table_revs: BTreeMap::new(),
            files: BTreeMap::new(),
            after_cursor: 0,
            op_dedupe: BTreeMap::new(),
            dedupe_limits: OpDedupeLimits::default(),
            active_client_op_id: None,
        }
    }
}

impl MemoryState {
    fn head_seq(&self) -> u64 {
        self.events.last().map_or(0, |e| e.seq).max(self.next_seq).max(self.events_floor_seq)
    }

    fn sync_meta(&self) -> StoreSyncMeta {
        StoreSyncMeta {
            store_uid: self.store_uid.clone(),
            schema_version: self.schema_version,
            head_seq: self.head_seq(),
            events_floor_seq: self.events_floor_seq,
        }
    }

    fn prune_op_dedupe_before_insert(&mut self, now: i64) {
        if self.dedupe_limits.ttl_ms >= 0 {
            let cutoff = now.saturating_sub(self.dedupe_limits.ttl_ms);
            let mut expired: Vec<(i64, String, String)> = self
                .op_dedupe
                .iter()
                .filter(|(_, e)| e.created_at <= cutoff)
                .map(|((c, id), e)| (e.created_at, c.clone(), id.clone()))
                .collect();
            expired.sort();
            for (_, c, id) in expired.into_iter().take(OP_DEDUPE_PRUNE_BATCH) {
                self.op_dedupe.remove(&(c, id));
            }
        }
        let max_rows = self.dedupe_limits.max_rows.max(1);
        if self.op_dedupe.len() >= max_rows {
            let need = self.op_dedupe.len() + 1 - max_rows;
            let mut candidates: Vec<(u8, i64, String, String)> = self
                .op_dedupe
                .iter()
                .map(|((c, id), e)| {
                    let pending_rank = u8::from(e.status == OpStatusKind::Pending);
                    (pending_rank, e.created_at, c.clone(), id.clone())
                })
                .collect();
            candidates.sort();
            for (_, _, c, id) in candidates.into_iter().take(need) {
                self.op_dedupe.remove(&(c, id));
            }
        }
    }

    fn sync_node_tags(&mut self, node_id: &str, tags: &[String], source: &str, now: i64) {
        let want: std::collections::BTreeSet<&str> = tags.iter().map(String::as_str).collect();
        self.node_tag_index
            .retain(|(tag, nid), _| nid != node_id || want.contains(tag.as_str()));
        for tag in tags {
            self.node_tag_index
                .entry((tag.clone(), node_id.to_string()))
                .or_insert_with(|| (source.to_string(), now));
        }
    }

    fn purge_node_tags(&mut self, node_id: &str) {
        self.node_tag_index.retain(|(_, nid), _| nid != node_id);
    }
    fn push_event(
        &mut self,
        r: &mut CommitResult,
        kind: &str,
        actor: &str,
        target: &str,
        payload: Value,
        now: i64,
    ) {
        self.next_seq += 1;
        let seq = self.next_seq;
        let ev = StoreEvent {
            seq,
            kind: kind.into(),
            actor: actor.into(),
            target: target.into(),
            payload,
            created_at: now,
            client_op_id: self.active_client_op_id.clone(),
        };
        self.events.push(ev.clone());
        r.events.push(ev);
    }

    fn check_pre(&self, p: &Precondition) -> Result<(), CommitError> {
        use CommitError::PreconditionFailed as Pf;
        match p {
            Precondition::NodeVersion { id, expected } => {
                let id = id.trim();
                let cur = self.nodes.get(id).filter(|n| !n.deleted).map_or(0, |n| n.version);
                (cur == *expected)
                    .then_some(())
                    .ok_or_else(|| Pf(cas_conflict("node", id, *expected, cur)))
            }
            Precondition::EdgeExists { src, dst, kind, exists } => {
                let src = src.trim();
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                let f = self.edges.contains_key(&(src.to_string(), dst.as_str(), k.clone()));
                (f == *exists).then_some(()).ok_or_else(|| {
                    Pf(format!("edge {src} -> {} ({k}) exists={f}, expected {exists}", dst.as_str()))
                })
            }
            Precondition::TableVersion { table, pk, expected } => {
                let tbl = self.tables.get(table).ok_or_else(|| {
                    CommitError::Validation(format!(
                        "table '{table}' is not registered; call ensure_table first"
                    ))
                })?;
                let pk = tbl.spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
                let key = MemKey::from_pk(&pk, table).map_err(CommitError::Validation)?;
                if !tbl.spec.versioned {
                    if *expected == 0 {
                        return (!tbl.rows.contains_key(&key)).then_some(()).ok_or_else(|| {
                            Pf(cas_conflict(table, &pk.display_key(), 0, 1))
                        });
                    }
                    return Err(CommitError::Validation(format!(
                        "table '{table}' is not versioned"
                    )));
                }
                let cur = tbl.rows.get(&key).and_then(|r| r.version).unwrap_or(0);
                (cur == *expected)
                    .then_some(())
                    .ok_or_else(|| Pf(cas_conflict(table, &pk.display_key(), *expected, cur)))
            }
        }
    }

    fn apply_op(
        &mut self,
        op: &CommitOp,
        pre: &[Precondition],
        fallback_caller: &str,
        now: i64,
        r: &mut CommitResult,
    ) -> Result<(), CommitError> {
        use StoreEventKind::*;
        match op {
            CommitOp::PutNode { id, tags, owner, body } => {
                let id = opt_trimmed(id.as_deref()).unwrap_or_else(|| next_node_id(now));
                let raw_owner = owner.trim();
                let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                let (node, event_actor) = match self.nodes.get(&id) {
                    Some(prev) => {
                        let next_tags = if !norm_tags.is_empty() {
                            norm_tags
                        } else if prev.deleted {
                            Vec::new()
                        } else {
                            prev.tags.clone()
                        };
                        let eff_owner = if !prev.deleted {
                            prev.owner.clone()
                        } else if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                            fallback_caller.to_string()
                        } else {
                            raw_owner.to_string()
                        };
                        let act = if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                            eff_owner.clone()
                        } else {
                            raw_owner.to_string()
                        };
                        (
                            Node {
                                id: id.clone(),
                                tags: next_tags,
                                owner: eff_owner,
                                body: body.clone(),
                                version: prev.version + 1,
                                updated_at: now,
                                deleted: false,
                            },
                            act,
                        )
                    }
                    None => {
                        let eff_owner =
                            resolve_put_node_owner(raw_owner, fallback_caller, None).to_string();
                        let act = if raw_owner == OMITTED_ACTOR {
                            eff_owner.clone()
                        } else {
                            raw_owner.to_string()
                        };
                        (
                            Node {
                                id: id.clone(),
                                tags: norm_tags,
                                owner: eff_owner,
                                body: body.clone(),
                                version: 1,
                                updated_at: now,
                                deleted: false,
                            },
                            act,
                        )
                    }
                };
                self.sync_node_tags(&node.id, &node.tags, &event_actor, now);
                self.nodes.insert(id, node.clone());
                let mut pl = node_put_event_payload(
                    &node.id,
                    &node.tags,
                    &node.owner,
                    node.version,
                    &node.body,
                );
                crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                self.push_event(r, NodePut.as_str(), &event_actor, &node.id, pl, now);
                r.nodes.push(node);
            }
            CommitOp::PatchNode { id, patch, actor } => {
                let id = id.trim().to_string();
                let raw_actor = actor.trim();
                let node = match self.nodes.get(&id).cloned() {
                    Some(mut cur) if !cur.deleted => {
                        apply_json_merge_patch(&mut cur.body, patch)
                            .map_err(CommitError::Validation)?;
                        cur.version += 1;
                        cur.updated_at = now;
                        self.nodes.insert(id.clone(), cur.clone());
                        cur
                    }
                    prev => {
                        if !has_create_if_absent_node_pre(pre, &id) {
                            return Err(CommitError::PreconditionFailed(format!(
                                "node '{id}' does not exist"
                            )));
                        }
                        let mut body = serde_json::json!({});
                        apply_json_merge_patch(&mut body, patch)
                            .map_err(CommitError::Validation)?;
                        let eff_owner = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                            fallback_caller.to_string()
                        } else {
                            raw_actor.to_string()
                        };
                        let next_ver = prev.as_ref().map_or(1, |d| d.version + 1);
                        let created = Node {
                            id: id.clone(),
                            tags: Vec::new(),
                            owner: eff_owner.clone(),
                            body,
                            version: next_ver,
                            updated_at: now,
                            deleted: false,
                        };
                        self.sync_node_tags(&id, &[], &eff_owner, now);
                        self.nodes.insert(id.clone(), created.clone());
                        created
                    }
                };
                let event_actor = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                    node.owner.clone()
                } else {
                    raw_actor.to_string()
                };
                let mut pl = node_put_event_payload(
                    &node.id,
                    &node.tags,
                    &node.owner,
                    node.version,
                    &node.body,
                );
                crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                self.push_event(r, NodePut.as_str(), &event_actor, &node.id, pl, now);
                r.nodes.push(node);
            }
            CommitOp::DeleteNode { id, actor } => {
                let id = id.trim().to_string();
                let payload = self
                    .nodes
                    .get_mut(&id)
                    .filter(|n| !n.deleted)
                    .map(|n| {
                        n.deleted = true;
                        n.version += 1;
                        n.updated_at = now;
                        let mut pl = node_deleted_payload(&id, None, &n.tags, &n.owner, &n.body);
                        crate::policy::stamp_event_payload_scope(&mut pl, &id, &n.tags);
                        pl
                    });
                if let Some(pl) = payload {
                    self.purge_node_tags(&id);
                    self.push_event(r, NodeDeleted.as_str(), actor.trim(), &id, pl, now);
                }
            }
            CommitOp::AddTags { id, tags, actor } => {
                let id = id.trim().to_string();
                let actor = actor.trim();
                let add = normalize_tags(tags).map_err(CommitError::Validation)?;
                let cur = self
                    .nodes
                    .get(&id)
                    .filter(|n| !n.deleted)
                    .cloned()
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
                    let node = Node {
                        tags: merged,
                        version: cur.version + 1,
                        updated_at: now,
                        ..cur
                    };
                    for t in &added {
                        self.node_tag_index
                            .insert((t.clone(), node.id.clone()), (actor.to_string(), now));
                    }
                    let mut pl = node_tags_event_payload(
                        &node.id,
                        &added,
                        &node.tags,
                        node.version,
                    );
                    crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                    self.nodes.insert(id, node.clone());
                    self.push_event(r, NodeTagsAdded.as_str(), actor, &node.id, pl, now);
                    r.nodes.push(node);
                }
            }
            CommitOp::RemoveTags { id, tags, actor } => {
                let id = id.trim().to_string();
                let actor = actor.trim();
                let rem = normalize_tags(tags).map_err(CommitError::Validation)?;
                let cur = self
                    .nodes
                    .get(&id)
                    .filter(|n| !n.deleted)
                    .cloned()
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
                    let node = Node {
                        tags: kept,
                        version: cur.version + 1,
                        updated_at: now,
                        ..cur
                    };
                    for t in &removed {
                        self.node_tag_index.remove(&(t.clone(), node.id.clone()));
                    }
                    let mut pl = node_tags_event_payload(
                        &node.id,
                        &removed,
                        &node.tags,
                        node.version,
                    );
                    crate::policy::stamp_event_payload_scope(&mut pl, &node.id, &node.tags);
                    self.nodes.insert(id, node.clone());
                    self.push_event(r, NodeTagsRemoved.as_str(), actor, &node.id, pl, now);
                    r.nodes.push(node);
                }
            }
            CommitOp::PutEdge { actor, src, dst, kind } => {
                let (s, d) = (src.trim().to_string(), dst.as_str());
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                let edge = Edge { src: s.clone(), dst: d.clone(), kind: k.clone(), created_at: now };
                self.edges.insert((s, d.clone(), k), edge.clone());
                let mut pl = edge_event_payload(&edge.src, &edge.dst, &edge.kind);
                let src_tags = self
                    .nodes
                    .get(&edge.src)
                    .map_or(&[][..], |n| n.tags.as_slice());
                crate::policy::stamp_event_payload_scope(&mut pl, &edge.src, src_tags);
                self.push_event(r, EdgePut.as_str(), actor.trim(), &d, pl, now);
                r.edges.push(edge);
            }
            CommitOp::DeleteEdge { actor, src, dst, kind } => {
                let (s, d) = (src.trim().to_string(), dst.as_str());
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                if self.edges.remove(&(s.clone(), d.clone(), k.clone())).is_some() {
                    let mut pl = edge_event_payload(&s, &d, &k);
                    let src_tags = self.nodes.get(&s).map_or(&[][..], |n| n.tags.as_slice());
                    crate::policy::stamp_event_payload_scope(&mut pl, &s, src_tags);
                    self.push_event(r, EdgeDeleted.as_str(), actor.trim(), &d, pl, now);
                }
            }
            CommitOp::EmitEvent { kind, actor, target, payload } => {
                self.push_event(r, kind, actor, target, payload.clone(), now);
            }
            CommitOp::TablePut { table, pk, values, actor, silent } => {
                let (row, pl, tgt) = {
                    let tbl = self.tables.get_mut(table).ok_or_else(|| {
                        CommitError::Validation(format!(
                            "table '{table}' is not registered; call ensure_table first"
                        ))
                    })?;
                    apply_mem_table_put(tbl, pk, values, now)?
                };
                if !silent {
                    self.push_event(r, TablePut.as_str(), actor.trim(), &tgt, pl, now);
                }
                r.table_rows.push(TableRowResult { table: table.clone(), row });
            }
            CommitOp::TablePatch { table, pk, fields, actor, silent } => {
                let (row, pl, tgt) = {
                    let tbl = self.tables.get_mut(table).ok_or_else(|| {
                        CommitError::Validation(format!(
                            "table '{table}' is not registered; call ensure_table first"
                        ))
                    })?;
                    apply_mem_table_patch(tbl, pk, fields, now)?
                };
                if !silent {
                    self.push_event(r, TablePatch.as_str(), actor.trim(), &tgt, pl, now);
                }
                r.table_rows.push(TableRowResult { table: table.clone(), row });
            }
            CommitOp::TableDelete { table, pk, actor, silent } => {
                let deleted = {
                    let tbl = self.tables.get_mut(table).ok_or_else(|| {
                        CommitError::Validation(format!(
                            "table '{table}' is not registered; call ensure_table first"
                        ))
                    })?;
                    let pk = tbl.spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
                    let key = MemKey::from_pk(&pk, table).map_err(CommitError::Validation)?;
                    tbl.rows.remove(&key).map(|row| (pk, row))
                };
                if let Some((pk, row)) = deleted {
                    r.deleted_rows.push(DeletedRowRef { table: table.clone(), pk: pk.clone() });
                    if !silent {
                        let mut pl = table_event_payload(table, &pk, None, None);
                        crate::policy::stamp_table_event_payload_scope(
                            &mut pl,
                            row.columns.get(crate::policy::SCOPE_ID_FIELD),
                        );
                        let tgt = table_event_target(table, &pk);
                        self.push_event(r, TableDeleted.as_str(), actor.trim(), &tgt, pl, now);
                    }
                }
            }
        }
        Ok(())
    }
}

fn apply_mem_table_put(
    tbl: &mut MemoryTable,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
    now: i64,
) -> Result<(RowData, Value, String), CommitError> {
    let spec = &tbl.spec;
    let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
    for col in values.keys() {
        if spec.find_col(col).is_none() {
            return Err(CommitError::Validation(format!(
                "unknown column '{col}' for table '{}'",
                spec.name
            )));
        }
    }
    if let Some(pv) = values.get(&spec.primary_key) {
        if pv != &pk {
            return Err(CommitError::Validation(format!(
                "table_put primary key mismatch on '{}.{}'",
                spec.name, spec.primary_key
            )));
        }
    }
    let mut columns = BTreeMap::new();
    for c in &spec.columns {
        let val = if c.name == spec.primary_key {
            pk.clone()
        } else if let Some(v) = values.get(&c.name) {
            v.clone().coerce_for_col(c.ty, c.nullable, &c.name).map_err(CommitError::Validation)?
        } else if c.nullable {
            SqlVal::Null
        } else {
            return Err(CommitError::Validation(format!(
                "missing NOT NULL column '{}.{}'",
                spec.name, c.name
            )));
        };
        columns.insert(c.name.clone(), val);
    }
    let key = MemKey::from_pk(&pk, &spec.name).map_err(CommitError::Validation)?;
    let (version, updated_at) = if spec.versioned {
        let next_v = tbl.rows.get(&key).and_then(|r| r.version).map_or(1, |v| v + 1);
        (Some(next_v), Some(now))
    } else {
        (None, None)
    };
    let row = RowData { columns, version, updated_at };
    tbl.check_unique(&key, &row)?;
    tbl.rows.insert(key, row.clone());
    let mut pl = table_event_payload(&spec.name, &pk, row.version, None);
    crate::policy::stamp_table_event_payload_scope(
        &mut pl,
        row.columns.get(crate::policy::SCOPE_ID_FIELD),
    );
    let tgt = table_event_target(&spec.name, &pk);
    Ok((row, pl, tgt))
}

fn apply_mem_table_patch(
    tbl: &mut MemoryTable,
    pk: &SqlVal,
    fields: &BTreeMap<String, SqlVal>,
    now: i64,
) -> Result<(RowData, Value, String), CommitError> {
    let spec = &tbl.spec;
    let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
    let key = MemKey::from_pk(&pk, &spec.name).map_err(CommitError::Validation)?;
    let mut row = tbl.rows.get(&key).cloned().ok_or_else(|| {
        CommitError::PreconditionFailed(format!(
            "row '{}' in table '{}' does not exist",
            pk.display_key(),
            spec.name
        ))
    })?;
    let mut patched_names = Vec::with_capacity(fields.len());
    for (col, val) in fields {
        if col == &spec.primary_key
            || (spec.versioned && matches!(col.as_str(), "version" | "updated_at"))
        {
            return Err(CommitError::Validation(format!(
                "cannot patch reserved/primary column '{col}' on '{}'",
                spec.name
            )));
        }
        let c = spec.find_col(col).ok_or_else(|| {
            CommitError::Validation(format!("unknown column '{col}' for table '{}'", spec.name))
        })?;
        let v = val
            .clone()
            .coerce_for_col(c.ty, c.nullable, &c.name)
            .map_err(CommitError::Validation)?;
        row.columns.insert(col.clone(), v);
        patched_names.push(col.as_str());
    }
    if spec.versioned {
        row.version = Some(row.version.unwrap_or(0) + 1);
        row.updated_at = Some(now);
    }
    tbl.check_unique(&key, &row)?;
    tbl.rows.insert(key, row.clone());
    let mut pl = table_event_payload(&spec.name, &pk, row.version, Some(&patched_names));
    crate::policy::stamp_table_event_payload_scope(
        &mut pl,
        row.columns.get(crate::policy::SCOPE_ID_FIELD),
    );
    let tgt = table_event_target(&spec.name, &pk);
    Ok((row, pl, tgt))
}

#[derive(Clone)]
pub struct MemoryBackend {
    state: Arc<std::sync::Mutex<MemoryState>>,
    hub: Arc<PublishHub>,
    clock: ClockFn,
    siblings: Arc<std::sync::Mutex<HashMap<String, Arc<MemoryBackend>>>>,
}

impl Default for MemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(std::sync::Mutex::new(MemoryState::default())),
            hub: Arc::new(PublishHub::default()),
            clock: Arc::new(epoch_now_ms),
            siblings: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }
    fn is_store_meta_multi_user(&self) -> bool {
        let st = lock_or_recover(&self.state);
        st.nodes
            .get(crate::policy::STORE_META_NODE_ID)
            .is_some_and(crate::policy::is_multi_user_meta_node)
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
        lock_or_recover(&self.state).dedupe_limits = limits;
    }
    pub fn op_dedupe_len(&self) -> usize {
        lock_or_recover(&self.state).op_dedupe.len()
    }

    /// Seeds a fresh ephemeral [`MemoryBackend`] with pre-existing nodes, edges, and table rows
    /// while preserving exact row versions and timestamps (used by `*scratch*` dry-run commits).
    pub fn from_snapshot(
        nodes: Vec<Node>,
        edges: Vec<Edge>,
        tables: Vec<(TableSpec, Vec<RowData>)>,
    ) -> Result<Self, String> {
        let mut st = MemoryState::default();
        for mut n in nodes {
            n.tags = normalize_tags(&n.tags)?;
            if !n.deleted {
                st.sync_node_tags(&n.id, &n.tags, &n.owner, n.updated_at);
            }
            st.nodes.insert(n.id.clone(), n);
        }
        for e in edges {
            st.edges.insert((e.src.clone(), e.dst.clone(), e.kind.clone()), e);
        }
        for (spec, rows) in tables {
            spec.validate()?;
            let mut tbl = MemoryTable::new(spec.clone());
            for row in rows {
                let raw_pk = row.columns.get(&spec.primary_key).cloned().ok_or_else(|| {
                    format!("table '{}' snapshot row missing pk '{}'", spec.name, spec.primary_key)
                })?;
                let pk = spec.validate_pk(raw_pk)?;
                let key = MemKey::from_pk(&pk, &spec.name)?;
                tbl.rows.insert(key, project_row(&row, &spec));
            }
            st.tables.insert(spec.name.clone(), tbl);
        }
        Ok(Self {
            state: Arc::new(std::sync::Mutex::new(st)),
            hub: Arc::new(PublishHub::default()),
            clock: Arc::new(epoch_now_ms),
            siblings: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }
}

impl StoreBackend for MemoryBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        spec.validate()?;
        let mut st = lock_or_recover(&self.state);
        match st.tables.get_mut(&spec.name) {
            Some(tbl) => {
                let prev_cols = tbl.spec.columns.len();
                tbl.ensure_spec(spec)?;
                if tbl.spec.columns.len() != prev_cols {
                    st.schema_version = st.schema_version.saturating_add(1);
                }
                Ok(())
            }
            None => {
                st.tables.insert(spec.name.clone(), MemoryTable::new(spec.clone()));
                st.schema_version = st.schema_version.saturating_add(1);
                Ok(())
            }
        }
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        match validate_multi_user_commit(None, ops) {
            Ok(()) => self.commit_with_meta(STORE_PRINCIPAL, pre, ops, &CommitMeta::default()),
            Err(err) => self
                .commit_with_meta(DEFAULT_HUMAN_PRINCIPAL, pre, ops, &CommitMeta::default())
                .map_err(|e| match e {
                    CommitError::PermissionDenied(_) => err,
                    other => other,
                }),
        }
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        if let Err(err) = validate_multi_user_commit(Some(caller), ops) {
            if self.is_store_meta_multi_user() {
                return Err(err);
            }
        }
        if let Err(err @ CommitError::PermissionDenied(_)) =
            validate_caller_principal("caller", caller)
        {
            return Err(err);
        }
        let dedupe_key = match meta.client_op_id.as_deref() {
            Some(raw_id) => {
                let c_id = validate_id("caller", caller).map_err(CommitError::Validation)?;
                let op_id = validate_client_op_id(raw_id).map_err(CommitError::Validation)?;
                let req_hash = match meta.request_hash.as_deref() {
                    Some(h) => validate_request_hash(h).map_err(CommitError::Validation)?,
                    None => compute_commit_request_hash(pre, ops, None),
                };
                Some((c_id.to_owned(), op_id, req_hash))
            }
            None => None,
        };
        validate_commit_inputs(pre, ops)?;
        let now = (self.clock)();
        let res = {
            let mut st = lock_or_recover(&self.state);
            if let Some((ref c_id, ref op_id, ref req_hash)) = dedupe_key {
                if let Some(existing) = st.op_dedupe.get(&(c_id.clone(), op_id.clone())) {
                    return existing.eval_commit(op_id, req_hash);
                }
            }
            let mut next = st.clone();
            for p in pre {
                next.check_pre(p)?;
            }
            next.active_client_op_id = dedupe_key.as_ref().map(|(_, id, _)| id.clone());
            let fallback_caller = crate::backend::effective_fallback_caller(caller);
            let mut r = CommitResult::default();
            for op in ops {
                next.apply_op(op, pre, fallback_caller, now, &mut r)?;
            }
            for table in mutated_tables_from_result(&r) {
                let rev = next.table_revs.entry(table.to_owned()).or_insert(0);
                *rev = rev.saturating_add(1);
            }
            next.active_client_op_id = None;
            r.head_seq = r.events.last().map_or_else(|| next.head_seq(), |e| e.seq);
            if let Some((c_id, op_id, req_hash)) = dedupe_key {
                r.client_op_id = Some(op_id.clone());
                next.prune_op_dedupe_before_insert(now);
                let outcome_json = Some(encode_bounded_commit_outcome(&r));
                next.op_dedupe.insert(
                    (c_id, op_id),
                    MemDedupeEntry {
                        request_hash: req_hash,
                        status: OpStatusKind::Committed,
                        seq: Some(r.head_seq),
                        outcome_json,
                        error: None,
                        boot_id: String::new(),
                        created_at: now,
                        updated_at: now,
                        lease_expires_at_ms: None,
                    },
                );
            }
            *st = next;
            r
        };
        if !res.deduped && !res.events.is_empty() {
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
        let st = lock_or_recover(&self.state);
        st.op_dedupe
            .get(&(caller.to_owned(), op_id.clone()))
            .map(|e| e.eval_commit(&op_id, &req_hash))
            .transpose()
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let mut st = lock_or_recover(&self.state);
        let key = (caller.to_owned(), op_id.clone());
        if let Some(existing) = st.op_dedupe.get_mut(&key) {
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
            let resolved = resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
            if existing.status == OpStatusKind::Pending && resolved == OpStatusKind::Unknown {
                existing.status = OpStatusKind::Unknown;
                existing.updated_at = now;
            }
            return Ok(OpReserveResult::Existing {
                record: existing.to_status_record(&op_id, now),
            });
        }
        st.prune_op_dedupe_before_insert(now);
        st.op_dedupe.insert(
            key,
            MemDedupeEntry {
                request_hash: req_hash,
                status: OpStatusKind::Pending,
                seq: None,
                outcome_json: None,
                error: None,
                boot_id,
                created_at: now,
                updated_at: now,
                lease_expires_at_ms: Some(op_lease_expires_at(now)),
            },
        );
        Ok(OpReserveResult::Reserved)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let mut st = lock_or_recover(&self.state);
        let existing = st.op_dedupe.get_mut(&(caller.to_owned(), op_id.clone())).ok_or_else(|| {
            CommitError::PreconditionFailed(format!("operation '{op_id}' is not reserved"))
        })?;
        let resolved = resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
        let boot_mismatch = existing.boot_id != boot_id;
        if !boot_mismatch
            && existing.status == OpStatusKind::Pending
            && resolved == OpStatusKind::Unknown
        {
            existing.status = OpStatusKind::Unknown;
            existing.updated_at = now;
        }
        if resolved != OpStatusKind::Pending || boot_mismatch {
            return Err(CommitError::IdempotencyConflict(format!(
                "operation '{op_id}' cannot be renewed (status={}, boot mismatch={boot_mismatch})",
                resolved.as_str(),
            )));
        }
        existing.lease_expires_at_ms = Some(op_lease_expires_at(now));
        existing.updated_at = now;
        Ok(existing.to_status_record(&op_id, now))
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let mut st = lock_or_recover(&self.state);
        let existing = st.op_dedupe.get_mut(&(caller.to_owned(), op_id.clone())).ok_or_else(|| {
            CommitError::PreconditionFailed(format!("operation '{op_id}' is not reserved"))
        })?;
        let resolved = resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
        let boot_mismatch = existing.boot_id != boot_id;
        if !boot_mismatch
            && existing.status == OpStatusKind::Pending
            && resolved == OpStatusKind::Unknown
        {
            existing.status = OpStatusKind::Unknown;
            existing.updated_at = now;
        }
        if resolved != OpStatusKind::Pending || boot_mismatch {
            return Err(CommitError::IdempotencyConflict(format!(
                "operation '{op_id}' cannot be finalized (status={}, boot mismatch={boot_mismatch})",
                resolved.as_str(),
            )));
        }
        match completion {
            OpCompletion::Committed { seq, outcome } => {
                existing.status = OpStatusKind::Committed;
                existing.seq = seq;
                existing.outcome_json = Some(encode_bounded_op_outcome(&outcome));
                existing.error = None;
            }
            OpCompletion::Rejected { error, outcome } => {
                existing.status = OpStatusKind::Rejected;
                existing.seq = None;
                existing.outcome_json = outcome.as_ref().map(encode_bounded_op_outcome);
                existing.error = Some(error.chars().take(2048).collect());
            }
        }
        existing.updated_at = now;
        Ok(existing.to_status_record(&op_id, now))
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let caller = validate_id("caller", caller).map_err(CommitError::Validation)?;
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let now = (self.clock)();
        let mut st = lock_or_recover(&self.state);
        let Some(existing) = st.op_dedupe.get_mut(&(caller.to_owned(), op_id.clone())) else {
            return Ok(None);
        };
        if existing.status != OpStatusKind::Pending || existing.boot_id != boot_id {
            return Ok(None);
        }
        let resolved = resolve_op_status(existing.status, existing.lease_expires_at_ms, now);
        existing.status = OpStatusKind::Unknown;
        existing.updated_at = now;
        if resolved == OpStatusKind::Unknown {
            return Ok(None);
        }
        Ok(Some(existing.to_status_record(&op_id, now)))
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
        let st = lock_or_recover(&self.state);
        Ok(st
            .op_dedupe
            .get(&(caller.to_owned(), op_id.clone()))
            .map(|e| e.to_status_record(&op_id, now)))
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let mut st = lock_or_recover(&self.state);
        let target_floor = through_seq.min(st.head_seq());
        let before = st.events.len();
        st.events.retain(|e| e.seq > target_floor);
        if target_floor > st.events_floor_seq {
            st.events_floor_seq = target_floor;
        }
        Ok((before - st.events.len()) as u64)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let st = lock_or_recover(&self.state);
        match req {
            StoreRead::Snapshot { reads } => {
                validate_snapshot_reads(&reads)?;
                let meta = st.sync_meta();
                let mut results = Vec::with_capacity(reads.len());
                for sub in reads {
                    results.push(read_mem_single(&st, sub)?);
                }
                Ok(StoreReadResult::Snapshot(StoreSnapshot {
                    store_uid: meta.store_uid,
                    schema_version: meta.schema_version,
                    seq: meta.head_seq,
                    events_floor_seq: meta.events_floor_seq,
                    results,
                }))
            }
            single => read_mem_single(&st, single),
        }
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
        let st = lock_or_recover(&self.state);
        let Some(tbl) = st.tables.get(&spec.name) else {
            return Ok(None);
        };
        match &req {
            StoreRead::TableGet { pk, .. } => {
                tbl.get(spec, pk.clone()).map(|row| Some(StoreReadResult::TableRow(row)))
            }
            StoreRead::TableQuery { query, .. } => {
                tbl.query(spec, query).map(|rows| Some(StoreReadResult::TableRows(rows)))
            }
            _ => unreachable!(),
        }
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let clean = validate_table_revs_request(tables)?;
        if clean.is_empty() {
            return Ok(Some(BTreeMap::new()));
        }
        let st = lock_or_recover(&self.state);
        let mut out = BTreeMap::new();
        for table in clean {
            if st.tables.contains_key(&table) {
                let rev = st.table_revs.get(&table).copied().unwrap_or(0);
                out.insert(table, rev);
            }
        }
        Ok(Some(out))
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.hub.subscribe(handles, false)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.hub.subscribe(&[], true)
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        self.hub.subscribe_filtered(
            handles.unwrap_or(&[]),
            handles.is_none(),
            Some(filter.clone()),
        )
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        let state = lock_or_recover(&self.state);
        state.nodes.get(id.trim()).filter(|n| n.deleted).map(|n| n.tags.clone())
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.hub.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.hub.isolated_edge_kinds()
    }

    fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    fn after_cursor(&self) -> Result<u64, String> {
        Ok(lock_or_recover(&self.state).after_cursor)
    }

    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let mut st = lock_or_recover(&self.state);
        if seq > st.after_cursor {
            st.after_cursor = seq;
        }
        Ok(st.after_cursor)
    }

    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        let key = validate_lease_fence_args(lease_key, fencing_token)?;
        let now = (self.clock)();
        let mut st = lock_or_recover(&self.state);
        let active = st
            .nodes
            .get(key)
            .filter(|n| !n.deleted)
            .map(|n| (n.tags.as_slice(), &n.body));
        verify_lease_fence(key, fencing_token, active, now)?;
        if seq > st.after_cursor {
            st.after_cursor = seq;
        }
        Ok(st.after_cursor)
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
        let rel = crate::backend::validate_store_relative_path(path)?;
        let mut st = lock_or_recover(&self.state);
        match action {
            StoreFileAction::Write { data, overwrite } => {
                if data.len() > crate::backend::MAX_STORE_FILE_ACTION_BYTES {
                    return Err(format!(
                        "store file_action write exceeds {} bytes limit (got {})",
                        crate::backend::MAX_STORE_FILE_ACTION_BYTES,
                        data.len()
                    ));
                }
                if !overwrite {
                    if let Some(existing) = st.files.get(&rel) {
                        return Ok(StoreFileResult::Written {
                            wrote: false,
                            size_bytes: u64::try_from(existing.len()).unwrap_or(u64::MAX),
                        });
                    }
                }
                let size_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
                st.files.insert(rel, data);
                Ok(StoreFileResult::Written { wrote: true, size_bytes })
            }
            StoreFileAction::Read => Ok(StoreFileResult::Bytes { data: st.files.get(&rel).cloned() }),
            StoreFileAction::Delete => {
                Ok(StoreFileResult::Deleted { deleted: st.files.remove(&rel).is_some() })
            }
            StoreFileAction::Exists => {
                Ok(StoreFileResult::Exists { exists: st.files.contains_key(&rel) })
            }
        }
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let clean = validate_sibling_filename(filename, None)?;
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
        let sib = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&self.clock)));
        let entry = guard.entry(clean).or_insert(sib);
        Ok(Some(Arc::clone(entry) as Arc<dyn StoreBackend>))
    }

    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        use std::ops::Bound;
        let cap = limit.clamp(1, 5000);
        let st = lock_or_recover(&self.state);
        let iter = match after_id {
            Some(c) => st.nodes.range::<str, _>((Bound::Excluded(c), Bound::Unbounded)),
            None => st.nodes.range::<str, _>((Bound::Unbounded, Bound::Unbounded)),
        };
        Ok(iter.filter(|(_, n)| !n.deleted).map(|(_, n)| n.clone()).take(cap).collect())
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let clean = crate::backend::validate_droppable_table(table)?;
        let mut st = lock_or_recover(&self.state);
        let removed = st.tables.remove(&clean).is_some();
        if removed {
            let rev = st.table_revs.entry(clean).or_insert(0);
            *rev = rev.saturating_add(1);
            st.schema_version = st.schema_version.saturating_add(1);
        }
        Ok(removed)
    }

    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        let st = lock_or_recover(&self.state);
        export_mem_state(&st, req)
    }
}

fn export_mem_state(
    st: &MemoryState,
    req: crate::export::StoreExportRequest,
) -> Result<crate::export::StoreExportResult, String> {
    use crate::export::{
        clamp_export_limit, count_memory_blobs, export_memory_blobs, ExportEdgeCursor,
        ExportTableInfo, ExportTableKey, ExportTagCursor, StoreExportManifest,
        StoreExportRequest as Q, StoreExportResult as R,
    };
    use std::ops::Bound;

    match req {
        Q::Manifest { include_blobs } => {
            let mut active_nodes = 0u64;
            let mut deleted_nodes = 0u64;
            let mut max_node_updated_at: Option<i64> = None;
            for n in st.nodes.values() {
                if n.deleted {
                    deleted_nodes += 1;
                } else {
                    active_nodes += 1;
                }
                max_node_updated_at =
                    Some(max_node_updated_at.map_or(n.updated_at, |m| m.max(n.updated_at)));
            }
            let mut tables: Vec<ExportTableInfo> = st
                .tables
                .values()
                .map(|t| {
                    let (version_sum, max_updated_at) = if t.spec.versioned {
                        let mut sum = Some(0u64);
                        let mut max_ts: Option<i64> = None;
                        for r in t.rows.values() {
                            sum = sum.and_then(|acc| acc.checked_add(r.version.unwrap_or(1)));
                            if let Some(ts) = r.updated_at {
                                max_ts = Some(max_ts.map_or(ts, |m| m.max(ts)));
                            }
                        }
                        (sum, max_ts)
                    } else {
                        (None, None)
                    };
                    ExportTableInfo {
                        spec: t.spec.clone(),
                        row_count: t.rows.len() as u64,
                        version_sum,
                        max_updated_at,
                        affinity_inferred: false,
                    }
                })
                .collect();
            tables.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
            Ok(R::Manifest(StoreExportManifest {
                source_kind: "memory".to_string(),
                sync_meta: st.sync_meta(),
                after_cursor: st.after_cursor,
                active_nodes,
                deleted_nodes,
                node_tag_entries: st.node_tag_index.len() as u64,
                edges: st.edges.len() as u64,
                events: st.events.len() as u64,
                min_event_seq: st.events.first().map(|e| e.seq),
                max_event_seq: st.events.last().map(|e| e.seq),
                max_node_updated_at,
                tables,
                blobs: include_blobs.then(|| count_memory_blobs(st.files.keys())),
            }))
        }
        Q::Nodes { after_id, min_updated_at, limit } => {
            let cap = clamp_export_limit(limit);
            let start = after_id.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
            let mut rows: Vec<Node> = st
                .nodes
                .range::<str, _>((start, Bound::Unbounded))
                .filter(|(_, n)| min_updated_at.is_none_or(|ts| n.updated_at >= ts))
                .map(|(_, n)| n.clone())
                .take(cap + 1)
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more.then(|| rows.last().map(|n| n.id.clone())).flatten();
            Ok(R::Nodes { rows, next_cursor })
        }
        Q::NodeTagEntries { after, limit } => {
            let cap = clamp_export_limit(limit);
            let start_key = after.map(|c| (c.tag, c.node_id));
            let start = start_key.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            let mut rows: Vec<NodeTagEntry> = st
                .node_tag_index
                .range((start, Bound::Unbounded))
                .map(|((tag, node_id), (source, created_at))| NodeTagEntry {
                    tag: tag.clone(),
                    node_id: node_id.clone(),
                    source: source.clone(),
                    created_at: *created_at,
                })
                .take(cap + 1)
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more
                .then(|| {
                    rows.last()
                        .map(|e| ExportTagCursor { tag: e.tag.clone(), node_id: e.node_id.clone() })
                })
                .flatten();
            Ok(R::NodeTagEntries { rows, next_cursor })
        }
        Q::Edges { after, limit } => {
            let cap = clamp_export_limit(limit);
            let start_key = after.map(|c| (c.src, c.dst, c.kind));
            let start = start_key.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            let mut rows: Vec<Edge> = st
                .edges
                .range((start, Bound::Unbounded))
                .map(|(_, e)| e.clone())
                .take(cap + 1)
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more
                .then(|| {
                    rows.last().map(|e| ExportEdgeCursor {
                        src: e.src.clone(),
                        dst: e.dst.clone(),
                        kind: e.kind.clone(),
                    })
                })
                .flatten();
            Ok(R::Edges { rows, next_cursor })
        }
        Q::Events { after_seq, through_seq, limit } => {
            let cap = clamp_export_limit(limit);
            let idx = st.events.partition_point(|e| e.seq <= after_seq);
            let mut rows: Vec<StoreEvent> = st.events[idx..]
                .iter()
                .take_while(|e| through_seq.is_none_or(|hi| e.seq <= hi))
                .take(cap + 1)
                .cloned()
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more.then(|| rows.last().map(|e| e.seq)).flatten();
            Ok(R::Events { rows, next_cursor })
        }
        Q::TableRows { table, after_pk, min_updated_at, limit } => {
            let clean = crate::backend::validate_noncore_table(&table)?;
            let tbl = st
                .tables
                .get(&clean)
                .ok_or_else(|| format!("table '{clean}' does not exist"))?;
            let cap = clamp_export_limit(limit);
            let start_key = after_pk
                .map(|pk| {
                    let valid = tbl.spec.validate_pk(pk)?;
                    MemKey::from_pk(&valid, &clean)
                })
                .transpose()?;
            let start = start_key.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            let min_ts = min_updated_at.filter(|_| tbl.spec.versioned);
            let mut rows: Vec<RowData> = tbl
                .rows
                .range((start, Bound::Unbounded))
                .filter(|(_, r)| min_ts.is_none_or(|ts| r.updated_at.unwrap_or(0) >= ts))
                .map(|(_, r)| r.clone())
                .take(cap + 1)
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more
                .then(|| rows.last().and_then(|r| r.columns.get(&tbl.spec.primary_key).cloned()))
                .flatten();
            Ok(R::TableRows { rows, next_cursor })
        }
        Q::TableKeys { table, after_pk, limit } => {
            let clean = crate::backend::validate_noncore_table(&table)?;
            let tbl = st
                .tables
                .get(&clean)
                .ok_or_else(|| format!("table '{clean}' does not exist"))?;
            let cap = clamp_export_limit(limit);
            let start_key = after_pk
                .map(|pk| {
                    let valid = tbl.spec.validate_pk(pk)?;
                    MemKey::from_pk(&valid, &clean)
                })
                .transpose()?;
            let start = start_key.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            let mut rows: Vec<ExportTableKey> = tbl
                .rows
                .range((start, Bound::Unbounded))
                .filter_map(|(_, r)| {
                    r.columns.get(&tbl.spec.primary_key).cloned().map(|pk| ExportTableKey {
                        pk,
                        version: r.version,
                        updated_at: r.updated_at,
                    })
                })
                .take(cap + 1)
                .collect();
            let has_more = rows.len() > cap;
            rows.truncate(cap);
            let next_cursor = has_more.then(|| rows.last().map(|k| k.pk.clone())).flatten();
            Ok(R::TableKeys { rows, next_cursor })
        }
        Q::Blobs { after_path, limit } => {
            Ok(export_memory_blobs(&st.files, after_path.as_deref(), limit))
        }
    }
}

fn read_mem_single(st: &MemoryState, req: StoreRead) -> Result<StoreReadResult, String> {
    use StoreReadResult as R;
    match req {
        StoreRead::Node { id } => {
            let id = validate_id("node id", &id)?;
            Ok(R::Node(st.nodes.get(id).filter(|n| !n.deleted).cloned()))
        }
        StoreRead::Nodes { owner, tags, any_tags, exclude_tags, order_by, limit } => {
            let owner = opt_trimmed_str(owner.as_deref());
            let req_tags = normalize_tag_filter(&tags)?;
            let any_tags = normalize_tag_filter(&any_tags)?;
            let excl_tags = normalize_tag_filter(&exclude_tags)?;
            let mut nodes: Vec<Node> = st
                .nodes
                .values()
                .filter(|n| {
                    !n.deleted
                        && owner.is_none_or(|o| n.owner == o)
                        && node_matches_tag_filters(&n.tags, &req_tags, &any_tags, &excl_tags)
                })
                .cloned()
                .collect();
            let ord = order_by.unwrap_or_default();
            nodes.sort_by(|a, b| ord.cmp_nodes(a, b));
            nodes.truncate(limit.unwrap_or(100).clamp(1, 500));
            Ok(R::Nodes(nodes))
        }
        StoreRead::TagCounts { prefix } => {
            let pfx = opt_trimmed_str(prefix.as_deref()).map(str::to_ascii_lowercase);
            let mut counts: BTreeMap<String, (usize, i64)> = BTreeMap::new();
            for ((tag, nid), (_, created_at)) in &st.node_tag_index {
                if pfx.as_deref().is_some_and(|p| !tag.starts_with(p)) {
                    continue;
                }
                if st.nodes.get(nid).is_some_and(|n| !n.deleted) {
                    let slot = counts.entry(tag.clone()).or_insert((0, *created_at));
                    slot.0 += 1;
                    if *created_at < slot.1 {
                        slot.1 = *created_at;
                    }
                }
            }
            let mut out: Vec<TagCount> = counts
                .into_iter()
                .map(|(tag, (count, created_at))| TagCount { tag, count, created_at })
                .collect();
            out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));
            Ok(R::TagCounts(out))
        }
        StoreRead::NodeTagEntries { id, tag, before_ts, before_id, limit } => {
            let id_f = opt_trimmed_str(id.as_deref());
            let tag_f = opt_trimmed_str(tag.as_deref()).map(str::to_ascii_lowercase);
            let bid_f = opt_trimmed_str(before_id.as_deref());
            let mut out: Vec<NodeTagEntry> = st
                .node_tag_index
                .iter()
                .filter_map(|((t, nid), (source, created_at))| {
                    if id_f.is_some_and(|want| nid != want) {
                        return None;
                    }
                    if tag_f.as_deref().is_some_and(|want| t != want) {
                        return None;
                    }
                    if let Some(bts) = before_ts {
                        let ok = *created_at < bts
                            || (*created_at == bts && bid_f.is_some_and(|bid| nid.as_str() < bid));
                        if !ok {
                            return None;
                        }
                    }
                    if st.nodes.get(nid).is_none_or(|n| n.deleted) {
                        return None;
                    }
                    Some(NodeTagEntry {
                        tag: t.clone(),
                        node_id: nid.clone(),
                        source: source.clone(),
                        created_at: *created_at,
                    })
                })
                .collect();
            out.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| b.node_id.cmp(&a.node_id))
                    .then_with(|| a.tag.cmp(&b.tag))
            });
            out.truncate(limit.unwrap_or(200).clamp(1, 5000));
            Ok(R::NodeTagEntries(out))
        }
        StoreRead::Edges { src, dst, kind } => {
            let src = opt_trimmed_str(src.as_deref());
            let dst = opt_trimmed_str(dst.as_deref());
            let kind_filter = kind.as_deref().map(|k| validate_edge_kind(Some(k))).transpose()?;
            let mut edges: Vec<Edge> = st
                .edges
                .values()
                .filter(|e| {
                    src.is_none_or(|s| e.src == s)
                        && dst.is_none_or(|d| e.dst == d)
                        && kind_filter.as_deref().is_none_or(|k| e.kind == k)
                })
                .cloned()
                .collect();
            edges.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.src.cmp(&b.src))
                    .then_with(|| a.dst.cmp(&b.dst))
                    .then_with(|| a.kind.cmp(&b.kind))
            });
            Ok(R::Edges(edges))
        }
        StoreRead::EventsSince { since_seq, limit } => {
            let lim = limit.unwrap_or(500).clamp(1, 5000);
            let start = st.events.partition_point(|e| e.seq <= since_seq);
            let end = (start + lim).min(st.events.len());
            Ok(R::Events(st.events[start..end].to_vec()))
        }
        StoreRead::EventsQuery { query } => {
            query.validate()?;
            if query.is_empty_range() {
                return Ok(R::Events(Vec::new()));
            }
            let lim = query.clamped_limit();
            let start = st.events.partition_point(|e| e.seq <= query.since_seq);
            let end = match query.max_seq {
                Some(hi) => st.events.partition_point(|e| e.seq <= hi),
                None => st.events.len(),
            };
            let slice = &st.events[start..end.max(start)];
            let mut out = Vec::new();
            let push_match = |ev: &StoreEvent, out: &mut Vec<StoreEvent>| {
                if query.matches(ev) {
                    let mut item = ev.clone();
                    query.project(&mut item);
                    out.push(item);
                }
            };
            if query.descending {
                for ev in slice.iter().rev() {
                    push_match(ev, &mut out);
                    if out.len() >= lim {
                        break;
                    }
                }
            } else {
                for ev in slice {
                    push_match(ev, &mut out);
                    if out.len() >= lim {
                        break;
                    }
                }
            }
            Ok(R::Events(out))
        }
        StoreRead::HeadSeq => Ok(R::HeadSeq(st.head_seq())),
        StoreRead::AfterCursor => Ok(R::AfterCursor(st.after_cursor)),
        StoreRead::SyncMeta => Ok(R::SyncMeta(st.sync_meta())),
        StoreRead::Snapshot { .. } => Err("nested StoreRead::Snapshot is not allowed".into()),
        StoreRead::TableGet { table, pk } => {
            let tbl = st.tables.get(&table).ok_or_else(|| {
                format!("table '{table}' is not registered; call ensure_table first")
            })?;
            tbl.get(&tbl.spec, pk).map(R::TableRow)
        }
        StoreRead::TableQuery { table, query } => {
            let tbl = st.tables.get(&table).ok_or_else(|| {
                format!("table '{table}' is not registered; call ensure_table first")
            })?;
            tbl.query(&tbl.spec, &query).map(R::TableRows)
        }
    }
}

pub use crate::store::NoopBackend;

/// Opens a fresh in-process [`MemoryBackend`]-backed [`crate::Store`].
pub fn in_memory_store() -> crate::Store {
    crate::Store::from_backend(Arc::new(MemoryBackend::new()))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryStoreOpener;

impl crate::StoreOpener for MemoryStoreOpener {
    fn open(&self, target: &crate::StoreTarget) -> Result<crate::Store, String> {
        match target {
            crate::StoreTarget::Memory => Ok(in_memory_store()),
            crate::StoreTarget::Sqlite(p) => Err(format!(
                "sqlite feature is disabled; cannot open SQLite store '{}'",
                p.display()
            )),
            crate::StoreTarget::Uri(u) => Err(format!(
                "unsupported store URI target '{}'",
                crate::adapter::redact_store_url_secrets(u)
            )),
        }
    }
}
