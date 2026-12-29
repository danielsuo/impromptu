//! Read-only Store query & normalization helpers for `efficiency`.

use super::{
    is_retry_attempt_agent_id, nonneg_i64, sum_opt_u64, BucketHeadroom, PromoteDwell, ReviewEntry,
    TaskLifecycle, UsageSample, COLD_CACHE_HIT_MAX,
};
use crate::landing_gate::{
    extract_exempt_resolution, extract_submitted_token, extract_task_created_ms, has_tag,
    parse_pos_ts_ms,
};
use crate::promote_train::{task_status, EVENT_TASK_PROMOTED};
use impromptu_core::state::{
    ColSpec, ColType, EventFilter, EventQuery, Filter, IndexSpec, Node, NodeQuery, OrderBy,
    RowData, SqlVal, StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind, StoreRead, StoreReadResult, TableQuery,
    TableSpec, MAX_EVENT_QUERY_TARGETS,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const QUOTA_SNAPSHOT_LIMIT: usize = 500;
const USAGE_PAGE_LIMIT: usize = 2_000;
const ROLLUP_MAX_ROWS_PER_WINDOW: usize = 20_000;
const RAW_SEQ_STRATA: usize = 8;
const RAW_SEQ_PER_STRATUM: usize = 2_000;
const RAW_SEQ_MAX_ROWS: usize = RAW_SEQ_STRATA * RAW_SEQ_PER_STRATUM;
const RAW_FALLBACK_MAX_ROWS_PER_WINDOW: usize = 16_000;
const COLD_TTFT_PAGE_LIMIT: usize = 500;
const COLD_TTFT_LOW_CACHE_READ: i64 = 20_000;
const COLD_TTFT_HIGH_CACHE_READ: i64 = 100_000;
// For `cache_read > 20_000`, `cache_read / (cache_read + uncached) < 0.10` requires `uncached > 180_000`.
const COLD_TTFT_MIN_UNCACHED_FOR_HIGH: i64 = 180_000;
const MISSING_CACHE_PROBE_LIMIT: usize = 500;
const EVENT_PAGE_LIMIT: usize = 2_000;
const EVENT_MAX_MATCHED: usize = 50_000;
const TASK_NODE_LIMIT: usize = 2_000;
const EVENT_BINARY_SEEK_BACKOFF: u64 = 64;
const LIFECYCLE_LOOKBACK_MS: i64 = 7 * 24 * 3_600_000;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const ROLLUP_1M_RETENTION_MS: i64 = 14 * 24 * HOUR_MS;
const ROLLUP_BACKFILL_CURSOR_KEY: &str = "__system:usage_rollup_backfill_v1";
const ROLLUP_BACKFILL_COMPLETE_PATH: &str = "complete";

const EDGE_DEPENDS_ON: &str = "depends_on";
const EDGE_SUBTASK_OF: &str = "subtask_of";
const MAX_TASK_DEPTH: usize = 8;
const TAG_TASK: &str = "task";
const TAG_AGENT: &str = "agent";
const TAG_ACTOR: &str = "actor";
const TAG_PARKED: &str = "parked";
const TAG_REQUIRES_PROMOTED: &str = "requires:promoted";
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

/// Lean `payload`-free projection for current-window session-adjacency and TTFT metrics.
fn usage_events_seq_spec() -> TableSpec {
    TableSpec {
        name: "usage_events".into(),
        primary_key: "event_id".into(),
        columns: vec![
            ColSpec::new("event_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::new("agent_id", ColType::Text),
            ColSpec::nullable("session_id", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("model", ColType::Text),
            ColSpec::nullable("input_uncached", ColType::Int),
            ColSpec::nullable("cache_read", ColType::Int),
            ColSpec::nullable("cache_write_total", ColType::Int),
            ColSpec::nullable("input_tool_use", ColType::Int),
            ColSpec::nullable("ttft_ms", ColType::Int),
        ],
        indexes: vec![IndexSpec {
            name: "idx_usage_events_ts".into(),
            columns: vec!["ts_ms".into(), "event_id".into()],
            unique: false,
        }],
        versioned: false,
    }
}

/// Minimal projection for probing non-cache-capable `(provider, model)` pairs.
fn usage_events_cache_probe_spec() -> TableSpec {
    TableSpec {
        name: "usage_events".into(),
        primary_key: "event_id".into(),
        columns: vec![
            ColSpec::new("event_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("model", ColType::Text),
            ColSpec::nullable("input_uncached", ColType::Int),
            ColSpec::nullable("cache_read", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: false,
    }
}

/// Scalar-only projection of `usage_rollup_1h` / `usage_rollup_1m` (omits `*_hist` blobs).
fn usage_rollup_spec(name: &str) -> TableSpec {
    TableSpec {
        name: name.into(),
        primary_key: "row_key".into(),
        columns: vec![
            ColSpec::new("row_key", ColType::Text),
            ColSpec::new("bucket_ts_ms", ColType::Int),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("model", ColType::Text),
            ColSpec::new("agent_id", ColType::Text),
            ColSpec::nullable("role", ColType::Text),
            ColSpec::new("http_attempts", ColType::Int),
            ColSpec::new("completed_turns", ColType::Int),
            ColSpec::new("errors_429", ColType::Int),
            ColSpec::new("requests_429_tracked", ColType::Int),
            ColSpec::new("input_uncached", ColType::Int),
            ColSpec::new("cache_read", ColType::Int),
            ColSpec::new("cache_write_5m", ColType::Int),
            ColSpec::new("cache_write_1h", ColType::Int),
            ColSpec::new("cache_write_other", ColType::Int),
            ColSpec::new("input_tool_use", ColType::Int),
            ColSpec::new("output_visible", ColType::Int),
            ColSpec::new("output_thought", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: false,
    }
}

fn usage_source_cursors_spec() -> TableSpec {
    TableSpec {
        name: "usage_source_cursors".into(),
        primary_key: "key".into(),
        columns: vec![
            ColSpec::new("key", ColType::Text),
            ColSpec::new("path", ColType::Text),
        ],
        indexes: Vec::new(),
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

fn try_query_rows_opt(
    store: &dyn StoreBackend,
    spec: &TableSpec,
    query: TableQuery,
) -> Result<Option<Vec<RowData>>, String> {
    let req = StoreRead::TableQuery {
        table: spec.name.clone(),
        query,
    };
    match store.try_read_table_spec(spec, req)? {
        Some(StoreReadResult::TableRows(rows)) => Ok(Some(rows)),
        Some(_) => Err(format!("unexpected result querying '{}'", spec.name)),
        None => Ok(None),
    }
}

fn try_query_rows(
    store: &dyn StoreBackend,
    spec: &TableSpec,
    query: TableQuery,
) -> Result<Vec<RowData>, String> {
    Ok(try_query_rows_opt(store, spec, query)?.unwrap_or_default())
}

fn try_get_row(store: &dyn StoreBackend, spec: &TableSpec, pk: &str) -> Result<Option<RowData>, String> {
    let req = StoreRead::TableGet {
        table: spec.name.clone(),
        pk: SqlVal::Text(pk.to_string()),
    };
    match store.try_read_table_spec(spec, req)? {
        Some(StoreReadResult::TableRow(row)) => Ok(row),
        Some(_) => Err(format!("unexpected result reading '{}'", spec.name)),
        None => Ok(None),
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
            call_count: 1,
            stratum: 0,
        }
    }

    fn from_seq_row(r: &RowData, stratum: usize) -> Self {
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
            session_key,
            bucket_key: col_text(r, "bucket_key"),
            model: col_text(r, "model"),
            ttft_ms: col_opt_i64(r, "ttft_ms").and_then(nonneg_i64),
            input_uncached: col_opt_i64(r, "input_uncached").and_then(nonneg_i64),
            cache_read: col_opt_i64(r, "cache_read").and_then(nonneg_i64),
            cache_write: col_opt_i64(r, "cache_write_total").and_then(nonneg_i64),
            input_tool_use: col_opt_i64(r, "input_tool_use").and_then(nonneg_i64),
            call_count: 1,
            stratum,
            ..Default::default()
        }
    }

    fn from_rollup_row(r: &RowData) -> Self {
        let u = |k: &str| nonneg_i64(col_i64(r, k)).unwrap_or(0);
        let (http_attempts, completed_turns) = (u("http_attempts"), u("completed_turns"));
        let cw = u("cache_write_5m")
            .saturating_add(u("cache_write_1h"))
            .saturating_add(u("cache_write_other"));
        let role = col_opt_text(r, "role")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            event_id: col_text(r, "row_key"),
            ts_ms: col_i64(r, "bucket_ts_ms"),
            agent_id: col_text(r, "agent_id"),
            role,
            provider: col_text(r, "provider"),
            bucket_key: col_text(r, "bucket_key"),
            model: col_text(r, "model"),
            http_attempts,
            completed_turns,
            errors_429: u("errors_429"),
            requests_429_tracked: u("requests_429_tracked"),
            input_uncached: Some(u("input_uncached")),
            cache_read: Some(u("cache_read")),
            cache_write: Some(cw),
            input_tool_use: Some(u("input_tool_use")),
            output_visible: Some(u("output_visible")),
            output_thought: Some(u("output_thought")),
            call_count: usize::try_from(http_attempts.max(completed_turns)).unwrap_or(usize::MAX),
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(super) struct UsageAuditData {
    /// Aggregate-weighted samples covering `[cur_start_ms, now_ms]`.
    pub(super) cur_agg_samples: Vec<UsageSample>,
    /// Aggregate-weighted samples covering `[prior_start_ms, cur_start_ms)`.
    pub(super) prior_agg_samples: Vec<UsageSample>,
    /// Per-event samples in `[cur_start_ms, now_ms]` sorted by `(stratum, ts_ms, event_id)`
    /// for session-adjacency metrics and TTFT.
    pub(super) cur_seq_samples: Vec<UsageSample>,
    /// Extra cold-miss TTFT samples (`frac < COLD_CACHE_HIT_MAX`) fetched when `cur_seq_samples`
    /// is stratified-sampled, deduplicated against `cur_seq_samples`.
    pub(super) extra_cold_ttft: Vec<UsageSample>,
}

struct TsPageOpts<'a> {
    ts_col: &'a str,
    pk_col: &'a str,
    since_ms: i64,
    until_ms: i64,
    max_rows: usize,
    descending: bool,
}

/// Keyset-pages `[since_ms, until_ms]` on `(ts_col, pk_col)` with an exact primary-key tie-break
/// drain when a full page shares one timestamp. Returns `Ok(None)` when the table does not exist.
fn query_ts_paged_opt(
    store: &dyn StoreBackend,
    spec: &TableSpec,
    opts: TsPageOpts<'_>,
) -> Result<Option<Vec<RowData>>, String> {
    if opts.since_ms > opts.until_ms || opts.max_rows == 0 {
        return Ok(Some(Vec::new()));
    }
    let (mut out, mut seen, mut saw_table) = (Vec::new(), BTreeSet::new(), false);
    let mut cursor_ts = if opts.descending { opts.until_ms } else { opts.since_ms };
    let ord = |col: &str| if opts.descending { OrderBy::desc(col) } else { OrderBy::asc(col) };
    let push_page = |page: Vec<RowData>, out: &mut Vec<RowData>, seen: &mut BTreeSet<String>| {
        for row in page {
            if seen.insert(col_text(&row, opts.pk_col)) {
                out.push(row);
                if out.len() >= opts.max_rows {
                    break;
                }
            }
        }
    };
    while out.len() < opts.max_rows {
        let page_lim = (opts.max_rows - out.len()).clamp(64, USAGE_PAGE_LIMIT);
        let (lo, hi) = if opts.descending {
            (opts.since_ms, cursor_ts)
        } else {
            (cursor_ts, opts.until_ms)
        };
        let q = TableQuery::new()
            .filter(Filter::gte(opts.ts_col, lo))
            .filter(Filter::lte(opts.ts_col, hi))
            .order_by(ord(opts.ts_col))
            .order_by(ord(opts.pk_col))
            .limit(page_lim);
        let Some(page) = try_query_rows_opt(store, spec, q)? else {
            return Ok(saw_table.then_some(out));
        };
        saw_table = true;
        let n = page.len();
        let last_key = page.last().map(|r| (col_i64(r, opts.ts_col), col_text(r, opts.pk_col)));
        push_page(page, &mut out, &mut seen);
        if n < page_lim || out.len() >= opts.max_rows {
            break;
        }
        let Some((next_ts, mut last_pk)) = last_key else { break };
        let stalled = if opts.descending { next_ts >= cursor_ts } else { next_ts <= cursor_ts };
        if !stalled {
            cursor_ts = next_ts;
            continue;
        }
        // Drain remaining rows sharing `cursor_ts` strictly past `last_pk`.
        while out.len() < opts.max_rows {
            let tie_lim = (opts.max_rows - out.len()).clamp(64, USAGE_PAGE_LIMIT);
            let pk_filter = if opts.descending {
                Filter::lt(opts.pk_col, last_pk.clone())
            } else {
                Filter::gt(opts.pk_col, last_pk.clone())
            };
            let tie_q = TableQuery::new()
                .filter(Filter::eq(opts.ts_col, cursor_ts))
                .filter(pk_filter)
                .order_by(ord(opts.pk_col))
                .limit(tie_lim);
            let tie_page = try_query_rows(store, spec, tie_q)?;
            let tie_n = tie_page.len();
            let next_pk = tie_page.last().map(|r| col_text(r, opts.pk_col));
            push_page(tie_page, &mut out, &mut seen);
            let Some(pk) = next_pk.filter(|pk| tie_n >= tie_lim && *pk != last_pk) else { break };
            last_pk = pk;
        }
        cursor_ts = match opts.descending {
            true if cursor_ts > opts.since_ms => cursor_ts - 1,
            false if cursor_ts < opts.until_ms => cursor_ts + 1,
            _ => break,
        };
    }
    Ok(Some(out))
}

fn floor_bucket(ts: i64, step: i64) -> i64 {
    ts.div_euclid(step).saturating_mul(step)
}

fn ceil_bucket(ts: i64, step: i64) -> i64 {
    if ts.rem_euclid(step) == 0 {
        ts
    } else {
        floor_bucket(ts, step).saturating_add(step)
    }
}

fn rollups_backfill_complete(tel_store: &dyn StoreBackend) -> Result<bool, String> {
    let Some(row) = try_get_row(
        tel_store,
        &usage_source_cursors_spec(),
        ROLLUP_BACKFILL_CURSOR_KEY,
    )?
    else {
        return Ok(false);
    };
    Ok(col_text(&row, "path") == ROLLUP_BACKFILL_COMPLETE_PATH)
}

fn query_raw_usage_bounded(
    tel_store: &dyn StoreBackend,
    since_ms: i64,
    until_ms: i64,
    max_rows: usize,
) -> Result<Vec<UsageSample>, String> {
    let rows = query_ts_paged_opt(
        tel_store,
        &usage_events_spec(),
        TsPageOpts {
            ts_col: "ts_ms",
            pk_col: "event_id",
            since_ms,
            until_ms,
            max_rows,
            descending: true,
        },
    )?
    .unwrap_or_default();
    let mut out: Vec<UsageSample> = rows.iter().map(UsageSample::from_row).collect();
    out.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.event_id.cmp(&b.event_id)));
    Ok(out)
}

fn append_rollup_slice(
    tel_store: &dyn StoreBackend,
    spec: &TableSpec,
    since_ms: i64,
    until_ms: i64,
    out: &mut Vec<UsageSample>,
) -> Result<bool, String> {
    if since_ms > until_ms || out.len() >= ROLLUP_MAX_ROWS_PER_WINDOW {
        return Ok(true);
    }
    let rem = ROLLUP_MAX_ROWS_PER_WINDOW - out.len();
    let Some(rows) = query_ts_paged_opt(
        tel_store,
        spec,
        TsPageOpts {
            ts_col: "bucket_ts_ms",
            pk_col: "row_key",
            since_ms,
            until_ms,
            max_rows: rem,
            descending: false,
        },
    )?
    else {
        return Ok(false);
    };
    out.extend(rows.iter().map(UsageSample::from_rollup_row));
    Ok(true)
}

/// Loads exact non-overlapping aggregate samples for inclusive `[since_ms, until_ms]` using
/// interior `usage_rollup_1h`, boundary `usage_rollup_1m`, and raw `usage_events` only for the
/// `<= 2` partial boundary minutes (or `1m` slices older than 14d retention).
/// Returns `Ok(None)` if a required rollup table is missing, or `(samples, saw_rollup_row)`.
fn query_rollup_window(
    tel_store: &dyn StoreBackend,
    since_ms: i64,
    until_ms: i64,
    now_ms: i64,
) -> Result<Option<(Vec<UsageSample>, bool)>, String> {
    if since_ms > until_ms {
        return Ok(Some((Vec::new(), false)));
    }
    let end = until_ms.saturating_add(1);
    let m_lo = ceil_bucket(since_ms, MINUTE_MS);
    let m_hi = floor_bucket(end, MINUTE_MS);
    if m_lo >= m_hi {
        let rows =
            query_raw_usage_bounded(tel_store, since_ms, until_ms, ROLLUP_MAX_ROWS_PER_WINDOW)?;
        return Ok(Some((rows, false)));
    }
    let spec_1h = usage_rollup_spec("usage_rollup_1h");
    let spec_1m = usage_rollup_spec("usage_rollup_1m");
    let m1_floor = now_ms.saturating_sub(ROLLUP_1M_RETENTION_MS);
    let mut out = Vec::new();
    let mut saw_rollup = false;
    let append_raw = |lo: i64, hi: i64, out: &mut Vec<UsageSample>| -> Result<(), String> {
        if lo <= hi && out.len() < ROLLUP_MAX_ROWS_PER_WINDOW {
            let rem = ROLLUP_MAX_ROWS_PER_WINDOW - out.len();
            out.extend(query_raw_usage_bounded(tel_store, lo, hi, rem)?);
        }
        Ok(())
    };
    let append_minutes = |lo: i64,
                          hi_excl: i64,
                          out: &mut Vec<UsageSample>,
                          saw: &mut bool|
     -> Result<bool, String> {
        if lo >= hi_excl {
            return Ok(true);
        }
        if lo < m1_floor {
            append_raw(lo, hi_excl - 1, out)?;
            return Ok(true);
        }
        let before = out.len();
        let ok = append_rollup_slice(tel_store, &spec_1m, lo, hi_excl - 1, out)?;
        *saw |= out.len() > before;
        Ok(ok)
    };

    if since_ms < m_lo {
        append_raw(since_ms, m_lo - 1, &mut out)?;
    }
    let h_lo = ceil_bucket(m_lo, HOUR_MS);
    let h_hi = floor_bucket(m_hi, HOUR_MS);
    if h_lo < h_hi {
        if !append_minutes(m_lo, h_lo, &mut out, &mut saw_rollup)? {
            return Ok(None);
        }
        let before = out.len();
        if !append_rollup_slice(tel_store, &spec_1h, h_lo, h_hi - 1, &mut out)? {
            return Ok(None);
        }
        saw_rollup |= out.len() > before;
        if !append_minutes(h_hi, m_hi, &mut out, &mut saw_rollup)? {
            return Ok(None);
        }
    } else if !append_minutes(m_lo, m_hi, &mut out, &mut saw_rollup)? {
        return Ok(None);
    }
    if m_hi < end {
        append_raw(m_hi, until_ms, &mut out)?;
    }
    Ok(Some((out, saw_rollup)))
}

/// Rollup tables store `cache_read` as `INTEGER NOT NULL` (`0` when absent). For any
/// `(provider, model)` with strictly zero `cache_read` across all rollup rows and positive
/// uncached input, probe `usage_events` once so genuinely missing `cache_read` telemetry stays
/// `None` instead of deflating KV-cache hit rate to `0%`.
fn clear_missing_cache_read_on_rollups(
    tel_store: &dyn StoreBackend,
    since_ms: i64,
    until_ms: i64,
    prior: &mut [UsageSample],
    cur: &mut [UsageSample],
) -> Result<(), String> {
    let mut has_cache_read: BTreeSet<(String, String)> = BTreeSet::new();
    let mut zero_cache_models: BTreeSet<(String, String)> = BTreeSet::new();
    for s in prior.iter().chain(cur.iter()) {
        let key = (s.provider.clone(), s.model.clone());
        if s.cache_read.is_some_and(|cr| cr > 0) {
            has_cache_read.insert(key);
        } else if s.cache_read == Some(0) && s.uncached_tokens().is_some_and(|u| u > 0) {
            zero_cache_models.insert(key);
        }
    }
    let suspect_models: BTreeSet<String> = zero_cache_models
        .difference(&has_cache_read)
        .map(|(_, m)| m.clone())
        .collect();
    if suspect_models.is_empty() {
        return Ok(());
    }
    let q = TableQuery::new()
        .filter(Filter::gte("ts_ms", since_ms))
        .filter(Filter::lte("ts_ms", until_ms))
        .filter(Filter::is_null("cache_read"))
        .filter(Filter::gt("input_uncached", 0_i64))
        .filter(Filter::is_in("model", suspect_models))
        .order_by(OrderBy::desc("ts_ms"))
        .order_by(OrderBy::desc("event_id"))
        .limit(MISSING_CACHE_PROBE_LIMIT);
    let rows = try_query_rows(tel_store, &usage_events_cache_probe_spec(), q)?;
    if rows.is_empty() {
        return Ok(());
    }
    let missing: BTreeSet<(String, String)> = rows
        .iter()
        .map(|r| (col_text(r, "provider"), col_text(r, "model")))
        .filter(|k| !has_cache_read.contains(k))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    for s in prior.iter_mut().chain(cur.iter_mut()) {
        if s.cache_read == Some(0) && missing.contains(&(s.provider.clone(), s.model.clone())) {
            s.cache_read = None;
        }
    }
    Ok(())
}

fn query_cold_ttft_supplement(
    tel_store: &dyn StoreBackend,
    since_ms: i64,
    until_ms: i64,
    seq_ids: &BTreeSet<String>,
) -> Result<Vec<UsageSample>, String> {
    let spec = usage_events_seq_spec();
    let queries = [
        TableQuery::new()
            .filter(Filter::gte("ts_ms", since_ms))
            .filter(Filter::lte("ts_ms", until_ms))
            .filter(Filter::is_not_null("ttft_ms"))
            .filter(Filter::lte("cache_read", COLD_TTFT_LOW_CACHE_READ))
            .order_by(OrderBy::desc("ts_ms"))
            .order_by(OrderBy::desc("event_id"))
            .limit(COLD_TTFT_PAGE_LIMIT),
        TableQuery::new()
            .filter(Filter::gte("ts_ms", since_ms))
            .filter(Filter::lte("ts_ms", until_ms))
            .filter(Filter::is_not_null("ttft_ms"))
            .filter(Filter::gt("cache_read", COLD_TTFT_LOW_CACHE_READ))
            .filter(Filter::lte("cache_read", COLD_TTFT_HIGH_CACHE_READ))
            .filter(Filter::gte("input_uncached", COLD_TTFT_MIN_UNCACHED_FOR_HIGH))
            .order_by(OrderBy::desc("ts_ms"))
            .order_by(OrderBy::desc("event_id"))
            .limit(COLD_TTFT_PAGE_LIMIT),
    ];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for q in queries {
        for row in try_query_rows(tel_store, &spec, q)? {
            let s = UsageSample::from_seq_row(&row, 0);
            if s.ttft_ms.is_none() || seq_ids.contains(&s.event_id) {
                continue;
            }
            let Some((cr, _unc, tot)) = s.cache_capable_split() else {
                continue;
            };
            if (cr as f64 / tot as f64) < COLD_CACHE_HIT_MAX && seen.insert(s.event_id.clone()) {
                out.push(s);
            }
        }
    }
    Ok(out)
}

fn query_usage_seq_samples(
    tel_store: &dyn StoreBackend,
    cur_start_ms: i64,
    now_ms: i64,
    expected_calls: usize,
) -> Result<(Vec<UsageSample>, Vec<UsageSample>), String> {
    if cur_start_ms > now_ms {
        return Ok((Vec::new(), Vec::new()));
    }
    let spec = usage_events_seq_spec();
    if expected_calls <= RAW_SEQ_MAX_ROWS {
        let rows = query_ts_paged_opt(
            tel_store,
            &spec,
            TsPageOpts {
                ts_col: "ts_ms",
                pk_col: "event_id",
                since_ms: cur_start_ms,
                until_ms: now_ms,
                max_rows: RAW_SEQ_MAX_ROWS,
                descending: true,
            },
        )?
        .unwrap_or_default();
        let mut out: Vec<UsageSample> = rows
            .iter()
            .map(|r| UsageSample::from_seq_row(r, 0))
            .collect();
        out.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.event_id.cmp(&b.event_id)));
        return Ok((out, Vec::new()));
    }

    let span = now_ms.saturating_sub(cur_start_ms);
    let strata = if span < RAW_SEQ_STRATA as i64 {
        1
    } else {
        RAW_SEQ_STRATA
    };
    let step = span / strata as i64;
    let mut seq = Vec::new();
    let mut seq_ids = BTreeSet::new();
    for i in 0..strata {
        let lo = cur_start_ms.saturating_add((i as i64).saturating_mul(step));
        let hi = if i + 1 == strata {
            now_ms
        } else {
            lo.saturating_add(step).saturating_sub(1)
        };
        if lo > hi {
            continue;
        }
        let q = TableQuery::new()
            .filter(Filter::gte("ts_ms", lo))
            .filter(Filter::lte("ts_ms", hi))
            .order_by(OrderBy::desc("ts_ms"))
            .order_by(OrderBy::desc("event_id"))
            .limit(RAW_SEQ_PER_STRATUM);
        let mut slice: Vec<UsageSample> = try_query_rows(tel_store, &spec, q)?
            .iter()
            .map(|r| UsageSample::from_seq_row(r, i))
            .collect();
        slice.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.event_id.cmp(&b.event_id)));
        for s in slice {
            if seq_ids.insert(s.event_id.clone()) {
                seq.push(s);
            }
        }
    }
    let extra_cold = query_cold_ttft_supplement(tel_store, cur_start_ms, now_ms, &seq_ids)?;
    Ok((seq, extra_cold))
}

fn query_usage_raw_fallback(
    tel_store: &dyn StoreBackend,
    prior_start_ms: i64,
    cur_start_ms: i64,
    now_ms: i64,
) -> Result<UsageAuditData, String> {
    let prior_agg_samples = if prior_start_ms < cur_start_ms {
        query_raw_usage_bounded(
            tel_store,
            prior_start_ms,
            cur_start_ms - 1,
            RAW_FALLBACK_MAX_ROWS_PER_WINDOW,
        )?
    } else {
        Vec::new()
    };
    let cur_agg_samples = query_raw_usage_bounded(
        tel_store,
        cur_start_ms,
        now_ms,
        RAW_FALLBACK_MAX_ROWS_PER_WINDOW,
    )?;
    let cur_seq_samples = cur_agg_samples.clone();
    Ok(UsageAuditData {
        cur_agg_samples,
        prior_agg_samples,
        cur_seq_samples,
        extra_cold_ttft: Vec::new(),
    })
}

/// Loads 48h (prior + current window) usage telemetry with strictly bounded RPC round-trips.
/// Uses `usage_rollup_1h` + `usage_rollup_1m` when the rollup backfill cursor is `complete`,
/// falling back cleanly to bounded raw `usage_events` reads on empty/missing/incomplete rollups.
pub(super) fn query_usage_for_audit(
    tel_store: &dyn StoreBackend,
    prior_start_ms: i64,
    cur_start_ms: i64,
    now_ms: i64,
) -> Result<UsageAuditData, String> {
    if !rollups_backfill_complete(tel_store)? {
        return query_usage_raw_fallback(tel_store, prior_start_ms, cur_start_ms, now_ms);
    }
    let prior_opt = if prior_start_ms < cur_start_ms {
        query_rollup_window(tel_store, prior_start_ms, cur_start_ms - 1, now_ms)?
    } else {
        Some((Vec::new(), false))
    };
    let cur_opt = query_rollup_window(tel_store, cur_start_ms, now_ms, now_ms)?;
    let (Some((mut prior_agg_samples, _)), Some((mut cur_agg_samples, cur_saw_rollup))) =
        (prior_opt, cur_opt)
    else {
        return query_usage_raw_fallback(tel_store, prior_start_ms, cur_start_ms, now_ms);
    };
    let cur_total_calls: usize = cur_agg_samples
        .iter()
        .fold(0usize, |acc, s| acc.saturating_add(s.call_count));
    let (cur_seq_samples, extra_cold_ttft) =
        query_usage_seq_samples(tel_store, cur_start_ms, now_ms, cur_total_calls)?;
    // If rollups were empty despite live raw rows (even with a partial-minute raw row), fall back.
    if (cur_total_calls == 0 || !cur_saw_rollup) && cur_seq_samples.len() > cur_total_calls {
        return query_usage_raw_fallback(tel_store, prior_start_ms, cur_start_ms, now_ms);
    }
    clear_missing_cache_read_on_rollups(
        tel_store,
        prior_start_ms,
        now_ms,
        &mut prior_agg_samples,
        &mut cur_agg_samples,
    )?;
    Ok(UsageAuditData {
        cur_agg_samples,
        prior_agg_samples,
        cur_seq_samples,
        extra_cold_ttft,
    })
}

pub(super) fn load_models_and_headroom(
    store: &dyn StoreBackend,
    tel_store: Option<&dyn StoreBackend>,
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
                .limit(QUOTA_SNAPSHOT_LIMIT);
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

fn seek_seq_for_ts(store: &dyn StoreBackend, high_seq: u64, since_ms: i64) -> Result<u64, String> {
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

fn build_efficiency_event_filters(
    task_ids: &BTreeSet<&str>,
    cur_start_ms: i64,
) -> Vec<EventFilter> {
    let mut filters = vec![
        EventFilter {
            kinds: [
                EVENT_TASK_CREATED,
                EVENT_TASK_UPDATED,
                EVENT_TASK_UNBLOCKED,
                EVENT_TASK_NEEDS_DECISION,
                EVENT_TASK_DECIDED,
                EVENT_TASK_DONE,
                EVENT_TASK_REOPENED,
                EVENT_TASK_DISPATCHED,
                EVENT_TASK_APPROVED,
                EVENT_TASK_PROMOTED,
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            ..Default::default()
        },
        EventFilter {
            kinds: [
                EVENT_COMPACTION_DONE,
                EVENT_COMPACTION_LIMIT,
                EVENT_TASK_DISPATCH_FAILED,
                EVENT_REVIEW_SHIFT_LEFT,
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            min_created_at: Some(cur_start_ms),
            ..Default::default()
        },
    ];
    if !task_ids.is_empty() {
        let mut targets = BTreeSet::new();
        for &tid in task_ids {
            if targets.len() + 2 > MAX_EVENT_QUERY_TARGETS {
                break;
            }
            targets.insert(tid.to_string());
            targets.insert(format!("node:{tid}"));
        }
        filters.push(EventFilter {
            kinds: vec![
                StoreEventKind::NodePut.as_str().into(),
                StoreEventKind::NodeTagsAdded.as_str().into(),
                StoreEventKind::NodeTagsRemoved.as_str().into(),
            ],
            targets: targets.into_iter().collect(),
            ..Default::default()
        });
        filters.push(EventFilter {
            kinds: vec![
                StoreEventKind::EdgePut.as_str().into(),
                StoreEventKind::EdgeDeleted.as_str().into(),
            ],
            payload_kind: Some(EDGE_DEPENDS_ON.into()),
            ..Default::default()
        });
    }
    filters
}

struct ScanSlice<'a> {
    since_seq: u64,
    max_seq: u64,
    min_created_at: i64,
    until_ms: i64,
    budget: usize,
    descending: bool,
    any_of: &'a [EventFilter],
}

struct ScanSliceOut {
    events: Vec<StoreEvent>,
    scanned: usize,
    oldest_seen_ts: Option<i64>,
    truncated: bool,
}

fn scan_event_slice(
    store: &dyn StoreBackend,
    slice: ScanSlice<'_>,
    keep: impl Fn(&StoreEvent) -> bool,
) -> Result<ScanSliceOut, String> {
    let mut lo = slice.since_seq;
    let mut hi = slice.max_seq;
    let mut scanned = 0usize;
    let mut oldest_seen_ts = None;
    let mut events = Vec::new();
    let mut truncated = false;
    let mk_query = |since_seq: u64, max_seq: u64, limit: usize| EventQuery {
        since_seq,
        max_seq: Some(max_seq),
        min_created_at: Some(slice.min_created_at),
        max_created_at: Some(slice.until_ms),
        any_of: slice.any_of.to_vec(),
        omit_payload_body: true,
        descending: slice.descending,
        limit: Some(limit),
    };
    while scanned < slice.budget && lo < hi {
        let rem_seq = usize::try_from(hi - lo).unwrap_or(usize::MAX);
        let limit = EVENT_PAGE_LIMIT.min(slice.budget - scanned).min(rem_seq);
        let page = store.events_query(mk_query(lo, hi, limit))?;
        if page.is_empty() {
            break;
        }
        let fetched = page.len();
        let last_seq = page.last().map(|e| e.seq).unwrap_or(lo);
        for ev in page {
            if ev.seq <= lo || ev.seq > hi {
                break;
            }
            scanned = scanned.saturating_add(1);
            if slice.descending {
                oldest_seen_ts = Some(ev.created_at);
            } else {
                oldest_seen_ts.get_or_insert(ev.created_at);
            }
            if keep(&ev) {
                events.push(ev);
            }
        }
        if slice.descending {
            hi = last_seq.saturating_sub(1);
        } else if last_seq > lo {
            lo = last_seq;
        } else {
            break;
        }
        if fetched < limit || lo >= hi {
            break;
        }
        if scanned >= slice.budget {
            // Confirm whether at least one more matching event remains before marking truncated.
            truncated = !store.events_query(mk_query(lo, hi, 1))?.is_empty();
            break;
        }
    }
    if slice.descending {
        events.reverse();
    }
    Ok(ScanSliceOut {
        events,
        scanned,
        oldest_seen_ts,
        truncated,
    })
}

fn pruned_floor_since_ms(store: &dyn StoreBackend, lookback_start_ms: i64) -> Result<i64, String> {
    match store.events_since(0, Some(1))?.first() {
        Some(ev) if ev.seq > 1 => Ok(lookback_start_ms.max(ev.created_at)),
        _ => Ok(lookback_start_ms),
    }
}

/// Loads up to `TASK_NODE_LIMIT` non-deleted `task` nodes so event filtering and lifecycle
/// assembly share one Store query.
pub(super) fn load_task_nodes(store: &dyn StoreBackend) -> Result<Vec<Node>, String> {
    Ok(store
        .node_query(NodeQuery {
            tags: vec!["task".into()],
            limit: Some(TASK_NODE_LIMIT),
            ..Default::default()
        })?
        .into_iter()
        .filter(|n| !n.deleted)
        .collect())
}

/// Scans `[cur_start_ms, until_ms]` first with the full `EVENT_MAX_MATCHED` budget using
/// server-side filtered [`StoreRead::EventsQuery`] (with `payload.body` omitted), then spends any
/// remaining budget scanning the 7-day lifecycle lookback `[cur_start_ms - 7d, cur_start_ms)`
/// descending from `cur_cursor` so it stays anchored contiguously against the current window
/// (never starving current-window events or leaving a gap before `cur_start_ms`).
pub(super) fn query_events_with_lookback(
    store: &dyn StoreBackend,
    task_ids: &BTreeSet<&str>,
    cur_start_ms: i64,
    until_ms: i64,
) -> Result<EventScan, String> {
    query_events_with_lookback_bounded(store, task_ids, cur_start_ms, until_ms, EVENT_MAX_MATCHED)
}

fn query_events_with_lookback_bounded(
    store: &dyn StoreBackend,
    task_ids: &BTreeSet<&str>,
    cur_start_ms: i64,
    until_ms: i64,
    max_matched: usize,
) -> Result<EventScan, String> {
    let lookback_start_ms = cur_start_ms.saturating_sub(LIFECYCLE_LOOKBACK_MS);
    let head = store.head_seq()?;
    if head == 0 {
        return Ok(EventScan {
            events: Vec::new(),
            effective_since_ms: lookback_start_ms,
        });
    }
    let end_seq = match store.events_since(head.saturating_sub(1), Some(1))?.first() {
        Some(ev) if ev.created_at > until_ms => {
            seek_seq_for_ts(store, head, until_ms.saturating_add(1))?
                .saturating_add(EVENT_BINARY_SEEK_BACKOFF.saturating_mul(2))
                .min(head)
        }
        _ => head,
    };
    let cur_cursor = seek_seq_for_ts(store, end_seq, cur_start_ms)?;
    let any_of = build_efficiency_event_filters(task_ids, cur_start_ms);
    let keep = |ev: &StoreEvent| should_keep_event(ev, lookback_start_ms, cur_start_ms, until_ms);
    let cur_out = scan_event_slice(
        store,
        ScanSlice {
            since_seq: cur_cursor,
            max_seq: end_seq,
            min_created_at: lookback_start_ms,
            until_ms,
            budget: max_matched,
            descending: false,
            any_of: &any_of,
        },
        keep,
    )?;

    let remaining = max_matched.saturating_sub(cur_out.scanned);
    if cur_cursor == 0 {
        return Ok(EventScan {
            events: cur_out.events,
            effective_since_ms: pruned_floor_since_ms(store, lookback_start_ms)?,
        });
    }
    if remaining == 0 {
        return Ok(EventScan {
            events: cur_out.events,
            effective_since_ms: cur_start_ms,
        });
    }

    let lb_cursor = seek_seq_for_ts(store, cur_cursor, lookback_start_ms)?;
    let lb_out = scan_event_slice(
        store,
        ScanSlice {
            since_seq: lb_cursor,
            max_seq: cur_cursor,
            min_created_at: lookback_start_ms,
            until_ms,
            budget: remaining,
            descending: true,
            any_of: &any_of,
        },
        keep,
    )?;
    let effective_since_ms = if lb_out.truncated {
        lb_out
            .oldest_seen_ts
            .or(cur_out.oldest_seen_ts)
            .unwrap_or(cur_start_ms)
            .max(lookback_start_ms)
            .min(cur_start_ms)
    } else if lb_cursor == 0 {
        pruned_floor_since_ms(store, lookback_start_ms)?
    } else {
        lookback_start_ms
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
    submitted_ts_by_task: BTreeMap<&'a str, i64>,
    requires_promoted_tasks: BTreeSet<&'a str>,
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

fn is_task_parked(n: &Node) -> bool {
    has_tag(&n.tags, TAG_PARKED)
        || n.body.get("parked").and_then(Value::as_bool) == Some(true)
        || n.body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(TAG_PARKED))
}

fn resolve_submitted_ts(n: &Node, status: &str, now_ms: i64) -> Option<i64> {
    extract_submitted_token(&n.body)?;
    let ts = parse_pos_ts_ms(n.body.get("submitted_at_ms")).filter(|&ts| ts <= now_ms)?;
    let prefix_len = TAG_STATUS_PREFIX.len();
    let tag_statuses: BTreeSet<String> = n
        .tags
        .iter()
        .filter_map(|t| {
            let trimmed = t.trim();
            if !trimmed
                .get(..prefix_len)?
                .eq_ignore_ascii_case(TAG_STATUS_PREFIX)
            {
                return None;
            }
            let rest = trimmed.get(prefix_len..)?.trim().to_ascii_lowercase();
            (!rest.is_empty()).then_some(rest)
        })
        .collect();
    let single_or_empty = |pred: fn(&str) -> bool| {
        tag_statuses.is_empty()
            || (tag_statuses.len() == 1 && tag_statuses.iter().all(|s| pred(s.as_str())))
    };
    if is_terminal_status(status) && single_or_empty(is_terminal_status) {
        return Some(ts);
    }
    let is_awaiting_promote = |s: &str| matches!(s, "approved" | "submitted");
    (!is_task_parked(n) && is_awaiting_promote(status) && single_or_empty(is_awaiting_promote))
        .then_some(ts)
}

fn collect_requires_promoted_tasks<'a>(
    store: &dyn StoreBackend,
    nodes: &'a [Node],
    task_ids: &BTreeSet<&'a str>,
) -> Result<BTreeSet<&'a str>, String> {
    let mut gated: BTreeSet<&'a str> = nodes
        .iter()
        .filter(|n| has_tag(&n.tags, TAG_REQUIRES_PROMOTED))
        .map(|n| n.id.as_str())
        .collect();
    if gated.is_empty() {
        return Ok(gated);
    }
    // Local/UDS stores use one covering-index `EDGE_SUBTASK_OF` read; standalone OOP
    // `BridgeStoreBackend` (which enforces `StoreRead::validate_bounded_edges()`) uses bounded
    // `dst = node:<parent>` BFS reads per frontier parent. Both propagate shortest-path depth so
    // multi-parent graphs honor `MAX_TASK_DEPTH`.
    let single_scan = if store.is_remote_rpc() {
        None
    } else {
        match store.edge_list_kind(None, None, Some(EDGE_SUBTASK_OF)) {
            Ok(edges) => Some(edges),
            Err(err) if err.contains("unbounded Edges read rejected") => None,
            Err(err) => return Err(err),
        }
    };
    if let Some(edges) = single_scan {
        let mut children_by_parent: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
        for edge in edges {
            let (Some(&child), Some(&parent)) = (
                task_ids.get(strip_node_prefix(&edge.src)),
                task_ids.get(strip_node_prefix(&edge.dst)),
            ) else {
                continue;
            };
            children_by_parent.entry(parent).or_default().push(child);
        }
        let mut frontier: Vec<&'a str> = gated.iter().copied().collect();
        for _ in 0..MAX_TASK_DEPTH {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for parent in frontier {
                if let Some(children) = children_by_parent.get(parent) {
                    for &child in children {
                        if gated.insert(child) {
                            next.push(child);
                        }
                    }
                }
            }
            frontier = next;
        }
        return Ok(gated);
    }
    let mut expanded: BTreeSet<&'a str> = BTreeSet::new();
    let mut frontier: Vec<&'a str> = gated.iter().copied().collect();
    for _ in 0..MAX_TASK_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for parent in frontier {
            if !expanded.insert(parent) {
                continue;
            }
            let dst = format!("node:{parent}");
            for edge in store.edge_list_kind(None, Some(&dst), Some(EDGE_SUBTASK_OF))? {
                let Some(&child) = task_ids.get(strip_node_prefix(&edge.src)) else {
                    continue;
                };
                if gated.insert(child) {
                    next.push(child);
                }
            }
        }
        frontier = next;
    }
    Ok(gated)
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

    let requires_promoted = idx.requires_promoted_tasks.contains(tid);
    let dep_unblock_ts = |dst: &str| {
        let done = idx.done_ts_by_task.get(dst).copied();
        if requires_promoted {
            return done;
        }
        let submitted = idx.submitted_ts_by_task.get(dst).copied();
        [done, submitted].into_iter().flatten().min()
    };

    let mut open_puts: BTreeMap<&str, i64> = BTreeMap::new();
    if let Some(dep_evs) = idx.dep_events_by_task.get(tid) {
        for de in dep_evs {
            if de.is_put {
                open_puts.entry(de.dst).or_insert(de.ts_ms);
            } else {
                let put_ts = open_puts.remove(de.dst).unwrap_or(created_ms);
                let unblock = dep_unblock_ts(de.dst).map_or(de.ts_ms, |dt| dt.min(de.ts_ms));
                push_dep_hold(&mut held, put_ts, Some(unblock));
            }
        }
    }
    for (dst, put_ts) in open_puts {
        push_dep_hold(&mut held, put_ts, dep_unblock_ts(dst));
    }
    if let Some(live_deps) = idx.live_deps_by_task.get(tid) {
        for (dst, edge_created_at) in live_deps {
            push_dep_hold(&mut held, *edge_created_at, dep_unblock_ts(dst.as_str()));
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
    store: &dyn StoreBackend,
    nodes: &[Node],
    scan: &EventScan,
    reviews: &[ReviewEntry],
    now_ms: i64,
) -> Result<Vec<TaskLifecycle>, String> {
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
    let single_dep_scan = if store.is_remote_rpc() {
        None
    } else {
        match store.edge_list_kind(None, None, Some(EDGE_DEPENDS_ON)) {
            Ok(edges) => Some(edges),
            Err(err) if err.contains("unbounded Edges read rejected") => None,
            Err(err) => return Err(err),
        }
    };
    if let Some(edges) = single_dep_scan {
        for edge in edges {
            if task_ids.contains(edge.src.as_str()) {
                live_deps_by_task
                    .entry(edge.src)
                    .or_default()
                    .push((strip_node_prefix(&edge.dst).to_string(), edge.created_at));
            }
        }
    } else {
        for &task_id in &task_ids {
            for edge in store.edge_list_kind(Some(task_id), None, Some(EDGE_DEPENDS_ON))? {
                live_deps_by_task
                    .entry(edge.src)
                    .or_default()
                    .push((strip_node_prefix(&edge.dst).to_string(), edge.created_at));
            }
        }
    }

    let statuses: Vec<String> = nodes
        .iter()
        .map(|n| task_status(n).unwrap_or_else(|| "todo".into()))
        .collect();
    let mut done_ts_by_task: BTreeMap<&str, i64> = BTreeMap::new();
    let mut submitted_ts_by_task: BTreeMap<&str, i64> = BTreeMap::new();
    for (n, status) in nodes.iter().zip(&statuses) {
        let evs = events_by_task.get(n.id.as_str()).map_or(&[][..], Vec::as_slice);
        if let Some(done_ts) = resolve_done_ts(n, status, evs, now_ms) {
            done_ts_by_task.insert(n.id.as_str(), done_ts);
        }
        if let Some(sub_ts) = resolve_submitted_ts(n, status, now_ms) {
            submitted_ts_by_task.insert(n.id.as_str(), sub_ts);
        }
    }
    let requires_promoted_tasks = collect_requires_promoted_tasks(store, nodes, &task_ids)?;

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
        submitted_ts_by_task,
        requires_promoted_tasks,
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

pub(super) fn load_reviews(store: &dyn StoreBackend) -> Result<Vec<ReviewEntry>, String> {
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
    use impromptu_store::Store;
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
        let empty_tasks = BTreeSet::new();
        let scan =
            query_events_with_lookback_bounded(store.as_hooked_backend().as_ref(), &empty_tasks, cur_start, now, 90).unwrap();
        let seqs: Vec<u64> = scan.events.iter().map(|e| e.seq).collect();
        let expected: Vec<u64> = (121..=210).collect();
        assert_eq!(seqs, expected);
        assert_eq!(scan.effective_since_ms, cur_start - (201 - 121) * 1_000);

        // Tight budget leaving 0 for lookback still returns all 10 current-window events
        // and reports effective_since_ms == cur_start.
        let tight =
            query_events_with_lookback_bounded(store.as_hooked_backend().as_ref(), &empty_tasks, cur_start, now, 74).unwrap();
        assert_eq!(tight.events.last().map(|e| e.seq), Some(210));
        assert_eq!(tight.effective_since_ms, cur_start);

        // Pruned tail reports the earliest surviving event's timestamp even when it is
        // filtered out by `EventsQuery` (not the first matching lifecycle event).
        let p_clock = Arc::new(AtomicI64::new(cur_start - 3_600_000));
        let p_reader = Arc::clone(&p_clock);
        let p_backend: Arc<dyn StoreBackend> = Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || p_reader.load(Ordering::SeqCst))),
        );
        let p_store = Store::from_backend_unhooked(Arc::clone(&p_backend));
        p_store.emit_event(&caller, "noise.old", "n1", None).unwrap();
        p_clock.store(cur_start - 1_800_000, Ordering::SeqCst);
        p_store.emit_event(&caller, "noise.floor", "n2", None).unwrap();
        p_clock.store(cur_start + 1_000, Ordering::SeqCst);
        p_store.emit_event(&caller, EVENT_TASK_APPROVED, "task-1", None).unwrap();
        p_backend.prune_events_through(1).unwrap();
        let pruned = query_events_with_lookback(p_store.as_hooked_backend().as_ref(), &empty_tasks, cur_start, now).unwrap();
        assert_eq!(pruned.events.len(), 1);
        assert_eq!(pruned.effective_since_ms, cur_start - 1_800_000);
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
