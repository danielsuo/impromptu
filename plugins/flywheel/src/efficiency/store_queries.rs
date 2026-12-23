//! Read-only Store query & normalization helpers for `efficiency`.

use super::{
    nonneg_i64, sum_opt_u64, BucketHeadroom, ReviewEntry, TaskLifecycle, UsageSample,
};
use impromptu_store::{
    ColSpec, ColType, Filter, IndexSpec, Node, NodeQuery, OrderBy, RowData, SqlVal, Store,
    StoreEvent, StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";
const QUERY_PAGE_LIMIT: usize = 500;
const EVENT_PAGE_LIMIT: usize = 1_000;
const EVENT_MAX_SCAN: usize = 500_000;
const EVENT_BINARY_SEEK_BACKOFF: u64 = 64;

#[derive(Clone, Debug)]
pub(super) struct EfficiencyModelRow {
    pub(super) id: String,
    pub(super) provider: String,
    pub(super) tier: String,
    pub(super) available: bool,
    pub(super) quota_pct: Option<f64>,
    pub(super) no_limit: bool,
    pub(super) effective_bucket_keys: Vec<String>,
}

impl EfficiencyModelRow {
    fn from_row(r: &RowData) -> Self {
        let provider = col_text(r, "provider");
        let surface = col_opt_text(r, "surface");
        let bucket_id = col_opt_text(r, "bucket_id");
        let meta = col_json(r, "meta");
        let effective_bucket_keys = extract_model_bucket_keys(
            meta.as_object(),
            Some(provider.as_str()),
            surface.as_deref(),
            bucket_id.as_deref(),
        );
        Self {
            id: col_text(r, "id"),
            provider,
            tier: col_text(r, "tier"),
            available: col_bool(r, "available"),
            quota_pct: col_opt_f64(r, "quota_pct"),
            no_limit: col_bool(r, "no_limit"),
            effective_bucket_keys,
        }
    }
}

pub(super) struct EfficiencyQuotaProfileRow {
    bucket_key: String,
    display_name: String,
    constraints: Value,
}

impl EfficiencyQuotaProfileRow {
    fn from_row(r: &RowData) -> Self {
        Self {
            bucket_key: col_text(r, "bucket_key"),
            display_name: col_text(r, "display_name"),
            constraints: col_json(r, "constraints"),
        }
    }
}

pub(super) struct EfficiencyQuotaSnapshotRow {
    bucket_key: String,
    constraint_id: String,
    remaining_fraction: Option<f64>,
    remaining_units: Option<f64>,
    limit_units: Option<f64>,
}

impl EfficiencyQuotaSnapshotRow {
    fn from_row(r: &RowData) -> Self {
        Self {
            bucket_key: col_text(r, "bucket_key"),
            constraint_id: col_text(r, "constraint_id"),
            remaining_fraction: col_opt_f64(r, "remaining_fraction"),
            remaining_units: col_opt_f64(r, "remaining_units"),
            limit_units: col_opt_f64(r, "limit_units"),
        }
    }

    fn resolved_fraction(&self) -> Option<f64> {
        self.remaining_fraction.or_else(|| {
            match (self.remaining_units, self.limit_units) {
                (Some(rem), Some(lim)) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
                _ => None,
            }
        })
    }
}

pub(super) struct EfficiencyQuotaBucketRow {
    bucket_key: String,
    provider: String,
    display_name: String,
    no_limit: bool,
    remaining_fraction: Option<f64>,
}

impl EfficiencyQuotaBucketRow {
    fn from_row(r: &RowData) -> Self {
        Self {
            bucket_key: col_text(r, "bucket_key"),
            provider: col_text(r, "provider"),
            display_name: col_text(r, "display_name"),
            no_limit: col_bool(r, "no_limit"),
            remaining_fraction: col_opt_f64(r, "remaining_fraction"),
        }
    }
}

fn usage_events_spec() -> TableSpec {
    TableSpec {
        name: "usage_events".into(),
        primary_key: "event_id".into(),
        columns: vec![
            ColSpec::new("event_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::new("agent_id", ColType::Text),
            ColSpec::nullable("session_id", ColType::Text),
            ColSpec::nullable("task_id", ColType::Text),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("model", ColType::Text),
            ColSpec::new("http_attempts", ColType::Int),
            ColSpec::new("completed_turns", ColType::Int),
            ColSpec::new("errors_429", ColType::Int),
            ColSpec::new("requests_429_tracked", ColType::Int),
            ColSpec::nullable("input_uncached", ColType::Int),
            ColSpec::nullable("cache_read", ColType::Int),
            ColSpec::nullable("cache_write_total", ColType::Int),
            ColSpec::nullable("input_tool_use", ColType::Int),
            ColSpec::nullable("output_visible", ColType::Int),
            ColSpec::nullable("output_thought", ColType::Int),
            ColSpec::nullable("ttft_ms", ColType::Int),
            ColSpec::new("payload", ColType::Json),
        ],
        indexes: vec![IndexSpec {
            name: "idx_usage_events_ts".into(),
            columns: vec!["ts_ms".into(), "event_id".into()],
            unique: false,
        }],
        versioned: false,
    }
}

fn quota_profiles_spec() -> TableSpec {
    TableSpec {
        name: "quota_profiles".into(),
        primary_key: "bucket_key".into(),
        columns: vec![
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("constraints", ColType::Json),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn quota_snapshots_spec() -> TableSpec {
    TableSpec {
        name: "quota_snapshots".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("constraint_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::nullable("remaining_fraction", ColType::Real),
            ColSpec::nullable("remaining_units", ColType::Real),
            ColSpec::nullable("limit_units", ColType::Real),
        ],
        indexes: vec![IndexSpec {
            name: "idx_quota_snapshots_ts".into(),
            columns: vec!["ts_ms".into(), "id".into()],
            unique: false,
        }],
        versioned: false,
    }
}

fn quota_buckets_spec() -> TableSpec {
    TableSpec {
        name: "quota_buckets".into(),
        primary_key: "bucket_key".into(),
        columns: vec![
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("no_limit", ColType::Bool),
            ColSpec::nullable("remaining_fraction", ColType::Real),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn models_spec() -> TableSpec {
    TableSpec {
        name: "models".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("tier", ColType::Text),
            ColSpec::new("available", ColType::Bool),
            ColSpec::nullable("quota_pct", ColType::Real),
            ColSpec::nullable("bucket_id", ColType::Text),
            ColSpec::nullable("surface", ColType::Text),
            ColSpec::new("no_limit", ColType::Bool),
            ColSpec::new("meta", ColType::Json),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn try_query_rows(
    store: &Store,
    spec: &TableSpec,
    query: TableQuery,
) -> Result<Vec<RowData>, String> {
    let req = StoreRead::TableQuery {
        table: spec.name.clone(),
        query,
    };
    match store.try_read_table_spec(spec, req)? {
        Some(StoreReadResult::TableRows(rows)) => Ok(rows),
        Some(_) => Err(format!("unexpected result querying '{}'", spec.name)),
        None => Ok(Vec::new()),
    }
}

fn col_text(r: &RowData, k: &str) -> String {
    match r.columns.get(k) {
        Some(SqlVal::Text(s)) => s.clone(),
        _ => String::new(),
    }
}

fn col_opt_text(r: &RowData, k: &str) -> Option<String> {
    match r.columns.get(k) {
        Some(SqlVal::Text(s)) => Some(s.clone()),
        _ => None,
    }
}

fn col_i64(r: &RowData, k: &str) -> i64 {
    match r.columns.get(k) {
        Some(SqlVal::Int(v)) => *v,
        _ => 0,
    }
}

fn col_opt_i64(r: &RowData, k: &str) -> Option<i64> {
    match r.columns.get(k) {
        Some(SqlVal::Int(v)) => Some(*v),
        _ => None,
    }
}

fn col_opt_f64(r: &RowData, k: &str) -> Option<f64> {
    match r.columns.get(k) {
        Some(SqlVal::Real(v)) => Some(*v),
        Some(SqlVal::Int(v)) => Some(*v as f64),
        _ => None,
    }
}

fn col_bool(r: &RowData, k: &str) -> bool {
    match r.columns.get(k) {
        Some(SqlVal::Bool(v)) => *v,
        Some(SqlVal::Int(v)) => *v != 0,
        _ => false,
    }
}

fn col_json(r: &RowData, k: &str) -> Value {
    match r.columns.get(k) {
        Some(SqlVal::Json(v)) => v.clone(),
        Some(SqlVal::Text(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn push_unique_str(out: &mut Vec<String>, val: &str) {
    let trimmed = val.trim();
    if !trimmed.is_empty() && !out.iter().any(|s| s == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn extract_model_bucket_keys(
    meta: Option<&Map<String, Value>>,
    provider: Option<&str>,
    surface: Option<&str>,
    bucket_id: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(m) = meta {
        for key in ["effective_bucket_keys", "effectiveBucketKeys", "buckets"] {
            if let Some(arr) = m.get(key).and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = non_empty_str(Some(v)) {
                        push_unique_str(&mut out, &s);
                    }
                }
            }
        }
        if let Some(bk) = non_empty_str(m.get("bucket_key")).or_else(|| non_empty_str(m.get("bucketKey"))) {
            push_unique_str(&mut out, &bk);
        }
        if let Some(sid) = non_empty_str(m.get("slot_id"))
            .or_else(|| non_empty_str(m.get("slotId")))
            .or_else(|| non_empty_str(m.get("slot_family")))
            .or_else(|| non_empty_str(m.get("slotFamily")))
        {
            let slot_key = if sid.starts_with("slot:") { sid } else { format!("slot:{sid}") };
            push_unique_str(&mut out, &slot_key);
        }
    }
    let has_non_slot_bucket = out.iter().any(|k| !k.starts_with("slot:"));
    if !has_non_slot_bucket {
        if let Some(bid) = bucket_id.map(str::trim).filter(|s| !s.is_empty()) {
            if bid.contains(':') {
                push_unique_str(&mut out, bid);
            } else if let Some(prov) = provider.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(surf) = surface.map(str::trim).filter(|s| !s.is_empty()) {
                    push_unique_str(&mut out, &format!("{prov}:{surf}:{bid}"));
                    if surf.starts_with(&format!("{prov}:")) {
                        push_unique_str(&mut out, &format!("{surf}:{bid}"));
                    }
                }
                push_unique_str(&mut out, &format!("{prov}:{bid}"));
            }
            push_unique_str(&mut out, bid);
        }
    }
    out
}

impl UsageSample {
    fn from_row(r: &RowData) -> Self {
        let payload = col_json(r, "payload");
        let payload_tokens = payload.get("tokens");
        let cw_5m = payload_tokens.and_then(|t| t.get("cache_write_5m")).and_then(Value::as_u64);
        let cw_1h = payload_tokens.and_then(|t| t.get("cache_write_1h")).and_then(Value::as_u64);
        let cw_other = payload_tokens.and_then(|t| t.get("cache_write_other")).and_then(Value::as_u64);
        let payload_cw = sum_opt_u64([cw_5m, cw_1h, cw_other]);
        let cache_write = col_opt_i64(r, "cache_write_total")
            .and_then(nonneg_i64)
            .or(payload_cw);
        let role = payload
            .pointer("/provenance/role")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let is_retry = payload
            .pointer("/outcome/is_retry")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || payload
                .pointer("/outcome/attempt_idx")
                .and_then(Value::as_u64)
                .is_some_and(|a| a > 0);
        let agent_id = col_text(r, "agent_id");
        let session_id = col_opt_text(r, "session_id");
        let session_key = session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(agent_id.trim())
            .to_string();

        Self {
            event_id: col_text(r, "event_id"),
            ts_ms: col_i64(r, "ts_ms"),
            agent_id,
            role,
            session_key,
            task_id: col_opt_text(r, "task_id")
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            provider: col_text(r, "provider"),
            bucket_key: col_text(r, "bucket_key"),
            model: col_text(r, "model"),
            http_attempts: nonneg_i64(col_i64(r, "http_attempts")).unwrap_or(0),
            completed_turns: nonneg_i64(col_i64(r, "completed_turns")).unwrap_or(0),
            errors_429: nonneg_i64(col_i64(r, "errors_429")).unwrap_or(0),
            requests_429_tracked: nonneg_i64(col_i64(r, "requests_429_tracked")).unwrap_or(0),
            is_retry,
            ttft_ms: col_opt_i64(r, "ttft_ms").and_then(nonneg_i64),
            input_uncached: col_opt_i64(r, "input_uncached").and_then(nonneg_i64),
            cache_read: col_opt_i64(r, "cache_read").and_then(nonneg_i64),
            cache_write,
            input_tool_use: col_opt_i64(r, "input_tool_use").and_then(nonneg_i64),
            output_visible: col_opt_i64(r, "output_visible").and_then(nonneg_i64),
            output_thought: col_opt_i64(r, "output_thought").and_then(nonneg_i64),
        }
    }
}

pub(super) fn open_existing_telemetry_store(store: &Store) -> Result<Option<Store>, String> {
    if let Some(p) = store.path() {
        if p.file_name().and_then(|n| n.to_str()) == Some(TELEMETRY_DB_FILENAME) {
            return Ok(Some(store.clone()));
        }
        // Never create a fresh empty `telemetry.db` on disk during read-only inspection.
        let sibling_path = p.parent().map(|d| d.join(TELEMETRY_DB_FILENAME));
        if sibling_path.as_ref().is_some_and(|sp| !sp.is_file()) {
            return Ok(None);
        }
    }
    store.open_sibling(TELEMETRY_DB_FILENAME)
}

pub(super) fn query_usage_rows_since(
    tel_store: &Store,
    since_ms: i64,
    until_ms: i64,
) -> Result<Vec<UsageSample>, String> {
    let spec = usage_events_spec();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor_ts = since_ms;
    loop {
        let q = TableQuery::new()
            .filter(Filter::gte("ts_ms", cursor_ts))
            .filter(Filter::lte("ts_ms", until_ms))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("event_id"))
            .limit(QUERY_PAGE_LIMIT);
        let page = try_query_rows(tel_store, &spec, q)?;
        let n = page.len();
        let last_ts = page.last().map(|r| col_i64(r, "ts_ms"));
        for row in &page {
            let s = UsageSample::from_row(row);
            if seen.insert(s.event_id.clone()) {
                out.push(s);
            }
        }
        if n < QUERY_PAGE_LIMIT {
            break;
        }
        let Some(next_ts) = last_ts else {
            break;
        };
        if next_ts <= cursor_ts {
            break;
        }
        cursor_ts = next_ts;
    }
    Ok(out)
}

pub(super) fn load_models_and_headroom(
    store: &Store,
    tel_store: Option<&Store>,
    since_ms: i64,
) -> Result<(Vec<EfficiencyModelRow>, BTreeMap<String, BucketHeadroom>), String> {
    let (quota_profiles, quota_snapshots, quota_buckets) = match tel_store {
        Some(ts) => {
            let profiles = try_query_rows(ts, &quota_profiles_spec(), TableQuery::new())?
                .iter()
                .map(EfficiencyQuotaProfileRow::from_row)
                .collect();
            let snap_q = TableQuery::new()
                .filter(Filter::gte("ts_ms", since_ms))
                .order_by(OrderBy::desc("ts_ms"))
                .order_by(OrderBy::desc("id"))
                .limit(QUERY_PAGE_LIMIT);
            let snapshots = try_query_rows(ts, &quota_snapshots_spec(), snap_q)?
                .iter()
                .map(EfficiencyQuotaSnapshotRow::from_row)
                .collect();
            let buckets = try_query_rows(ts, &quota_buckets_spec(), TableQuery::new())?
                .iter()
                .map(EfficiencyQuotaBucketRow::from_row)
                .collect();
            (profiles, snapshots, buckets)
        }
        None => (Vec::new(), Vec::new(), Vec::new()),
    };
    let models: Vec<EfficiencyModelRow> =
        try_query_rows(store, &models_spec(), TableQuery::new())?
            .iter()
            .map(EfficiencyModelRow::from_row)
            .collect();
    let headroom = build_bucket_headroom(&quota_profiles, &quota_snapshots, &quota_buckets);
    Ok((models, headroom))
}

fn is_relevant_efficiency_event(kind: &str) -> bool {
    matches!(
        kind,
        "compaction.done"
            | "compaction.limit_reached"
            | "task.dispatched"
            | "task.approved"
            | "task.promoted"
            | "task_dispatch.failed"
            | "review.shift_left"
    )
}

/// Seeks via binary search on `events.seq` down to the first event at or after `since_ms` (with a
/// small seq back-off for minor out-of-order timestamps), then pages forward up to `until_ms`
/// filtering strictly to efficiency-relevant event kinds so large `24h`–`168h` windows remain fast.
pub(super) fn query_events_in_window(
    store: &Store,
    since_ms: i64,
    until_ms: i64,
) -> Result<Vec<StoreEvent>, String> {
    let head = store.head_seq()?;
    if head == 0 {
        return Ok(Vec::new());
    }
    let mut low: u64 = 0;
    let mut high: u64 = head;
    while low < high {
        let mid = low + (high - low) / 2;
        let probe = store.events_since(mid, Some(1))?;
        let Some(ev) = probe.first() else {
            break;
        };
        if ev.created_at < since_ms {
            low = ev.seq.max(mid + 1);
        } else {
            high = mid;
        }
    }
    let mut cursor = low.saturating_sub(EVENT_BINARY_SEEK_BACKOFF);
    let mut scanned = 0usize;
    let mut out = Vec::new();
    loop {
        if scanned >= EVENT_MAX_SCAN {
            break;
        }
        let page = store.events_since(cursor, Some(EVENT_PAGE_LIMIT))?;
        if page.is_empty() {
            break;
        }
        scanned = scanned.saturating_add(page.len());
        let next = page.last().map(|e| e.seq).unwrap_or(cursor);
        let mut past_until = false;
        for ev in page {
            if ev.created_at > until_ms {
                past_until = true;
                continue;
            }
            if ev.created_at >= since_ms && is_relevant_efficiency_event(&ev.kind) {
                out.push(ev);
            }
        }
        if next <= cursor || past_until {
            break;
        }
        cursor = next;
    }
    Ok(out)
}

pub(super) fn load_task_lifecycles(
    store: &Store,
    window_events: &[StoreEvent],
    reviews: &[ReviewEntry],
) -> Result<Vec<TaskLifecycle>, String> {
    let nodes = store.node_query(NodeQuery {
        tags: vec!["task".into()],
        limit: Some(2_000),
        ..Default::default()
    })?;

    let mut dispatched_at_by_task: BTreeMap<String, i64> = BTreeMap::new();
    let mut approved_at_by_task: BTreeMap<String, i64> = BTreeMap::new();
    let mut promoted_at_by_task: BTreeMap<String, i64> = BTreeMap::new();

    for ev in window_events {
        let tid = ev
            .payload
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let t = ev.target.trim();
                t.strip_prefix("node:").or(Some(t))
            });
        let Some(tid) = tid else { continue };
        match ev.kind.as_str() {
            "task.dispatched" => {
                dispatched_at_by_task
                    .entry(tid.to_string())
                    .and_modify(|cur| *cur = (*cur).min(ev.created_at))
                    .or_insert(ev.created_at);
            }
            "task.approved" => {
                approved_at_by_task
                    .entry(tid.to_string())
                    .and_modify(|cur| *cur = (*cur).min(ev.created_at))
                    .or_insert(ev.created_at);
            }
            "task.promoted" => {
                promoted_at_by_task
                    .entry(tid.to_string())
                    .and_modify(|cur| *cur = (*cur).min(ev.created_at))
                    .or_insert(ev.created_at);
            }
            _ => {}
        }
    }

    let mut first_review_by_task: BTreeMap<String, i64> = BTreeMap::new();
    for r in reviews {
        first_review_by_task
            .entry(r.task_id.clone())
            .and_modify(|cur| *cur = (*cur).min(r.created_ms))
            .or_insert(r.created_ms);
    }

    let mut out = Vec::new();
    for n in nodes {
        if n.deleted {
            continue;
        }
        out.push(parse_task_node(
            &n,
            &dispatched_at_by_task,
            &approved_at_by_task,
            &promoted_at_by_task,
            &first_review_by_task,
        ));
    }
    Ok(out)
}

fn parse_task_node(
    n: &Node,
    dispatched_at: &BTreeMap<String, i64>,
    approved_at: &BTreeMap<String, i64>,
    promoted_at: &BTreeMap<String, i64>,
    first_review_at: &BTreeMap<String, i64>,
) -> TaskLifecycle {
    let b = &n.body;
    let status = b
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| n.tags.iter().find_map(|t| t.strip_prefix("status:").map(str::to_string)))
        .unwrap_or_else(|| "todo".into());
    let mut workers = Vec::new();
    if let Some(arr) = b.get("dispatched_workers").and_then(Value::as_array) {
        for v in arr {
            if let Some(w) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                workers.push(w.to_string());
            }
        }
    }
    if let Some(w) = b
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !workers.iter().any(|existing| existing == w) {
            workers.push(w.to_string());
        }
    }
    TaskLifecycle {
        id: n.id.clone(),
        title: b.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        status,
        tags: n.tags.clone(),
        created_ms: b.get("created_ms").and_then(Value::as_i64),
        updated_ms: b.get("updated_at_ms").and_then(Value::as_i64).unwrap_or(n.updated_at),
        submitted_cl: b.get("submitted_cl").and_then(Value::as_u64),
        submitted_at_ms: b.get("submitted_at_ms").and_then(Value::as_i64),
        dispatched_model: b
            .get("dispatched_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        dispatched_workers: workers,
        dispatched_at_ms: b
            .get("dispatched_at_ms")
            .and_then(Value::as_i64)
            .or_else(|| dispatched_at.get(&n.id).copied()),
        approved_at_ms: b
            .get("approved_at_ms")
            .and_then(Value::as_i64)
            .or_else(|| approved_at.get(&n.id).copied()),
        promoted_at_ms: b
            .get("promoted_at_ms")
            .and_then(Value::as_i64)
            .or_else(|| promoted_at.get(&n.id).copied()),
        first_review_at_ms: first_review_at.get(&n.id).copied(),
    }
}

pub(super) fn load_reviews(store: &Store) -> Result<Vec<ReviewEntry>, String> {
    let nodes = store.node_query(NodeQuery {
        tags: vec!["review".into()],
        limit: Some(2_000),
        ..Default::default()
    })?;
    let mut out = Vec::new();
    for n in nodes {
        if n.deleted {
            continue;
        }
        let task_id = n
            .body
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let verdict = n
            .body
            .get("verdict")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        if task_id.is_empty() || verdict.is_empty() {
            continue;
        }
        let created_ms = n
            .body
            .get("created_ms")
            .and_then(Value::as_i64)
            .unwrap_or(n.updated_at);
        out.push(ReviewEntry {
            task_id,
            verdict,
            created_ms,
        });
    }
    Ok(out)
}

fn build_bucket_headroom(
    profiles: &[EfficiencyQuotaProfileRow],
    snapshots: &[EfficiencyQuotaSnapshotRow],
    buckets: &[EfficiencyQuotaBucketRow],
) -> BTreeMap<String, BucketHeadroom> {
    let mut out: BTreeMap<String, BucketHeadroom> = BTreeMap::new();
    for b in buckets {
        let e = out.entry(b.bucket_key.clone()).or_default();
        e.provider = b.provider.clone();
        e.display_name = b.display_name.clone();
        e.no_limit = b.no_limit;
        e.remaining_fraction = b.remaining_fraction;
    }
    for p in profiles {
        let e = out.entry(p.bucket_key.clone()).or_default();
        if e.display_name.is_empty() {
            e.display_name = p.display_name.clone();
        }
        if let Some(arr) = p.constraints.as_array() {
            for c in arr {
                let kind = c.get("kind").and_then(Value::as_str);
                if kind == Some("unmetered") {
                    e.no_limit = true;
                }
                let frac = match kind {
                    Some("rolling_budget") => c
                        .get("remaining_fraction")
                        .and_then(Value::as_f64)
                        .or_else(|| {
                            match (
                                c.get("remaining_units").and_then(Value::as_f64),
                                c.get("limit_units").and_then(Value::as_f64),
                            ) {
                                (Some(rem), Some(lim)) if lim > 0.0 => {
                                    Some((rem / lim).clamp(0.0, 1.0))
                                }
                                _ => None,
                            }
                        }),
                    Some("credit_balance") => {
                        match (
                            c.get("remaining").and_then(Value::as_f64),
                            c.get("limit").and_then(Value::as_f64),
                        ) {
                            (Some(rem), Some(lim)) if lim > 0.0 => {
                                Some((rem / lim).clamp(0.0, 1.0))
                            }
                            _ => None,
                        }
                    }
                    _ => c.get("remaining_fraction").and_then(Value::as_f64),
                };
                if let Some(rem) = frac {
                    e.remaining_fraction = Some(e.remaining_fraction.map_or(rem, |cur| cur.min(rem)));
                }
            }
        }
    }
    // Latest snapshot per `(bucket_key, constraint_id)` combined with `min` so an unexhausted
    // constraint (e.g. `rpm = 0.9`) never masks an exhausted constraint (e.g. `daily = 0.0`).
    let mut latest_snap: BTreeMap<(&str, &str), f64> = BTreeMap::new();
    let mut seen_pair: BTreeSet<(&str, &str)> = BTreeSet::new();
    for s in snapshots {
        let pair = (s.bucket_key.as_str(), s.constraint_id.as_str());
        if seen_pair.insert(pair) {
            if let Some(rem) = s.resolved_fraction() {
                latest_snap.insert(pair, rem);
            }
        }
    }
    let mut snap_min_by_bucket: BTreeMap<&str, f64> = BTreeMap::new();
    for ((bk, _cid), rem) in latest_snap {
        snap_min_by_bucket
            .entry(bk)
            .and_modify(|cur| *cur = cur.min(rem))
            .or_insert(rem);
    }
    for (bk, rem) in snap_min_by_bucket {
        let e = out.entry(bk.to_string()).or_default();
        e.remaining_fraction = Some(e.remaining_fraction.map_or(rem, |cur| cur.min(rem)));
    }
    out
}

/// Requires positive, confirmed quota headroom (`no_limit`, resolved bucket `remaining_fraction > 0.05`,
/// or `quota_pct > 5.0` without a depleted matched bucket) — unknown/untracked quota is never treated
/// as idle headroom for `EFF-PROV-01` or `EFF-PROV-05`.
pub(super) fn has_confirmed_headroom(
    m: &EfficiencyModelRow,
    headroom: &BTreeMap<String, BucketHeadroom>,
) -> bool {
    if !m.available {
        return false;
    }
    if m.quota_pct.is_some_and(|q| q <= 5.0) && !m.no_limit {
        return false;
    }
    let mut matched_any_bucket = false;
    let mut confirmed_bucket_headroom = false;
    for bk in &m.effective_bucket_keys {
        if let Some(h) = headroom.get(bk) {
            matched_any_bucket = true;
            if !h.no_limit && h.remaining_fraction.is_some_and(|r| r <= 0.05) {
                return false;
            }
            if h.no_limit || h.remaining_fraction.is_some_and(|r| r > 0.05) {
                confirmed_bucket_headroom = true;
            }
        }
    }
    if m.no_limit || confirmed_bucket_headroom {
        return true;
    }
    if !matched_any_bucket {
        return m.quota_pct.is_some_and(|q| q > 5.0);
    }
    m.quota_pct.is_some_and(|q| q > 5.0)
}

pub(super) fn resolve_sample_task_id<'a>(
    s: &'a UsageSample,
    worker_to_task: &'a BTreeMap<&'a str, &'a str>,
    task_by_id: &'a BTreeMap<&'a str, &'a TaskLifecycle>,
) -> Option<&'a str> {
    if let Some(ref tid) = s.task_id {
        return Some(tid.as_str());
    }
    if let Some(tid) = worker_to_task.get(s.agent_id.as_str()) {
        return Some(*tid);
    }
    for prefix in ["worker-", "reviewer-"] {
        if let Some(rest) = s.agent_id.strip_prefix(prefix) {
            let base = match rest.rsplit_once("-a") {
                Some((p, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => p,
                _ => rest,
            };
            if let Some(t) = task_by_id.get(base) {
                return Some(t.id.as_str());
            }
        }
    }
    None
}
