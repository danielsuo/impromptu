//! Time-indexed `usage` ORM table for historical model consumption and endpoint/bucket slicing.

use crate::TELEMETRY_DB_FILENAME;
use impromptu_host::config::opt_trimmed;
use impromptu_store::{
    store_table, Caller, CommitOp, Filter, OrderBy, Store, StoreRecord, TableQuery,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_USAGE_QUERY_LIMIT: usize = 250_000;
const STORE_QUERY_PAGE_LIMIT: usize = 5000;
const BATCH_COMMIT_CHUNK: usize = 500;
static USAGE_ID_NONCE: AtomicU64 = AtomicU64::new(1);

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    pub struct UsageRecord {
        table: "usage",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            ts_ms: Int,
            agent_id: Text,
            provider: Text,
            endpoint: Text,
            bucket_key: Text,
            model: Text,
            requests: Int,
            tokens_in: Int,
            tokens_cached: Int,
            tokens_cache_write: Int,
            tokens_out: Int,
            tokens_thought: Int,
            weighted_units: Option<Real>,
            billed_usd: Option<Real>,
            shadow_usd: Option<Real>,
            latency_ms: Option<Int>,
            http_status: Option<Int>,
            errors_429: Int,
            source: Text,
        },
        indexes: [
            idx_usage_ts(ts_ms, id),
            idx_usage_endpoint_ts(endpoint, ts_ms, id),
            idx_usage_bucket_ts(bucket_key, ts_ms, id),
            idx_usage_agent_ts(agent_id, ts_ms, id)
        ],
    }
}

impl UsageRecord {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_string();
        self.agent_id = self.agent_id.trim().to_string();
        self.provider = self.provider.trim().to_string();
        self.endpoint = self.endpoint.trim().to_string();
        self.bucket_key = self.bucket_key.trim().to_string();
        self.model = self.model.trim().to_string();
        self.source = self.source.trim().to_string();
        if self.source.is_empty() {
            self.source = "live".into();
        }
        if self.ts_ms < 0 {
            return Err("usage ts_ms must be non-negative".into());
        }
        if self.id.is_empty() {
            let seq = USAGE_ID_NONCE.fetch_add(1, Ordering::Relaxed);
            let tag = if self.agent_id.is_empty() { "anon" } else { self.agent_id.as_str() };
            self.id = format!("{}:{}:{tag}:{seq}", self.source, self.ts_ms);
        }
        self.requests = self.requests.max(0);
        self.tokens_in = self.tokens_in.max(0);
        self.tokens_cached = self.tokens_cached.max(0);
        self.tokens_cache_write = self.tokens_cache_write.max(0);
        self.tokens_out = self.tokens_out.max(0);
        self.tokens_thought = self.tokens_thought.max(0);
        self.errors_429 = self.errors_429.max(0);
        self.latency_ms = self.latency_ms.map(|v| v.max(0));
        self.weighted_units = self.weighted_units.filter(|v| v.is_finite() && *v >= 0.0);
        self.billed_usd = self.billed_usd.filter(|v| v.is_finite() && *v >= 0.0);
        self.shadow_usd = self.shadow_usd.filter(|v| v.is_finite() && *v >= 0.0);
        Ok(self)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageQuery {
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub endpoint: Option<String>,
    pub bucket_key: Option<String>,
    pub agent_id: Option<String>,
    pub model: Option<String>,
    pub limit: Option<usize>,
}

/// Resolves the sibling `telemetry.db` [`Store`] handle when supported by `store`'s backend
/// (falling back to `store.clone()` on distributed multi-writer backends or when `store` itself
/// already points to `telemetry.db`).
pub fn telemetry_store(store: &Store) -> Result<Store, String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok(store.clone());
    }
    Ok(store.open_sibling(TELEMETRY_DB_FILENAME)?.unwrap_or_else(|| store.clone()))
}

fn ensure_usage_tables_on(target: &Store) -> Result<(), String> {
    target.ensure_record_table::<UsageRecord>()
}

pub fn ensure_usage_tables(store: &Store) -> Result<(), String> {
    ensure_usage_tables_on(&telemetry_store(store)?)
}

pub fn append_usage_record(
    store: &Store,
    caller: &Caller,
    rec: UsageRecord,
) -> Result<UsageRecord, String> {
    let target = telemetry_store(store)?;
    ensure_usage_tables_on(&target)?;
    let clean = rec.normalized()?;
    target.table_put(caller, &clean, None, true)?;
    Ok(clean)
}

fn append_usage_batch_on(
    target: &Store,
    caller: &Caller,
    recs: &[UsageRecord],
) -> Result<usize, String> {
    if recs.is_empty() {
        return Ok(0);
    }
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    ensure_usage_tables_on(target)?;
    let mut written = 0usize;
    for chunk in recs.chunks(BATCH_COMMIT_CHUNK) {
        let mut ops = Vec::with_capacity(chunk.len());
        for rec in chunk {
            let clean = rec.clone().normalized()?;
            ops.push(CommitOp::table_put::<UsageRecord>(actor, &clean, true)?);
        }
        let n = ops.len();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        written += n;
    }
    Ok(written)
}

pub fn append_usage_batch(
    store: &Store,
    caller: &Caller,
    recs: &[UsageRecord],
) -> Result<usize, String> {
    if recs.is_empty() {
        return Ok(0);
    }
    let target = telemetry_store(store)?;
    append_usage_batch_on(&target, caller, recs)
}

fn push_eq_opt(mut q: TableQuery, col: &str, raw: Option<&str>) -> TableQuery {
    if let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        q = q.filter(Filter::eq(col, v));
    }
    q
}

fn build_usage_page_query(q: &UsageQuery, cursor_ts: i64, eq_ts: bool, gt_id: Option<&str>) -> TableQuery {
    let mut tq = TableQuery::new();
    if eq_ts {
        tq = tq.filter(Filter::eq("ts_ms", cursor_ts));
        if let Some(id) = gt_id {
            tq = tq.filter(Filter::gt("id", id));
        }
        tq = tq.order_by(OrderBy::asc("id")).limit(STORE_QUERY_PAGE_LIMIT);
    } else {
        tq = tq
            .filter(Filter::gte("ts_ms", cursor_ts))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(STORE_QUERY_PAGE_LIMIT);
        if let Some(until) = q.until_ms {
            tq = tq.filter(Filter::lte("ts_ms", until));
        }
    }
    tq = push_eq_opt(tq, "endpoint", q.endpoint.as_deref());
    tq = push_eq_opt(tq, "bucket_key", q.bucket_key.as_deref());
    tq = push_eq_opt(tq, "agent_id", q.agent_id.as_deref());
    push_eq_opt(tq, "model", q.model.as_deref())
}

fn drain_same_ts(
    store: &Store,
    q: &UsageQuery,
    ts: i64,
    after_id: String,
    out: &mut Vec<UsageRecord>,
    target_limit: usize,
) -> Result<(), String> {
    let mut cursor_id = after_id;
    while out.len() < target_limit {
        let page = store.table_query::<UsageRecord>(build_usage_page_query(
            q,
            ts,
            true,
            Some(&cursor_id),
        ))?;
        let plen = page.len();
        if plen == 0 {
            break;
        }
        if let Some(last) = page.last() {
            cursor_id = last.id.clone();
        }
        for row in page {
            out.push(row);
            if out.len() >= target_limit {
                break;
            }
        }
        if plen < STORE_QUERY_PAGE_LIMIT {
            break;
        }
    }
    Ok(())
}

pub fn query_usage_window(store: &Store, q: &UsageQuery) -> Result<Vec<UsageRecord>, String> {
    let target = telemetry_store(store)?;
    ensure_usage_tables_on(&target)?;
    let target_limit = q.limit.unwrap_or(MAX_USAGE_QUERY_LIMIT).clamp(1, MAX_USAGE_QUERY_LIMIT);
    let mut out = Vec::new();
    let mut cursor_ts = q.since_ms.max(0);
    let mut prev_key: Option<(i64, String)> = None;

    while out.len() < target_limit {
        if q.until_ms.is_some_and(|u| cursor_ts > u) {
            break;
        }
        let batch =
            target.table_query::<UsageRecord>(build_usage_page_query(q, cursor_ts, false, None))?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|r| (r.ts_ms, r.id.clone()));
        let mut appended = 0usize;
        for row in batch {
            if prev_key
                .as_ref()
                .is_some_and(|(pt, pid)| (row.ts_ms, row.id.as_str()) <= (*pt, pid.as_str()))
            {
                continue;
            }
            out.push(row);
            appended += 1;
            if out.len() >= target_limit {
                break;
            }
        }
        if raw_len < STORE_QUERY_PAGE_LIMIT || out.len() >= target_limit {
            break;
        }
        let Some((last_ts, last_id)) = last_key else {
            break;
        };
        if appended == 0 {
            drain_same_ts(&target, q, last_ts, last_id, &mut out, target_limit)?;
            cursor_ts = last_ts.saturating_add(1);
            prev_key = None;
        } else {
            cursor_ts = last_ts;
            prev_key = Some((last_ts, last_id));
        }
    }
    Ok(out)
}

pub fn prune_usage_records(
    store: &Store,
    caller: &Caller,
    before_ms: i64,
) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    ensure_usage_tables_on(&target)?;
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut deleted = 0usize;
    loop {
        let expired = target.table_query::<UsageRecord>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", before_ms))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("id"))
                .limit(STORE_QUERY_PAGE_LIMIT),
        )?;
        if expired.is_empty() {
            break;
        }
        let batch_len = expired.len();
        let ops: Vec<CommitOp> = expired
            .into_iter()
            .map(|r| CommitOp::table_delete::<UsageRecord>(actor, r.id, true))
            .collect();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        deleted += batch_len;
        if batch_len < STORE_QUERY_PAGE_LIMIT {
            break;
        }
    }
    Ok(deleted)
}

/// Idempotently migrates legacy `usage` rows out of primary `store` into sibling `telemetry.db`
/// in bounded keyset pages, deleting only copied PKs per batch and dropping the empty legacy table.
/// Executes zero DDL on `store` if the legacy `usage` table does not exist, and returns `Ok(0)` on
/// distributed or remote backends without sibling files.
pub fn migrate_legacy_usage_from_primary(store: &Store, caller: &Caller) -> Result<usize, String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok(0);
    }
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut sibling: Option<Store> = None;
    let mut migrated = 0usize;
    let mut cursor: Option<(i64, String)> = None;
    loop {
        let mut q = TableQuery::new()
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(BATCH_COMMIT_CHUNK);
        if let Some((cts, _)) = cursor.as_ref() {
            q = q.filter(Filter::gte("ts_ms", *cts));
        }
        let raw = store.try_table_query::<UsageRecord>(q)?;
        if raw.is_empty() {
            break;
        }
        let ts = if let Some(ref ts) = sibling {
            ts.clone()
        } else {
            let Some(opened) = store.open_sibling(TELEMETRY_DB_FILENAME)? else {
                return Ok(0);
            };
            sibling = Some(opened.clone());
            opened
        };
        let raw_len = raw.len();
        let last_key = raw.last().map(|r| (r.ts_ms, r.id.clone()));
        let mut page: Vec<UsageRecord> = raw
            .into_iter()
            .filter(|r| {
                cursor
                    .as_ref()
                    .is_none_or(|(cts, cid)| (r.ts_ms, r.id.as_str()) > (*cts, cid.as_str()))
            })
            .collect();
        if page.is_empty() {
            let Some((cts, _)) = last_key else { break };
            let cur_cid = cursor
                .as_ref()
                .filter(|(t, _)| *t == cts)
                .map(|(_, id)| id.as_str())
                .unwrap_or("");
            // More than BATCH_COMMIT_CHUNK rows share `ts_ms == cts`: drain same-ts page by id.
            let same_q = TableQuery::new()
                .filter(Filter::eq("ts_ms", cts))
                .filter(Filter::gt("id", cur_cid))
                .order_by(OrderBy::asc("id"))
                .limit(BATCH_COMMIT_CHUNK);
            page = store.try_table_query::<UsageRecord>(same_q)?;
            if page.is_empty() {
                cursor = Some((cts.saturating_add(1), String::new()));
                continue;
            }
            let next_id = page.last().map(|r| r.id.clone()).unwrap_or_default();
            cursor = Some((cts, next_id));
        } else {
            cursor = page.last().map(|r| (r.ts_ms, r.id.clone()));
        }
        ensure_usage_tables_on(&ts)?;
        let total_tokens = |r: &UsageRecord| {
            r.tokens_in
                .saturating_add(r.tokens_cached)
                .saturating_add(r.tokens_cache_write)
                .saturating_add(r.tokens_out)
                .saturating_add(r.tokens_thought)
        };
        let mut to_write = Vec::with_capacity(page.len());
        for rec in &page {
            let clean = rec.clone().normalized()?;
            let keep_existing = ts
                .try_table_get::<UsageRecord>(clean.id.as_str())?
                .is_some_and(|cur| {
                    (cur.requests, total_tokens(&cur), cur.ts_ms)
                        >= (clean.requests, total_tokens(&clean), clean.ts_ms)
                });
            if !keep_existing {
                to_write.push(clean);
            }
        }
        if !to_write.is_empty() {
            append_usage_batch_on(&ts, caller, &to_write)?;
        }
        let del_ops: Vec<CommitOp> = page
            .iter()
            .map(|r| CommitOp::table_delete::<UsageRecord>(actor, r.id.as_str(), true))
            .collect();
        store.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
        migrated += to_write.len();
        if raw_len < BATCH_COMMIT_CHUNK && cursor.as_ref().is_none_or(|(_, id)| id.is_empty()) {
            break;
        }
    }
    if store
        .try_table_query::<UsageRecord>(TableQuery::new().limit(1))?
        .is_empty()
    {
        let _ = store.drop_table(UsageRecord::SCHEMA.name)?;
    }
    Ok(migrated)
}

fn read_u64_step(payload: &Value, keys: &[&str]) -> i64 {
    keys.iter()
        .find_map(|k| {
            payload
                .get(*k)
                .or_else(|| payload.get("usage").and_then(|u| u.get(*k)))
                .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
                .and_then(Value::as_u64)
        })
        .map_or(0, |v| i64::try_from(v).unwrap_or(i64::MAX))
}

pub fn read_str_step(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        payload
            .get(*k)
            .or_else(|| payload.get("usage").and_then(|u| u.get(*k)))
            .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
    })
}

fn json_obj_or_str_field(row: &Value, field: &str) -> Option<Value> {
    match row.get(field)? {
        Value::Object(m) => Some(Value::Object(m.clone())),
        Value::String(s) => serde_json::from_str::<Value>(s).ok(),
        _ => None,
    }
}

pub fn agent_model_from_row(agent_row: &Value) -> Option<String> {
    let meta = json_obj_or_str_field(agent_row, "meta");
    let spec = json_obj_or_str_field(agent_row, "spec");
    meta.as_ref()
        .and_then(|m| m["runtime_model"].as_str())
        .or_else(|| spec.as_ref().and_then(|s| s["model"].as_str()))
        .or_else(|| meta.as_ref().and_then(|m| m["model"].as_str()))
        .and_then(|s| opt_trimmed(Some(s)))
}

pub fn build_step_usage_record(
    ts_ms: i64,
    agent_id: &str,
    model_hint: Option<&str>,
    model_row: Option<&Value>,
    agent_row: Option<&Value>,
    payload: &Value,
) -> UsageRecord {
    let clean_agent = agent_id.trim();
    let model = read_str_step(payload, &["model"])
        .or_else(|| model_hint.and_then(|s| opt_trimmed(Some(s))))
        .or_else(|| agent_row.and_then(agent_model_from_row))
        .unwrap_or_else(|| "unknown".into());

    let m_meta = model_row.and_then(|m| json_obj_or_str_field(m, "meta"));
    let m_provider = model_row
        .and_then(|m| m.get("provider").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_surface = m_meta
        .as_ref()
        .and_then(|m| m.get("surface").and_then(Value::as_str))
        .or_else(|| model_row.and_then(|m| m.get("surface").and_then(Value::as_str)))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_bucket_key = m_meta
        .as_ref()
        .and_then(|m| m.get("bucket_key").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_bucket_id = model_row
        .and_then(|m| m.get("bucket_id").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));

    let provider = read_str_step(payload, &["provider"])
        .or(m_provider)
        .or_else(|| model.split_once(':').map(|(p, _)| p.to_string()))
        .unwrap_or_default();
    let endpoint = read_str_step(payload, &["endpoint", "surface"])
        .or(m_surface)
        .unwrap_or_else(|| provider.clone());
    let bucket_key = read_str_step(payload, &["bucket_key"])
        .or(m_bucket_key)
        .or_else(|| {
            m_bucket_id.map(|b| {
                let p = if !endpoint.is_empty() { endpoint.as_str() } else { provider.as_str() };
                if p.is_empty() { b } else { format!("{p}:{b}") }
            })
        })
        .unwrap_or_default();
    let err_str = payload
        .get("error")
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    let err_low = err_str.to_ascii_lowercase();
    let http_status = payload
        .get("http_status")
        .or_else(|| payload.get("status"))
        .or_else(|| payload.get("code"))
        .and_then(Value::as_i64);
    let is_429 = payload.get("is_429").and_then(Value::as_bool) == Some(true)
        || http_status == Some(429)
        || (!err_low.is_empty()
            && ["429", "rate limit", "quota", "exhausted"].iter().any(|k| err_low.contains(k)));
    let cost_usd =
        payload.get("cost_usd").and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0);
    let cost_src = payload.get("cost_source").and_then(Value::as_str).unwrap_or("");
    let (billed_usd, shadow_usd) = match cost_usd {
        Some(c) if matches!(cost_src, "corp_internal" | "subscription") => (None, Some(c)),
        Some(c) => (Some(c), None),
        None => (None, None),
    };
    let cw = read_u64_step(payload, &["tokens_cache_write"])
        .saturating_add(read_u64_step(payload, &["tokens_cache_write_5m"]))
        .saturating_add(read_u64_step(payload, &["tokens_cache_write_1h"]));
    let latency = ["ms", "latency_ms", "model_ms", "ttft_ms"]
        .iter()
        .find_map(|k| {
            payload
                .get(*k)
                .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
                .and_then(Value::as_u64)
        })
        .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
    UsageRecord {
        ts_ms,
        agent_id: clean_agent.to_string(),
        provider,
        endpoint,
        bucket_key,
        model,
        requests: 1,
        tokens_in: read_u64_step(payload, &["tokens_in", "input_tokens", "in_tok"]),
        tokens_cached: read_u64_step(payload, &["tokens_cached", "cached_tokens", "cached_tok"]),
        tokens_cache_write: cw,
        tokens_out: read_u64_step(payload, &["tokens_out", "output_tokens", "out_tok"]),
        tokens_thought: read_u64_step(payload, &["tokens_thought", "thought_tokens", "think_tok"]),
        weighted_units: payload.get("weighted_units").and_then(Value::as_f64),
        billed_usd,
        shadow_usd,
        latency_ms: latency,
        http_status: http_status.or_else(|| is_429.then_some(429)),
        errors_429: i64::from(is_429),
        source: "live".into(),
        ..Default::default()
    }
}
