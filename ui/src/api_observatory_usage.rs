//! Usage summary/series/events query projection and SWR cache helpers split from `api_observatory`.

use crate::api::QuotaWindow;
use crate::api_observatory::{
    collect_observatory_agents, compute_burn_pct_per_hr, enrich_sorted_quota_buckets, round_pct,
    ModelMetaLookup, UsageGroupBy,
};
use crate::multistore::MountedStore;
use crate::ServerConfig;
use impromptu_models::{list_quota_buckets, query_quota_history, QuotaSample};
use impromptu_telemetry::rollups::{
    build_slot_and_endpoint_rollups, build_slot_and_endpoint_rollups_with_buckets,
};
use impromptu_telemetry::views::{
    agent_model_map, query_usage_events_by_filter, query_usage_series, query_usage_summary,
    round4, UsageEventsFilter, UsageQuery,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub(crate) struct UsageQueryParams<'a> {
    pub(crate) win: QuotaWindow,
    pub(crate) endpoint: Option<&'a str>,
    pub(crate) bucket: Option<&'a str>,
    pub(crate) agent: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
    pub(crate) slot: Option<&'a str>,
    pub(crate) query: Option<&'a str>,
    pub(crate) group_by: Option<UsageGroupBy>,
    pub(crate) focus: Option<&'a str>,
    pub(crate) rank_by: Option<&'a str>,
    pub(crate) since_override: Option<i64>,
    pub(crate) until_override: Option<i64>,
}

fn downsample_bucket_samples(samples: Vec<QuotaSample>, max_pts: usize) -> Vec<QuotaSample> {
    let n = samples.len();
    if n <= max_pts || max_pts < 4 {
        return samples;
    }
    let t0 = samples[0].ts_ms;
    let span = (samples[n - 1].ts_ms - t0).max(1) as f64;
    let buckets = ((max_pts - 2) / 2).max(1);
    let mut extrema: Vec<Option<(usize, f64, usize, f64)>> = vec![None; buckets];
    for (idx, s) in samples.iter().enumerate().take(n - 1).skip(1) {
        let b = ((((s.ts_ms - t0) as f64 / span) * buckets as f64).floor() as isize)
            .clamp(0, buckets as isize - 1) as usize;
        let val = s.remaining_fraction.unwrap_or(1.0);
        match extrema[b] {
            None => extrema[b] = Some((idx, val, idx, val)),
            Some((min_i, min_v, max_i, max_v)) => {
                let (ni, nv) = if val < min_v { (idx, val) } else { (min_i, min_v) };
                let (xi, xv) = if val > max_v { (idx, val) } else { (max_i, max_v) };
                extrema[b] = Some((ni, nv, xi, xv));
            }
        }
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    for (min_i, _, max_i, _) in extrema.into_iter().flatten() {
        keep[min_i] = true;
        keep[max_i] = true;
    }
    samples.into_iter().enumerate().filter_map(|(i, s)| keep[i].then_some(s)).collect()
}

fn sample_to_compact_json(s: QuotaSample) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("bucket_key".into(), json!(s.bucket_key));
    obj.insert("ts_ms".into(), json!(s.ts_ms));
    if let Some(f) = s.remaining_fraction { obj.insert("remaining_fraction".into(), json!(round4(f))); }
    if let Some(p) = round_pct(s.remaining_fraction) { obj.insert("remaining_pct".into(), json!(p)); }
    if s.tokens_in > 0 { obj.insert("tokens_in".into(), json!(s.tokens_in)); }
    if s.tokens_cached > 0 { obj.insert("tokens_cached".into(), json!(s.tokens_cached)); }
    if s.tokens_out > 0 { obj.insert("tokens_out".into(), json!(s.tokens_out)); }
    if s.tokens_thought > 0 { obj.insert("tokens_thought".into(), json!(s.tokens_thought)); }
    if s.requests > 0 { obj.insert("requests".into(), json!(s.requests)); }
    if s.errors_429 > 0 { obj.insert("errors_429".into(), json!(s.errors_429)); }
    if let Some(lat) = s.latency_p50_ms { obj.insert("latency_p50_ms".into(), json!(lat)); }
    Value::Object(obj)
}

pub(crate) fn collect_usage_summary_json(
    cfg: &ServerConfig,
    m: &MountedStore,
    p: &UsageQueryParams<'_>,
    now_ms: i64,
) -> Result<Value, String> {
    let since_ms = p.since_override.map(|s| s.max(0))
        .unwrap_or_else(|| p.win.duration_ms().map_or(0, |d| (now_ms - d).max(0)));
    let (_, usage_agents) = collect_observatory_agents(&m.store, cfg.stale_after_secs, now_ms)?;
    let cached_obs = cfg
        .caches
        .as_ref()
        .and_then(|c| c.0.try_get_observatory(&m.store, &m.store_path));
    let (models, quota_buckets) = match cached_obs.as_ref() {
        Some(obs) => (obs.models.clone(), obs.quota_buckets.clone()),
        None => {
            let cat = crate::load_ui_models_from_store(cfg, &m.store, now_ms)?;
            let bucket_vals: Vec<Value> = list_quota_buckets(&m.store)?
                .into_iter()
                .filter_map(|r| serde_json::to_value(r.record).ok())
                .collect();
            (cat.models, bucket_vals)
        }
    };
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_buckets(&models, &quota_buckets);
    let report = query_usage_summary(UsageQuery {
        store: &m.store,
        since_ms,
        until_ms: p.until_override,
        now_ms,
        is_all: p.win == QuotaWindow::WAll && p.since_override.is_none(),
        is_peak_hour: p.win == QuotaWindow::PeakHour,
        fixed_step_ms: p.win.fixed_step_ms(),
        endpoint_filter: p.endpoint,
        bucket_filter: p.bucket,
        agent_filter: p.agent,
        model_filter: p.model,
        slot_filter: p.slot,
        query_filter: p.query,
        group_by: p.group_by,
        group_focus: p.focus,
        rank_by: p.rank_by,
        fallback_earliest_ms: None,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })?;
    let rollups = build_slot_and_endpoint_rollups(&[], &report.summary, p.endpoint);
    Ok(json!({
        "ok": true,
        "store_id": m.store_id,
        "window": p.win.as_str(),
        "rollup_tier": report.rollup_tier,
        "window_ms": report.window_ms,
        "from_ms": report.from_ms,
        "to_ms": report.to_ms,
        "since_ms": since_ms,
        "until_ms": p.until_override,
        "now_ms": now_ms,
        "partial_data": report.partial_data,
        "source_cursor_watermark": report.source_cursor_watermark,
        "endpoint": p.endpoint,
        "bucket": p.bucket,
        "agent": p.agent,
        "model": p.model,
        "slot": p.slot,
        "q": p.query,
        "group_by": p.group_by.unwrap_or_default().as_str(),
        "usage_summary": report.summary,
        "summary": report.summary_report,
        "rows": report.rows,
        "mine_usage_summary": rollups.mine_usage_summary,
    }))
}

pub(crate) fn collect_usage_events_json(
    m: &MountedStore,
    filter: &UsageEventsFilter,
) -> Result<Value, String> {
    let events = query_usage_events_by_filter(&m.store, filter)?;
    let count = events.len();
    Ok(json!({
        "ok": true,
        "store_id": m.store_id,
        "task_id": filter.task_id,
        "session_id": filter.session_id,
        "bucket": filter.bucket_key,
        "agent": filter.agent_id,
        "model": filter.model,
        "endpoint": filter.endpoint,
        "since_ms": filter.since_ms,
        "until_ms": filter.until_ms,
        "limit": filter.limit,
        "count": count,
        "events": events,
    }))
}

pub(crate) fn collect_usage_series_json(
    cfg: &ServerConfig,
    m: &MountedStore,
    p: &UsageQueryParams<'_>,
    now_ms: i64,
) -> Result<Value, String> {
    let since_ms = p.since_override.map(|s| s.max(0))
        .unwrap_or_else(|| p.win.duration_ms().map_or(0, |d| (now_ms - d).max(0)));
    let raw_samples = query_quota_history(&m.store, p.bucket, since_ms, None)?;
    let earliest_sample_ms = raw_samples.iter().map(|s| s.ts_ms).min();
    let mut by_bucket: BTreeMap<String, Vec<QuotaSample>> = BTreeMap::new();
    for s in raw_samples { by_bucket.entry(s.bucket_key.clone()).or_default().push(s); }
    let per_bucket_cap = if p.bucket.is_some() { 180 } else { (750 / by_bucket.len().max(1)).clamp(45, 140) };
    let mut cached_burn =
        cfg.caches.as_ref().map(|c| c.0.snapshot_burn_map(&m.store_path)).unwrap_or_default();
    let mut derived_burns: HashMap<String, Option<f64>> = HashMap::new();
    let mut sample_vals = Vec::new();
    for (bkey, mut list) in by_bucket {
        list.sort_by_key(|s| s.ts_ms);
        let burn = compute_burn_pct_per_hr(&list, now_ms)
            .or_else(|| cached_burn.remove(&bkey).and_then(|b| b.burn_pct_per_hr_at(now_ms)));
        derived_burns.insert(bkey, burn);
        for s in downsample_bucket_samples(list, per_bucket_cap) {
            sample_vals.push(sample_to_compact_json(s));
        }
    }
    for (bkey, b) in cached_burn {
        derived_burns.entry(bkey).or_insert_with(|| b.burn_pct_per_hr_at(now_ms));
    }
    sample_vals.sort_by_key(|v| v.get("ts_ms").and_then(Value::as_i64).unwrap_or(0));
    let (agents, usage_agents) =
        collect_observatory_agents(&m.store, cfg.stale_after_secs, now_ms)?;
    let cached_obs = cfg
        .caches
        .as_ref()
        .and_then(|c| c.0.try_get_observatory(&m.store, &m.store_path));
    let (models, default_model) = match cached_obs.as_ref() {
        Some(obs) => (obs.models.clone(), obs.default_model.clone()),
        None => {
            let cat = crate::load_ui_models_from_store(cfg, &m.store, now_ms)?;
            (cat.models, cat.default_model)
        }
    };
    let all_bucket_rows = match cached_obs.as_ref() {
        Some(obs) => obs.bucket_rows.clone(),
        None => list_quota_buckets(&m.store)?,
    };
    let bucket_rows: Vec<_> = all_bucket_rows
        .into_iter()
        .filter(|r| {
            p.bucket.is_none_or(|want| r.record.bucket_key == want || r.record.bucket_id == want)
        })
        .collect();
    let prefer_derived = p.since_override.is_none()
        && p.win
            .duration_ms()
            .is_none_or(|d| d >= impromptu_models::QUOTA_BURN_WINDOW_MS);
    let quota_buckets = enrich_sorted_quota_buckets(
        &bucket_rows,
        &agents,
        &models,
        default_model.as_deref(),
        &derived_burns,
        prefer_derived,
        now_ms,
    );
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_buckets(&models, &quota_buckets);
    let trace_report = query_usage_series(UsageQuery {
        store: &m.store,
        since_ms,
        until_ms: p.until_override,
        now_ms,
        is_all: p.win == QuotaWindow::WAll && p.since_override.is_none(),
        is_peak_hour: p.win == QuotaWindow::PeakHour,
        fixed_step_ms: p.win.fixed_step_ms(),
        endpoint_filter: p.endpoint,
        bucket_filter: p.bucket,
        agent_filter: p.agent,
        model_filter: p.model,
        slot_filter: p.slot,
        query_filter: p.query,
        group_by: p.group_by,
        group_focus: p.focus,
        rank_by: p.rank_by,
        fallback_earliest_ms: earliest_sample_ms,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })?;
    let mut rollups = build_slot_and_endpoint_rollups_with_buckets(
        &models,
        &trace_report.summary,
        &quota_buckets,
        p.endpoint,
    );
    if let Some(obs) = cached_obs.as_ref() {
        for sr in &mut rollups.slot_rollups {
            let Some(sid) = sr.get("slot_id").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let Some(full_sr) = obs
                .slot_rollups
                .iter()
                .find(|r| r.get("slot_id").and_then(Value::as_str) == Some(sid.as_str()))
            else {
                continue;
            };
            if let Some(obj) = sr.as_object_mut() {
                if let Some(gb) = full_sr.get("guardrail_bounds") {
                    obj.insert("guardrail_bounds".into(), gb.clone());
                }
                if let Some(st) = full_sr.get("slot_telemetry") {
                    obj.insert("slot_telemetry".into(), st.clone());
                }
                let missing_links = obj
                    .get("source_links")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty);
                if missing_links {
                    if let Some(links) = full_sr.get("source_links") {
                        obj.insert("source_links".into(), links.clone());
                    }
                }
            }
        }
    }
    let mut out = json!({
        "ok": true, "store_id": m.store_id, "window": p.win.as_str(),
        "rollup_tier": trace_report.rollup_tier,
        "window_ms": trace_report.window_ms, "step_ms": trace_report.step_ms,
        "from_ms": trace_report.from_ms, "to_ms": trace_report.to_ms,
        "since_ms": since_ms, "until_ms": p.until_override, "now_ms": now_ms,
        "partial_data": trace_report.partial_data,
        "source_cursor_watermark": trace_report.source_cursor_watermark,
        "endpoint": p.endpoint, "bucket": p.bucket, "agent": p.agent, "model": p.model,
        "slot": p.slot, "q": p.query, "group_by": p.group_by.unwrap_or_default().as_str(),
        "quota_buckets": quota_buckets, "samples": sample_vals,
        "trace_buckets": trace_report.trace_buckets,
        "by_agent_series": trace_report.by_agent_series,
        "usage_summary": trace_report.summary,
        "slot_rollups": rollups.slot_rollups,
        "endpoint_rollups": rollups.endpoint_rollups,
        "mine_usage_summary": rollups.mine_usage_summary,
    });
    if let (Some(gs), Some(obj)) = (trace_report.grouped_series, out.as_object_mut()) {
        obj.insert("grouped_series".into(), Value::Array(gs));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub(crate) struct OwnedUsageQueryParams {
    pub include_series: bool,
    pub win: QuotaWindow,
    pub endpoint: Option<String>,
    pub bucket: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub query: Option<String>,
    pub group_by: Option<UsageGroupBy>,
    pub focus: Option<String>,
    pub rank_by: Option<String>,
    pub since_override: Option<i64>,
    pub until_override: Option<i64>,
}

impl OwnedUsageQueryParams {
    pub(crate) fn default_24h() -> Self {
        Self {
            include_series: true,
            win: QuotaWindow::W24h,
            endpoint: None,
            bucket: None,
            agent: None,
            model: None,
            slot: None,
            query: None,
            group_by: None,
            focus: None,
            rank_by: None,
            since_override: None,
            until_override: None,
        }
    }

    pub(crate) fn as_borrowed(&self) -> UsageQueryParams<'_> {
        UsageQueryParams {
            win: self.win,
            endpoint: self.endpoint.as_deref(),
            bucket: self.bucket.as_deref(),
            agent: self.agent.as_deref(),
            model: self.model.as_deref(),
            slot: self.slot.as_deref(),
            query: self.query.as_deref(),
            group_by: self.group_by,
            focus: self.focus.as_deref(),
            rank_by: self.rank_by.as_deref(),
            since_override: self.since_override,
            until_override: self.until_override,
        }
    }

    pub(crate) fn cache_key(&self, m: &MountedStore) -> crate::services::UsageQueryCacheKey {
        crate::services::UsageQueryCacheKey {
            store_path: m.store_path.clone(),
            store_id: m.store_id.clone(),
            include_series: self.include_series,
            window: self.win.as_str().to_string(),
            endpoint: self.endpoint.clone(),
            bucket: self.bucket.clone(),
            agent: self.agent.clone(),
            model: self.model.clone(),
            slot: self.slot.clone(),
            query: self.query.clone(),
            group_by: self.group_by.map(|g| g.as_str().to_string()),
            focus: self.focus.clone(),
            rank_by: self.rank_by.clone(),
            since_override: self.since_override,
            until_override: self.until_override,
        }
    }
}

fn build_and_cache_usage_query_bytes(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &OwnedUsageQueryParams,
    now_ms: i64,
) -> Result<axum::body::Bytes, String> {
    let head_seq = m.store.head_seq().unwrap_or(0);
    let db_stamp = crate::services::db_file_stamp(&m.store_path);
    let silent_marker = crate::services::query_silent_usage_marker(&m.store);
    let val = if params.include_series {
        collect_usage_series_json(cfg, m, &params.as_borrowed(), now_ms)?
    } else {
        collect_usage_summary_json(cfg, m, &params.as_borrowed(), now_ms)?
    };
    let has_usage = val
        .get("usage_summary")
        .and_then(|u| u.get("requests"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        > 0
        || val
            .get("samples")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
    let bytes = axum::body::Bytes::from(
        serde_json::to_vec(&val).map_err(|e| format!("serialize usage query: {e}"))?,
    );
    if let Some(ref cache) = cfg.caches {
        cache.0.put_usage_query(
            params.cache_key(m),
            head_seq,
            db_stamp,
            silent_marker,
            bytes.clone(),
            has_usage,
        );
    }
    Ok(bytes)
}

/// Pre-serialized `Bytes` lookup for `/api/usage/summary` and `/api/usage/series`: returns cached
/// `Bytes` in `< 1 ms` whenever `head_seq`/`db_stamp` haven't invalidated usage/quota/model/agent
/// tables, spawning at most one background SWR refresh when TTL elapses or a burst sync occurred.
pub(crate) fn collect_usage_query_bytes_swr(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &OwnedUsageQueryParams,
    now_ms: i64,
) -> Result<axum::body::Bytes, String> {
    if let Some(ref cache) = cfg.caches {
        let key = params.cache_key(m);
        let (cached, needs_bg) = cache.0.try_get_usage_query_swr(&m.store, &key);
        if let Some(bytes) = cached {
            if needs_bg {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    if let Some(_refresh_guard) = cache.0.begin_usage_query_refresh(&key) {
                        let cfg_c = cfg.clone();
                        let mut m_c = m.clone();
                        let params_c = params.clone();
                        let cache_c = std::sync::Arc::clone(&cache.0);
                        handle.spawn_blocking(move || {
                            let _guard = _refresh_guard;
                            m_c.store =
                                cache_c.background_store(&cfg_c, &m_c.store, &m_c.store_path);
                            if build_and_cache_usage_query_bytes(
                                &cfg_c,
                                &m_c,
                                &params_c,
                                impromptu_store::epoch_now_ms(),
                            )
                            .is_err()
                            {
                                cache_c.drop_background_store(&m_c.store_path);
                            }
                        });
                    }
                }
            }
            return Ok(bytes);
        }
    }
    build_and_cache_usage_query_bytes(cfg, m, params, now_ms)
}

/// Drives incremental, newest-first 3-tier `usage_rollup_{1m,1h,1d}` backfill off the HTTP
/// request path so legacy `telemetry.db` stores with 200k+ raw `usage_events` never block
/// `GET /api/state`, `GET /api/usage/*`, or startup readiness probes.
pub(crate) fn spawn_rollup_backfill(
    mut active_rx: tokio::sync::watch::Receiver<crate::server::ActiveStore>,
    cfg: ServerConfig,
    read_cache: std::sync::Arc<crate::services::UiReadCache>,
    stop: tokio_util::sync::CancellationToken,
) {
    use impromptu_telemetry::views::DEFAULT_USAGE_WINDOW_MS;
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, rollup_backfill_step_paced, RollupBackfillStep,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    const CHUNK_PAUSE: Duration = Duration::from_millis(2);
    const STEP_YIELD: Duration = Duration::from_millis(5);
    const BUSY_RETRY: Duration = Duration::from_millis(250);
    const MAX_CONSECUTIVE_ERRORS: u32 = 8;

    tokio::spawn(async move {
        loop {
            if stop.is_cancelled() {
                return;
            }
            let act = active_rx.borrow_and_update().clone();
            let start_ms = impromptu_store::epoch_now_ms();
            let recent_24h_cutoff = start_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
            let mut dirty = false;
            let mut flushed_recent_24h = false;
            let mut consecutive_errors = 0u32;
            let mut store_switched = false;

            // Fast read-only probe: already-complete and empty stores exit immediately with zero writes.
            let probe_cache = Arc::clone(&read_cache);
            let probe_cfg = cfg.clone();
            let probe_act = act.clone();
            let needs_backfill = tokio::select! {
                _ = stop.cancelled() => return,
                changed = active_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    continue;
                }
                res = tokio::task::spawn_blocking(move || {
                    let bg = probe_cache.background_store(&probe_cfg, &probe_act.store, &probe_act.store_path);
                    rollup_backfill_pending_frontier(&bg)
                }) => matches!(res, Ok(Ok(Some(_)))),
            };

            if needs_backfill {
                loop {
                    let step_cancel = Arc::new(AtomicBool::new(false));
                    let worker_cancel = Arc::clone(&step_cancel);
                    let step_cache = Arc::clone(&read_cache);
                    let step_cfg = cfg.clone();
                    let step_act = act.clone();
                    let mut fut = tokio::task::spawn_blocking(move || {
                        let bg = step_cache.background_store(
                            &step_cfg,
                            &step_act.store,
                            &step_act.store_path,
                        );
                        rollup_backfill_step_paced(
                            &bg,
                            &impromptu_store::human_caller(),
                            CHUNK_PAUSE,
                            &worker_cancel,
                        )
                    });
                    let step_res = tokio::select! {
                        _ = stop.cancelled() => {
                            step_cancel.store(true, Ordering::Release);
                            let _ = fut.await;
                            return;
                        }
                        changed = active_rx.changed() => {
                            step_cancel.store(true, Ordering::Release);
                            let _ = fut.await;
                            if changed.is_err() {
                                return;
                            }
                            store_switched = true;
                            break;
                        }
                        res = &mut fut => res,
                    };

                    let delay = match step_res {
                        Ok(Ok(RollupBackfillStep::Advanced {
                            frontier_ts_ms,
                            rows_written,
                        })) => {
                            consecutive_errors = 0;
                            dirty |= rows_written > 0;
                            if dirty && !flushed_recent_24h && frontier_ts_ms <= recent_24h_cutoff {
                                flushed_recent_24h = true;
                                read_cache.invalidate_usage_rollups(&act.store_path);
                            }
                            STEP_YIELD
                        }
                        Ok(Ok(RollupBackfillStep::Complete)) => {
                            read_cache.invalidate_usage_rollups(&act.store_path);
                            break;
                        }
                        Ok(Ok(RollupBackfillStep::Busy)) => BUSY_RETRY,
                        Ok(Ok(RollupBackfillStep::Cancelled)) => break,
                        Ok(Err(msg)) if msg.starts_with("permission denied:") => break,
                        Ok(Err(_)) | Err(_) => {
                            read_cache.drop_background_store(&act.store_path);
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                                if dirty {
                                    read_cache.invalidate_usage_rollups(&act.store_path);
                                }
                                break;
                            }
                            let backoff_ms = (250u64 << consecutive_errors.min(5)).min(5_000);
                            Duration::from_millis(backoff_ms)
                        }
                    };

                    tokio::select! {
                        _ = stop.cancelled() => return,
                        changed = active_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            store_switched = true;
                            break;
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }

            if store_switched {
                continue;
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                changed = active_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        }
    });
}
