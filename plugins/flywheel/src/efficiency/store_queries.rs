//! Read-only Store query & normalization helpers for `efficiency`.

use super::{
    is_retry_attempt_agent_id, nonneg_i64, sum_opt_u64, BucketHeadroom, PromoteDwell, ReviewEntry,
    TaskLifecycle, UsageSample,
};
use crate::landing_gate::{
    extract_exempt_resolution, extract_submitted_token, extract_task_created_ms, parse_pos_ts_ms,
};
use crate::promote_train::{task_status, EVENT_TASK_PROMOTED};
use impromptu_store::{
    ColSpec, ColType, Filter, IndexSpec, Node, NodeQuery, OrderBy, RowData, SqlVal, Store,
    StoreEvent, StoreEventKind, StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";
const QUERY_PAGE_LIMIT: usize = 500;
const EVENT_PAGE_LIMIT: usize = 1_000;
const EVENT_MAX_SCAN: usize = 500_000;
const EVENT_BINARY_SEEK_BACKOFF: u64 = 64;
const LIFECYCLE_LOOKBACK_MS: i64 = 7 * 24 * 3_600_000;

const EDGE_DEPENDS_ON: &str = "depends_on";
const TAG_TASK: &str = "task";
const TAG_AGENT: &str = "agent";
const TAG_ACTOR: &str = "actor";
const TAG_PARKED: &str = "parked";
const TAG_STATUS_PREFIX: &str = "status:";
const TAG_STATUS_IN_REVIEW: &str = "status:in_review";
const TAG_STATUS_APPROVED: &str = "status:approved";
const EVENT_TASK_CREATED: &str = "task.created";
const EVENT_TASK_UPDATED: &str = "task.updated";
const EVENT_TASK_UNBLOCKED: &str = "task.unblocked";
const EVENT_TASK_NEEDS_DECISION: &str = "task.needs_decision";
const EVENT_TASK_DECIDED: &str = "task.decided";
const EVENT_TASK_DONE: &str = "task.done";
const EVENT_TASK_REOPENED: &str = "task.reopened";
const EVENT_TASK_DISPATCHED: &str = "task.dispatched";
const EVENT_TASK_APPROVED: &str = "task.approved";
const EVENT_COMPACTION_DONE: &str = "compaction.done";
const EVENT_COMPACTION_LIMIT: &str = "compaction.limit_reached";
const EVENT_TASK_DISPATCH_FAILED: &str = "task_dispatch.failed";
const EVENT_REVIEW_SHIFT_LEFT: &str = "review.shift_left";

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
    provider: String,
    display_name: String,
    constraints: Value,
}

impl EfficiencyQuotaProfileRow {
    fn from_row(r: &RowData) -> Self {
        Self {
            bucket_key: col_text(r, "bucket_key"),
            provider: col_text(r, "provider"),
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
            ColSpec::new("provider", ColType::Text),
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
    let (quota_profiles, quota_snapshots) = match tel_store {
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
            (profiles, snapshots)
        }
        None => (Vec::new(), Vec::new()),
    };
    let models: Vec<EfficiencyModelRow> =
        try_query_rows(store, &models_spec(), TableQuery::new())?
            .iter()
            .map(EfficiencyModelRow::from_row)
            .collect();
    let headroom = build_bucket_headroom(&quota_profiles, &quota_snapshots);
    Ok((models, headroom))
}

pub(super) struct EventScan {
    pub(super) events: Vec<StoreEvent>,
    /// Earliest timestamp scanned continuously without hitting the event-scan cap or pruned tail.
    pub(super) effective_since_ms: i64,
}

fn payload_str_list_any(payload: &Value, key: &str, pred: impl Fn(&str) -> bool) -> bool {
    payload
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(pred))
}

fn is_lifecycle_tag(tag: &str) -> bool {
    tag == TAG_PARKED || tag.starts_with(TAG_STATUS_PREFIX)
}

fn is_task_node_put(ev: &StoreEvent) -> bool {
    if ev.kind != StoreEventKind::NodePut.as_str() {
        return false;
    }
    let Some(tags) = ev.payload.get("tags").and_then(Value::as_array) else {
        return false;
    };
    let mut is_task = false;
    for tag in tags.iter().filter_map(Value::as_str) {
        if tag == TAG_AGENT || tag == TAG_ACTOR {
            return false;
        }
        if tag == TAG_TASK {
            is_task = true;
        }
    }
    is_task
}

fn is_lifecycle_event(ev: &StoreEvent) -> bool {
    let kind = ev.kind.as_str();
    if matches!(
        kind,
        EVENT_TASK_CREATED
            | EVENT_TASK_UPDATED
            | EVENT_TASK_UNBLOCKED
            | EVENT_TASK_NEEDS_DECISION
            | EVENT_TASK_DECIDED
            | EVENT_TASK_DONE
            | EVENT_TASK_REOPENED
            | EVENT_TASK_DISPATCHED
            | EVENT_TASK_APPROVED
            | EVENT_TASK_PROMOTED
    ) {
        return true;
    }
    if is_task_node_put(ev) {
        return true;
    }
    if kind == StoreEventKind::NodeTagsAdded.as_str() {
        return payload_str_list_any(&ev.payload, "delta", is_lifecycle_tag)
            || payload_str_list_any(&ev.payload, "tags", |t| t == TAG_STATUS_IN_REVIEW);
    }
    if kind == StoreEventKind::NodeTagsRemoved.as_str() {
        return payload_str_list_any(&ev.payload, "delta", is_lifecycle_tag);
    }
    if kind == StoreEventKind::EdgePut.as_str() || kind == StoreEventKind::EdgeDeleted.as_str() {
        return ev.payload.get("kind").and_then(Value::as_str) == Some(EDGE_DEPENDS_ON);
    }
    false
}

fn is_window_only_event(kind: &str) -> bool {
    matches!(
        kind,
        EVENT_COMPACTION_DONE
            | EVENT_COMPACTION_LIMIT
            | EVENT_TASK_DISPATCH_FAILED
            | EVENT_REVIEW_SHIFT_LEFT
    )
}

fn should_keep_event(ev: &StoreEvent, lookback_start_ms: i64, cur_start_ms: i64, until_ms: i64) -> bool {
    if ev.created_at < lookback_start_ms || ev.created_at > until_ms {
        return false;
    }
    if is_lifecycle_event(ev) {
        return true;
    }
    ev.created_at >= cur_start_ms && is_window_only_event(&ev.kind)
}

fn seek_seq_for_ts(store: &Store, high_seq: u64, since_ms: i64) -> Result<u64, String> {
    let mut low: u64 = 0;
    let mut high: u64 = high_seq;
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
    Ok(low.saturating_sub(EVENT_BINARY_SEEK_BACKOFF))
}

struct ScanSlice {
    start_cursor: u64,
    max_seq: Option<u64>,
    until_ms: i64,
    budget: usize,
}

struct ScanSliceOut {
    events: Vec<StoreEvent>,
    scanned: usize,
    first_seen: Option<(u64, i64)>,
}

fn scan_event_slice(
    store: &Store,
    slice: ScanSlice,
    keep: impl Fn(&StoreEvent) -> bool,
) -> Result<ScanSliceOut, String> {
    let mut cursor = slice.start_cursor;
    let mut scanned = 0usize;
    let mut first_seen = None;
    let mut events = Vec::new();
    while scanned < slice.budget {
        let rem_budget = slice.budget - scanned;
        let limit = match slice.max_seq {
            Some(max_seq) => {
                if cursor >= max_seq {
                    break;
                }
                let rem_seq = usize::try_from(max_seq - cursor).unwrap_or(usize::MAX);
                EVENT_PAGE_LIMIT.min(rem_budget).min(rem_seq)
            }
            None => EVENT_PAGE_LIMIT.min(rem_budget),
        };
        let page = store.events_since(cursor, Some(limit))?;
        if page.is_empty() {
            break;
        }
        let next = page.last().map(|e| e.seq).unwrap_or(cursor);
        let mut stop = false;
        for ev in page {
            if slice.max_seq.is_some_and(|max_seq| ev.seq > max_seq) {
                stop = true;
                break;
            }
            scanned = scanned.saturating_add(1);
            first_seen.get_or_insert((ev.seq, ev.created_at));
            if ev.created_at > slice.until_ms {
                stop = true;
                continue;
            }
            if keep(&ev) {
                events.push(ev);
            }
        }
        if next <= cursor || stop {
            break;
        }
        cursor = next;
    }
    Ok(ScanSliceOut {
        events,
        scanned,
        first_seen,
    })
}

/// Scans `[cur_start_ms, until_ms]` first with the full `EVENT_MAX_SCAN` budget, then spends any
/// remaining budget on a bounded 7-day lifecycle lookback `[cur_start_ms - 7d, cur_start_ms)`
/// anchored contiguously against the current window (never starving current-window events or
/// leaving a gap before `cur_start_ms`).
pub(super) fn query_events_with_lookback(
    store: &Store,
    cur_start_ms: i64,
    until_ms: i64,
) -> Result<EventScan, String> {
    query_events_with_lookback_bounded(store, cur_start_ms, until_ms, EVENT_MAX_SCAN)
}

fn query_events_with_lookback_bounded(
    store: &Store,
    cur_start_ms: i64,
    until_ms: i64,
    max_scan: usize,
) -> Result<EventScan, String> {
    let lookback_start_ms = cur_start_ms.saturating_sub(LIFECYCLE_LOOKBACK_MS);
    let head = store.head_seq()?;
    if head == 0 {
        return Ok(EventScan {
            events: Vec::new(),
            effective_since_ms: lookback_start_ms,
        });
    }
    let cur_cursor = seek_seq_for_ts(store, head, cur_start_ms)?;
    let keep = |ev: &StoreEvent| should_keep_event(ev, lookback_start_ms, cur_start_ms, until_ms);
    let cur_out = scan_event_slice(
        store,
        ScanSlice {
            start_cursor: cur_cursor,
            max_seq: None,
            until_ms,
            budget: max_scan,
        },
        keep,
    )?;

    let remaining = max_scan.saturating_sub(cur_out.scanned);
    if cur_cursor == 0 {
        let effective_since_ms = match cur_out.first_seen {
            Some((seq, ts)) if seq > 1 => lookback_start_ms.max(ts),
            _ => lookback_start_ms,
        };
        return Ok(EventScan {
            events: cur_out.events,
            effective_since_ms,
        });
    }
    if remaining == 0 {
        return Ok(EventScan {
            events: cur_out.events,
            effective_since_ms: cur_start_ms,
        });
    }

    let lb_cursor = seek_seq_for_ts(store, cur_cursor, lookback_start_ms)?;
    let rem_u64 = u64::try_from(remaining).unwrap_or(u64::MAX);
    let clamped_start = lb_cursor.max(cur_cursor.saturating_sub(rem_u64));
    let lb_out = scan_event_slice(
        store,
        ScanSlice {
            start_cursor: clamped_start,
            max_seq: Some(cur_cursor),
            until_ms,
            budget: remaining,
        },
        keep,
    )?;
    let effective_since_ms = if clamped_start > lb_cursor {
        lb_out
            .first_seen
            .or(cur_out.first_seen)
            .map_or(cur_start_ms, |(_, ts)| ts)
            .max(lookback_start_ms)
            .min(cur_start_ms)
    } else {
        match lb_out.first_seen.or(cur_out.first_seen) {
            Some((seq, ts)) if clamped_start == 0 && seq > 1 => lookback_start_ms.max(ts),
            _ => lookback_start_ms,
        }
    };
    let mut events = lb_out.events;
    events.extend(cur_out.events);
    Ok(EventScan {
        events,
        effective_since_ms,
    })
}

fn strip_node_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("node:").unwrap_or(trimmed)
}

fn event_task_id(ev: &StoreEvent) -> Option<&str> {
    ev.payload
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let t = strip_node_prefix(&ev.target);
            (!t.is_empty()).then_some(t)
        })
}

fn payload_status(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn node_put_status(payload: &Value) -> Option<String> {
    payload
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|tags| {
            tags.iter().filter_map(Value::as_str).find_map(|t| {
                t.strip_prefix(TAG_STATUS_PREFIX)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            })
        })
        .or_else(|| payload_status(payload, "status"))
}

fn task_event_transition(ev: &StoreEvent) -> Option<(Option<String>, String)> {
    let p = &ev.payload;
    let prev = payload_status(p, "prev_status");
    match ev.kind.as_str() {
        EVENT_TASK_UPDATED | EVENT_TASK_REOPENED => Some((prev, payload_status(p, "status")?)),
        EVENT_TASK_DONE => Some((prev, payload_status(p, "status").unwrap_or_else(|| "done".into()))),
        EVENT_TASK_UNBLOCKED => Some((
            prev.or_else(|| Some("blocked".into())),
            payload_status(p, "status").unwrap_or_else(|| "todo".into()),
        )),
        EVENT_TASK_NEEDS_DECISION => Some((
            prev,
            payload_status(p, "status").unwrap_or_else(|| "needs_decision".into()),
        )),
        EVENT_TASK_DECIDED => Some((
            prev.or_else(|| Some("needs_decision".into())),
            payload_status(p, "status")?,
        )),
        _ => None,
    }
}

fn is_held_status(status: &str) -> bool {
    matches!(status, "blocked" | "needs_decision" | "archived")
}

fn is_terminal_status(status: &str) -> bool {
    matches!(status, "done" | "archived")
}

fn is_worker_dispatch(ev: &StoreEvent) -> bool {
    ev.payload
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .is_none_or(|r| r.eq_ignore_ascii_case("worker"))
}

fn is_retry_dispatch_event(ev: &StoreEvent, first_review_ms: Option<i64>) -> bool {
    let p = &ev.payload;
    p.get("attempt").and_then(Value::as_u64).is_some_and(|a| a > 1)
        || p.get("round").and_then(Value::as_u64).is_some_and(|r| r > 1)
        || p.get("resumed").and_then(Value::as_bool) == Some(true)
        || p.get("worker_id")
            .and_then(Value::as_str)
            .is_some_and(is_retry_attempt_agent_id)
        || first_review_ms.is_some_and(|r| r < ev.created_at)
}

fn merged_interval_len(intervals: &[(i64, i64)], lo: i64, hi: i64) -> i64 {
    let mut clamped: Vec<(i64, i64)> = intervals
        .iter()
        .filter_map(|&(a, b)| {
            let start = a.max(lo);
            let end = b.min(hi);
            (end > start).then_some((start, end))
        })
        .collect();
    clamped.sort_unstable();
    let mut total = 0_i64;
    let mut cur: Option<(i64, i64)> = None;
    for (start, end) in clamped {
        match cur {
            None => cur = Some((start, end)),
            Some((cs, ce)) if start <= ce => cur = Some((cs, ce.max(end))),
            Some((cs, ce)) => {
                total = total.saturating_add(ce - cs);
                cur = Some((start, end));
            }
        }
    }
    if let Some((cs, ce)) = cur {
        total = total.saturating_add(ce - cs);
    }
    total
}

#[derive(Clone, Copy)]
struct DepEdgeEvent<'a> {
    ts_ms: i64,
    seq: u64,
    dst: &'a str,
    is_put: bool,
}

struct LifecycleIndex<'a> {
    events_by_task: BTreeMap<&'a str, Vec<&'a StoreEvent>>,
    dep_events_by_task: BTreeMap<&'a str, Vec<DepEdgeEvent<'a>>>,
    live_deps_by_task: BTreeMap<String, Vec<(String, i64)>>,
    done_ts_by_task: BTreeMap<&'a str, i64>,
    first_review_by_task: BTreeMap<&'a str, i64>,
    first_approve_review_by_task: BTreeMap<&'a str, i64>,
    effective_since_ms: i64,
    now_ms: i64,
}

fn resolve_done_ts(n: &Node, status: &str, evs: &[&StoreEvent], now_ms: i64) -> Option<i64> {
    let b = &n.body;
    if let Some(ts) =
        parse_pos_ts_ms(b.get("promoted_at_ms")).or_else(|| parse_pos_ts_ms(b.get("completed_at_ms")))
    {
        return (ts <= now_ms).then_some(ts);
    }
    let mut saw_non_terminal = false;
    let mut first_np_terminal = None;
    for ev in evs {
        let kind = ev.kind.as_str();
        let is_done_ev = kind == EVENT_TASK_PROMOTED
            || task_event_transition(ev).is_some_and(|(_, st)| is_terminal_status(&st))
            || (kind == StoreEventKind::NodeTagsAdded.as_str()
                && payload_str_list_any(&ev.payload, "delta", |t| {
                    t.strip_prefix(TAG_STATUS_PREFIX)
                        .is_some_and(is_terminal_status)
                }));
        if is_done_ev {
            return Some(ev.created_at);
        }
        if is_task_node_put(ev) {
            if let Some(st) = node_put_status(&ev.payload) {
                if is_terminal_status(&st) {
                    if saw_non_terminal {
                        return Some(ev.created_at);
                    }
                    first_np_terminal.get_or_insert(ev.created_at);
                } else {
                    saw_non_terminal = true;
                }
            }
        }
    }
    if !is_terminal_status(status) {
        return None;
    }
    parse_pos_ts_ms(b.get("submitted_at_ms"))
        .or_else(|| {
            [first_np_terminal, parse_pos_ts_ms(b.get("updated_at_ms"))]
                .into_iter()
                .flatten()
                .min()
        })
        .or(Some(n.updated_at))
        .filter(|&ts| ts <= now_ms)
}

fn compute_queue_wait_ms(
    tid: &str,
    created_ms: i64,
    dispatched_ms: i64,
    evs: &[&StoreEvent],
    idx: &LifecycleIndex<'_>,
) -> i64 {
    let mut held: Vec<(i64, i64)> = Vec::new();
    let mut status_held_since: Option<i64> = None;
    let mut parked_since: Option<i64> = None;
    let mut first_status_ts: Option<i64> = None;
    let mut first_parked_ts: Option<i64> = None;

    for ev in evs {
        if ev.created_at > dispatched_ms {
            break;
        }
        let no_prior_status = first_status_ts.is_none_or(|ts| ts == ev.created_at);
        let no_prior_parked = first_parked_ts.is_none_or(|ts| ts == ev.created_at);
        let kind = ev.kind.as_str();
        if kind == EVENT_TASK_CREATED {
            if let Some(st) = payload_status(&ev.payload, "status") {
                first_status_ts.get_or_insert(ev.created_at);
                if is_held_status(&st) {
                    status_held_since = Some(created_ms);
                }
            }
        } else if let Some((prev, st)) = task_event_transition(ev) {
            if no_prior_status && prev.as_deref().is_some_and(is_held_status) {
                status_held_since = Some(created_ms);
            }
            first_status_ts.get_or_insert(ev.created_at);
            if is_held_status(&st) {
                status_held_since.get_or_insert(ev.created_at);
            } else if let Some(start) = status_held_since.take() {
                held.push((start, ev.created_at));
            }
        } else if is_task_node_put(ev) {
            let is_v1 = ev.payload.get("version").and_then(Value::as_u64) == Some(1);
            let hold_start = if is_v1 { created_ms } else { ev.created_at };
            if let Some(st) = node_put_status(&ev.payload) {
                first_status_ts.get_or_insert(ev.created_at);
                if is_held_status(&st) {
                    status_held_since.get_or_insert(hold_start);
                } else if let Some(start) = status_held_since.take() {
                    held.push((start, ev.created_at));
                }
            }
            let is_parked = payload_str_list_any(&ev.payload, "tags", |t| t == TAG_PARKED);
            first_parked_ts.get_or_insert(ev.created_at);
            if is_parked {
                parked_since.get_or_insert(hold_start);
            } else if let Some(start) = parked_since.take() {
                held.push((start, ev.created_at));
            }
        } else if kind == StoreEventKind::NodeTagsAdded.as_str() {
            if let Some(delta) = ev.payload.get("delta").and_then(Value::as_array) {
                for tag in delta.iter().filter_map(Value::as_str) {
                    if tag == TAG_PARKED {
                        first_parked_ts.get_or_insert(ev.created_at);
                        parked_since.get_or_insert(ev.created_at);
                    } else if let Some(st) = tag.strip_prefix(TAG_STATUS_PREFIX) {
                        first_status_ts.get_or_insert(ev.created_at);
                        if is_held_status(st) {
                            status_held_since.get_or_insert(ev.created_at);
                        } else if let Some(start) = status_held_since.take() {
                            held.push((start, ev.created_at));
                        }
                    }
                }
            }
        } else if kind == StoreEventKind::NodeTagsRemoved.as_str() {
            if let Some(delta) = ev.payload.get("delta").and_then(Value::as_array) {
                for tag in delta.iter().filter_map(Value::as_str) {
                    if tag == TAG_PARKED {
                        if let Some(start) = parked_since.take() {
                            held.push((start, ev.created_at));
                        } else if no_prior_parked {
                            held.push((created_ms, ev.created_at));
                        }
                        first_parked_ts.get_or_insert(ev.created_at);
                    } else if tag
                        .strip_prefix(TAG_STATUS_PREFIX)
                        .is_some_and(is_held_status)
                    {
                        if let Some(start) = status_held_since.take() {
                            held.push((start, ev.created_at));
                        } else if no_prior_status {
                            held.push((created_ms, ev.created_at));
                        }
                        first_status_ts.get_or_insert(ev.created_at);
                    }
                }
            }
        }
    }

    let push_dep_hold = |held: &mut Vec<(i64, i64)>, put_ts: i64, unblock: Option<i64>| {
        if put_ts <= dispatched_ms {
            if let Some(end) = unblock {
                if end <= dispatched_ms && end > put_ts {
                    held.push((put_ts, end));
                }
            }
        }
    };

    let mut open_puts: BTreeMap<&str, i64> = BTreeMap::new();
    if let Some(dep_evs) = idx.dep_events_by_task.get(tid) {
        for de in dep_evs {
            if de.is_put {
                open_puts.entry(de.dst).or_insert(de.ts_ms);
            } else {
                let put_ts = open_puts.remove(de.dst).unwrap_or(created_ms);
                let dep_done = idx.done_ts_by_task.get(de.dst).copied();
                let unblock = dep_done.map_or(de.ts_ms, |dt| dt.min(de.ts_ms));
                push_dep_hold(&mut held, put_ts, Some(unblock));
            }
        }
    }
    for (dst, put_ts) in open_puts {
        push_dep_hold(&mut held, put_ts, idx.done_ts_by_task.get(dst).copied());
    }
    if let Some(live_deps) = idx.live_deps_by_task.get(tid) {
        for (dst, edge_created_at) in live_deps {
            push_dep_hold(
                &mut held,
                *edge_created_at,
                idx.done_ts_by_task.get(dst.as_str()).copied(),
            );
        }
    }

    let held_ms = merged_interval_len(&held, created_ms, dispatched_ms);
    (dispatched_ms - created_ms - held_ms).max(0)
}

#[derive(Clone, Copy)]
enum ApprovalSignal {
    Entered,
    Left,
}

fn approval_signal(ev: &StoreEvent) -> Option<ApprovalSignal> {
    let kind = ev.kind.as_str();
    if kind == EVENT_TASK_APPROVED {
        return Some(ApprovalSignal::Entered);
    }
    if kind == EVENT_TASK_PROMOTED || (kind == EVENT_TASK_DISPATCHED && is_worker_dispatch(ev)) {
        return Some(ApprovalSignal::Left);
    }
    if let Some(st) = task_event_transition(ev)
        .map(|(_, st)| st)
        .or_else(|| is_task_node_put(ev).then(|| node_put_status(&ev.payload)).flatten())
    {
        return Some(if st == "approved" {
            ApprovalSignal::Entered
        } else {
            ApprovalSignal::Left
        });
    }
    if kind == StoreEventKind::NodeTagsAdded.as_str() {
        let mut saw_other = false;
        for tag in ev
            .payload
            .get("delta")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if tag == TAG_STATUS_APPROVED {
                return Some(ApprovalSignal::Entered);
            }
            if tag.starts_with(TAG_STATUS_PREFIX) {
                saw_other = true;
            }
        }
        return saw_other.then_some(ApprovalSignal::Left);
    }
    if kind == StoreEventKind::NodeTagsRemoved.as_str()
        && payload_str_list_any(&ev.payload, "delta", |t| t == TAG_STATUS_APPROVED)
    {
        return Some(ApprovalSignal::Left);
    }
    None
}

fn compute_promote_dwell(
    approved_at_ms: i64,
    submitted_at_ms: Option<i64>,
    promoted_at_ms: Option<i64>,
    end_ms: i64,
    evs: &[&StoreEvent],
) -> PromoteDwell {
    let split_sub = submitted_at_ms
        .filter(|&sub| promoted_at_ms.is_some() && approved_at_ms <= sub && sub <= end_ms);
    let sub_cut = split_sub.unwrap_or(end_ms);

    let mut in_approved: Option<i64> = None;
    let mut pre_ms = 0_i64;
    let mut saw_approved = false;
    for ev in evs {
        if ev.created_at > sub_cut {
            break;
        }
        match approval_signal(ev) {
            Some(ApprovalSignal::Entered) => {
                saw_approved = true;
                in_approved.get_or_insert(ev.created_at);
            }
            Some(ApprovalSignal::Left) => {
                if let Some(start) = in_approved.take() {
                    pre_ms = pre_ms.saturating_add((ev.created_at - start).max(0));
                }
            }
            None => {}
        }
    }
    if let Some(start) = in_approved {
        pre_ms = pre_ms.saturating_add((sub_cut - start).max(0));
    }
    if !saw_approved {
        pre_ms = sub_cut - approved_at_ms;
    }
    let post_ms = end_ms - sub_cut;
    PromoteDwell {
        end_ms,
        total_ms: pre_ms.saturating_add(post_ms),
        split_ms: split_sub.map(|_| (pre_ms, post_ms)),
    }
}

pub(super) fn load_task_lifecycles(
    store: &Store,
    scan: &EventScan,
    reviews: &[ReviewEntry],
    now_ms: i64,
) -> Result<Vec<TaskLifecycle>, String> {
    let nodes: Vec<Node> = store
        .node_query(NodeQuery {
            tags: vec!["task".into()],
            limit: Some(2_000),
            ..Default::default()
        })?
        .into_iter()
        .filter(|n| !n.deleted)
        .collect();
    let task_ids: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();

    let mut events_by_task: BTreeMap<&str, Vec<&StoreEvent>> = BTreeMap::new();
    let mut dep_events_by_task: BTreeMap<&str, Vec<DepEdgeEvent<'_>>> = BTreeMap::new();
    for ev in &scan.events {
        let kind = ev.kind.as_str();
        if kind == StoreEventKind::EdgePut.as_str() || kind == StoreEventKind::EdgeDeleted.as_str()
        {
            if ev.payload.get("kind").and_then(Value::as_str) != Some(EDGE_DEPENDS_ON) {
                continue;
            }
            let (Some(src), Some(dst)) = (
                ev.payload.get("src").and_then(Value::as_str).map(strip_node_prefix),
                ev.payload.get("dst").and_then(Value::as_str).map(strip_node_prefix),
            ) else {
                continue;
            };
            if let Some(&src_key) = task_ids.get(src) {
                dep_events_by_task.entry(src_key).or_default().push(DepEdgeEvent {
                    ts_ms: ev.created_at,
                    seq: ev.seq,
                    dst,
                    is_put: kind == StoreEventKind::EdgePut.as_str(),
                });
            }
            continue;
        }
        if !is_lifecycle_event(ev) {
            continue;
        }
        if let Some(&tid) = event_task_id(ev).and_then(|id| task_ids.get(id)) {
            events_by_task.entry(tid).or_default().push(ev);
        }
    }
    for evs in events_by_task.values_mut() {
        evs.sort_by_key(|ev| (ev.created_at, ev.seq));
    }
    for dep_evs in dep_events_by_task.values_mut() {
        dep_evs.sort_by_key(|de| (de.ts_ms, de.seq));
    }

    let mut live_deps_by_task: BTreeMap<String, Vec<(String, i64)>> = BTreeMap::new();
    for edge in store.edge_list_kind(None, None, Some(EDGE_DEPENDS_ON))? {
        if task_ids.contains(edge.src.as_str()) {
            live_deps_by_task
                .entry(edge.src)
                .or_default()
                .push((strip_node_prefix(&edge.dst).to_string(), edge.created_at));
        }
    }

    let statuses: Vec<String> = nodes
        .iter()
        .map(|n| task_status(n).unwrap_or_else(|| "todo".into()))
        .collect();
    let mut done_ts_by_task: BTreeMap<&str, i64> = BTreeMap::new();
    for (n, status) in nodes.iter().zip(&statuses) {
        let evs = events_by_task.get(n.id.as_str()).map_or(&[][..], Vec::as_slice);
        if let Some(done_ts) = resolve_done_ts(n, status, evs, now_ms) {
            done_ts_by_task.insert(n.id.as_str(), done_ts);
        }
    }

    let mut first_review_by_task: BTreeMap<&str, i64> = BTreeMap::new();
    let mut first_approve_review_by_task: BTreeMap<&str, i64> = BTreeMap::new();
    for r in reviews {
        if r.created_ms > now_ms {
            continue;
        }
        first_review_by_task
            .entry(r.task_id.as_str())
            .and_modify(|cur| *cur = (*cur).min(r.created_ms))
            .or_insert(r.created_ms);
        if r.verdict == "approve" {
            first_approve_review_by_task
                .entry(r.task_id.as_str())
                .and_modify(|cur| *cur = (*cur).min(r.created_ms))
                .or_insert(r.created_ms);
        }
    }

    let idx = LifecycleIndex {
        events_by_task,
        dep_events_by_task,
        live_deps_by_task,
        done_ts_by_task,
        first_review_by_task,
        first_approve_review_by_task,
        effective_since_ms: scan.effective_since_ms,
        now_ms,
    };

    Ok(nodes
        .iter()
        .zip(statuses)
        .map(|(n, status)| parse_task_node(n, status, &idx))
        .collect())
}

fn parse_task_node(n: &Node, status: String, idx: &LifecycleIndex<'_>) -> TaskLifecycle {
    let b = &n.body;
    let tid = n.id.as_str();
    let evs = idx.events_by_task.get(tid).map_or(&[][..], Vec::as_slice);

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

    let first_created_ev = evs
        .iter()
        .find(|ev| ev.kind == EVENT_TASK_CREATED)
        .map(|ev| ev.created_at);
    let created_ms = extract_task_created_ms(b).or(first_created_ev);
    let created_before_lookback = created_ms.is_some_and(|c| c < idx.effective_since_ms);

    let first_review_ms = idx.first_review_by_task.get(tid).copied();
    let (dispatched_at_ms, dispatched_ev_seq) =
        if let Some(ts) = parse_pos_ts_ms(b.get("dispatched_at_ms")) {
            (Some(ts), None)
        } else {
            evs.iter()
                .copied()
                .find(|ev| ev.kind == EVENT_TASK_DISPATCHED && is_worker_dispatch(ev))
                .filter(|ev| {
                    !(created_before_lookback && is_retry_dispatch_event(ev, first_review_ms))
                })
                .map_or((None, None), |ev| (Some(ev.created_at), Some(ev.seq)))
        };

    let queue_wait_ms = match (created_ms, dispatched_at_ms) {
        (Some(c), Some(d)) if d >= c => Some(compute_queue_wait_ms(tid, c, d, evs, idx)),
        _ => None,
    };

    let body_approved = parse_pos_ts_ms(b.get("approved_at_ms"));
    let approved_at_ms = body_approved.or_else(|| {
        evs.iter()
            .find(|ev| ev.kind == EVENT_TASK_APPROVED)
            .map(|ev| ev.created_at)
    });
    let has_pre_lookback_approval = created_before_lookback
        && body_approved.is_none()
        && idx
            .first_approve_review_by_task
            .get(tid)
            .is_some_and(|&r| r < idx.effective_since_ms);

    let first_in_review_ev = evs
        .iter()
        .filter(|ev| match dispatched_at_ms {
            Some(d) => {
                ev.created_at > d
                    || (ev.created_at == d && dispatched_ev_seq.is_none_or(|seq| ev.seq > seq))
            }
            None => true,
        })
        .find(|ev| {
            task_event_transition(ev).is_some_and(|(_, st)| st == "in_review")
                || (is_task_node_put(ev)
                    && node_put_status(&ev.payload).as_deref() == Some("in_review"))
                || (ev.kind == StoreEventKind::NodeTagsAdded.as_str()
                    && (payload_str_list_any(&ev.payload, "delta", |t| t == TAG_STATUS_IN_REVIEW)
                        || payload_str_list_any(&ev.payload, "tags", |t| {
                            t == TAG_STATUS_IN_REVIEW
                        })))
        })
        .map(|ev| ev.created_at);
    let first_in_review_at_ms = [first_in_review_ev, first_review_ms].into_iter().flatten().min();

    let submitted_at_ms = parse_pos_ts_ms(b.get("submitted_at_ms"));
    let promoted_at_ms = parse_pos_ts_ms(b.get("promoted_at_ms")).or_else(|| {
        evs.iter()
            .find(|ev| ev.kind == EVENT_TASK_PROMOTED)
            .map(|ev| ev.created_at)
    });
    let updated_ms = [
        parse_pos_ts_ms(b.get("updated_at_ms")),
        submitted_at_ms.filter(|&ts| ts <= idx.now_ms),
        promoted_at_ms.filter(|&ts| ts <= idx.now_ms),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(n.updated_at);

    let promote_end = promoted_at_ms
        .or_else(|| (status == "done").then_some(submitted_at_ms).flatten());
    let promote_dwell = match (approved_at_ms, promote_end) {
        (Some(app), Some(end)) if end >= app && end <= idx.now_ms => Some(compute_promote_dwell(
            app,
            submitted_at_ms,
            promoted_at_ms,
            end,
            evs,
        )),
        _ => None,
    };

    TaskLifecycle {
        id: n.id.clone(),
        title: b.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        status,
        exempt_resolution: extract_exempt_resolution(&n.tags, b),
        tags: n.tags.clone(),
        created_ms,
        updated_ms,
        submitted_cl: extract_submitted_token(b),
        submitted_at_ms,
        dispatched_model: b
            .get("dispatched_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        dispatched_workers: workers,
        dispatched_at_ms,
        queue_wait_ms,
        approved_at_ms,
        has_pre_lookback_approval,
        promoted_at_ms,
        first_in_review_at_ms,
        promote_dwell,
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
        let created_ms = parse_pos_ts_ms(n.body.get("created_ms")).unwrap_or(n.updated_at);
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
) -> BTreeMap<String, BucketHeadroom> {
    let mut out: BTreeMap<String, BucketHeadroom> = BTreeMap::new();
    for p in profiles {
        let e = out.entry(p.bucket_key.clone()).or_default();
        if e.provider.is_empty() {
            e.provider = if !p.provider.is_empty() {
                p.provider.clone()
            } else {
                p.bucket_key.split(':').next().unwrap_or_default().to_string()
            };
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{Caller, MemoryBackend, StoreBackend};
    use serde_json::json;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    #[test]
    fn lookback_budget_never_starves_current_window_and_stays_contiguous() {
        let cur_start = 1_800_000_000_000_i64;
        let now = cur_start + 3_600_000;
        let clock = Arc::new(AtomicI64::new(cur_start - 200_000));
        let reader = Arc::clone(&clock);
        let backend: Arc<dyn StoreBackend> = Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || reader.load(Ordering::SeqCst))),
        );
        let store = Store::from_backend_unhooked(backend);
        let caller = Caller::human("alice").unwrap();

        // 200 lookback events (seq 1..=200), each 1s apart before cur_start.
        for i in 1..=200_i64 {
            clock.store(cur_start - (201 - i) * 1_000, Ordering::SeqCst);
            store
                .emit_event(
                    &caller,
                    EVENT_TASK_DISPATCHED,
                    &format!("node:task-lb-{i}"),
                    Some(json!({ "task_id": format!("task-lb-{i}") })),
                )
                .unwrap();
        }
        // 10 current-window events (seq 201..=210).
        for i in 1..=10_i64 {
            clock.store(cur_start + i * 1_000, Ordering::SeqCst);
            store
                .emit_event(
                    &caller,
                    EVENT_TASK_APPROVED,
                    &format!("task-cur-{i}"),
                    Some(json!({ "task_id": format!("task-cur-{i}") })),
                )
                .unwrap();
        }

        // Budget of 90 covers the 64-event seek backoff + 10 current-window events (74)
        // plus the 16 most recent preceding lookback events (seq 121..=210, zero gap).
        let scan = query_events_with_lookback_bounded(&store, cur_start, now, 90).unwrap();
        let seqs: Vec<u64> = scan.events.iter().map(|e| e.seq).collect();
        let expected: Vec<u64> = (121..=210).collect();
        assert_eq!(seqs, expected);
        assert_eq!(scan.effective_since_ms, cur_start - (201 - 121) * 1_000);

        // Tight budget leaving 0 for lookback still returns all 10 current-window events
        // and reports effective_since_ms == cur_start.
        let tight = query_events_with_lookback_bounded(&store, cur_start, now, 74).unwrap();
        assert_eq!(tight.events.last().map(|e| e.seq), Some(210));
        assert_eq!(tight.effective_since_ms, cur_start);
    }

    #[test]
    fn parse_pos_ts_ms_accepts_only_positive_exact_integers() {
        assert_eq!(parse_pos_ts_ms(Some(&json!(1_797_989_263_418_i64))), Some(1_797_989_263_418));
        assert_eq!(parse_pos_ts_ms(Some(&json!(1_797_989_263_418.0_f64))), Some(1_797_989_263_418));
        assert_eq!(parse_pos_ts_ms(Some(&json!((1_i64 << 53) as f64))), Some(1_i64 << 53));
        assert_eq!(parse_pos_ts_ms(Some(&json!(((1_i64 << 53) + 2) as f64))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!(10.5_f64))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!(0))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!(-1))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!(0.0_f64))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!("123"))), None);
        assert_eq!(parse_pos_ts_ms(Some(&json!(true))), None);
        assert_eq!(parse_pos_ts_ms(None), None);
    }
}
