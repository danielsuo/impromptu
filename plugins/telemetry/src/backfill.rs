//! Watermarked incremental backfill of historical `traces.db`, `trajectories/*/*.jsonl`, and
//! `telemetry.jsonl` usage records into the Store `usage` table.

use crate::ingest::{
    collect_usage_samples_incremental, BackfillSample, TraceUsageSource, UsageBackfillCursor,
};
use crate::usage_store::{
    append_usage_batch, ensure_usage_tables, query_usage_window, UsageQuery, UsageRecord,
};
use impromptu_store::{Caller, NodeQuery, Store};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const CURSOR_FILENAME: &str = ".usage_backfill_cursor.json";

/// Lightweight model routing metadata for usage attribution without coupling
/// `impromptu_telemetry` to `impromptu_models`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillModelMeta {
    pub provider: String,
    pub endpoint: String,
    pub bucket_key: String,
}

pub fn cursor_path(store_path: &Path) -> PathBuf {
    let dir = store_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = store_path.file_stem().and_then(|s| s.to_str()).unwrap_or("store");
    if stem == "store" || stem == "swarm" {
        dir.join(CURSOR_FILENAME)
    } else {
        dir.join(format!(".{stem}.usage_backfill_cursor.json"))
    }
}

pub fn load_backfill_cursor(store_path: &Path) -> UsageBackfillCursor {
    let path = cursor_path(store_path);
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(cursor) => cursor,
            Err(e) => {
                eprintln!("[telemetry] corrupt usage backfill cursor {}: {e}", path.display());
                UsageBackfillCursor::default()
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => UsageBackfillCursor::default(),
        Err(e) => {
            eprintln!("[telemetry] failed to read usage backfill cursor {}: {e}", path.display());
            UsageBackfillCursor::default()
        }
    }
}

pub fn save_backfill_cursor(store_path: &Path, cursor: &UsageBackfillCursor) -> Result<(), String> {
    let path = cursor_path(store_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create cursor dir: {e}"))?;
    }
    let bytes = serde_json::to_vec(cursor).map_err(|e| format!("serialize cursor: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &bytes).map_err(|e| format!("write cursor tmp: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename cursor: {e}"))
}

fn resolve_model<'a>(
    models: &'a HashMap<String, BackfillModelMeta>,
    model_id: &str,
) -> Option<&'a BackfillModelMeta> {
    if let Some(m) = models.get(model_id) {
        return Some(m);
    }
    if let Some((_, stripped)) = model_id.split_once(':') {
        if let Some(m) = models.get(stripped) {
            return Some(m);
        }
    }
    None
}

fn to_usage_record(
    item: BackfillSample,
    models: &HashMap<String, BackfillModelMeta>,
) -> UsageRecord {
    let m = resolve_model(models, &item.sample.model);
    let provider = m
        .map(|r| r.provider.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| item.sample.model.split_once(':').map(|(p, _)| p.to_string()))
        .unwrap_or_default();
    let endpoint = m
        .map(|r| r.endpoint.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| provider.clone());
    let bucket_key = m.map(|r| r.bucket_key.clone()).unwrap_or_default();
    let (billed_usd, shadow_usd) = match item.cost_usd {
        Some(c) if matches!(item.cost_source.as_deref(), Some("corp_internal" | "subscription")) => {
            (None, Some(c))
        }
        Some(c) => (Some(c), None),
        None => (None, None),
    };
    UsageRecord {
        id: item.id,
        ts_ms: item.sample.created_at.max(0),
        agent_id: item.sample.agent_id,
        provider,
        endpoint,
        bucket_key,
        model: item.sample.model,
        requests: i64::try_from(item.sample.requests.max(1)).unwrap_or(i64::MAX),
        tokens_in: i64::try_from(item.sample.tokens_in).unwrap_or(i64::MAX),
        tokens_cached: i64::try_from(item.sample.tokens_cached).unwrap_or(i64::MAX),
        tokens_cache_write: i64::try_from(item.tokens_cache_write).unwrap_or(i64::MAX),
        tokens_out: i64::try_from(item.sample.tokens_out).unwrap_or(i64::MAX),
        tokens_thought: i64::try_from(item.sample.tokens_thought).unwrap_or(i64::MAX),
        weighted_units: None,
        billed_usd,
        shadow_usd,
        latency_ms: item.sample.latency_ms.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
        http_status: (item.sample.errors_429 > 0).then_some(429),
        errors_429: i64::try_from(item.sample.errors_429).unwrap_or(i64::MAX),
        source: item.source.into(),
    }
}

fn filter_against_existing_usage(
    store: &Store,
    samples: Vec<BackfillSample>,
    models: &HashMap<String, BackfillModelMeta>,
) -> Result<Vec<UsageRecord>, String> {
    if samples.is_empty() {
        return Ok(Vec::new());
    }
    let min_ts = samples.iter().map(|s| s.sample.created_at.max(0)).min().unwrap_or(0);
    let max_ts = samples.iter().map(|s| s.sample.created_at.max(0)).max().unwrap_or(0);
    let existing = query_usage_window(
        store,
        &UsageQuery {
            since_ms: (min_ts - 1_000).max(0),
            until_ms: Some(max_ts.saturating_add(1_000)),
            ..Default::default()
        },
    )?;
    let mut existing_ids = HashSet::with_capacity(existing.len());
    let mut existing_budget: HashMap<(i64, String, u64, u64), usize> = HashMap::new();
    for r in existing {
        if r.source == "collector_1m" || r.id.starts_with("collector_1m:") {
            continue;
        }
        let key = (
            r.ts_ms / 1000,
            r.agent_id.clone(),
            u64::try_from(r.tokens_in.max(0)).unwrap_or(0),
            u64::try_from(r.tokens_out.max(0)).unwrap_or(0),
        );
        *existing_budget.entry(key).or_insert(0) += 1;
        existing_ids.insert(r.id);
    }
    let mut records = Vec::with_capacity(samples.len());
    for item in samples {
        let key = (
            item.sample.created_at.max(0) / 1000,
            item.sample.agent_id.clone(),
            item.sample.tokens_in,
            item.sample.tokens_out,
        );
        if existing_ids.contains(&item.id) {
            if let Some(c) = existing_budget.get_mut(&key).filter(|c| **c > 0) {
                *c -= 1;
            }
            continue;
        }
        if let Some(c) = existing_budget.get_mut(&key).filter(|c| **c > 0) {
            *c -= 1;
            continue;
        }
        records.push(to_usage_record(item, models));
    }
    Ok(records)
}

/// Incremental usage backfill into Store using an explicit caller-supplied model metadata map.
pub fn backfill_usage_to_store_with_models<T: TraceUsageSource>(
    store: &Store,
    store_path: &Path,
    trace_entries: &[(u64, T)],
    models: &HashMap<String, BackfillModelMeta>,
) -> Result<usize, String> {
    ensure_usage_tables(store)?;
    let cursor = load_backfill_cursor(store_path);
    let agents = store.node_query(NodeQuery {
        tags: vec!["actor".to_string(), "agent".to_string()],
        ..Default::default()
    })?;
    let mut store_agents = HashSet::new();
    let mut agent_models = HashMap::new();
    for node in &agents {
        let raw_id = node.id.trim();
        let bare = raw_id.strip_prefix("agent:").unwrap_or(raw_id).trim();
        if bare.is_empty() {
            continue;
        }
        if let Some(m) = node
            .body
            .pointer("/meta/runtime_model")
            .and_then(|v| v.as_str())
            .or_else(|| node.body.pointer("/spec/model").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            agent_models.insert(bare.to_string(), m.to_string());
            agent_models.insert(raw_id.to_string(), m.to_string());
        }
        store_agents.insert(bare.to_string());
        store_agents.insert(raw_id.to_string());
    }
    let (samples, next_cursor) = collect_usage_samples_incremental(
        store_path,
        &store_agents,
        &agent_models,
        trace_entries,
        &cursor,
    );
    let records = filter_against_existing_usage(store, samples, models)?;
    let written = append_usage_batch(store, &Caller::new("usage-backfill"), &records)?;
    if next_cursor != cursor {
        save_backfill_cursor(store_path, &next_cursor)?;
    }
    Ok(written)
}

/// Incremental usage backfill into Store using `provider:model` prefix fallback when no
/// model catalog map is provided.
pub fn backfill_usage_to_store<T: TraceUsageSource>(
    store: &Store,
    store_path: &Path,
    trace_entries: &[(u64, T)],
) -> Result<usize, String> {
    backfill_usage_to_store_with_models(store, store_path, trace_entries, &HashMap::new())
}
