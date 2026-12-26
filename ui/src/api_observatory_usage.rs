//! Usage summary/series/events query projection and SWR cache helpers split from `api_observatory`.

use crate::api::QuotaWindow;
use crate::api_observatory::{
    collect_observatory_agents, enrich_sorted_quota_profiles, hydrate_profile_rows_readonly,
    list_quota_profiles_readonly, query_quota_snapshots_since_readonly, ModelMetaLookup,
    UsageGroupBy,
};
use crate::multistore::MountedStore;
use crate::ServerConfig;
use impromptu_telemetry::rollups::{
    build_slot_and_endpoint_rollups, build_slot_and_endpoint_rollups_with_profiles,
};
use impromptu_telemetry::views::{
    agent_model_map, query_usage_events_by_filter, query_usage_series, query_usage_summary,
    round4, UsageEventsFilter, UsageQuery,
};
use impromptu_telemetry::{
    apply_reset_epoch_burn, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
    QUOTA_BURN_WINDOW_MS,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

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
    pub(crate) slots_only: bool,
}

fn downsample_constraint_snapshots(
    snapshots: Vec<QuotaSnapshot>,
    max_pts: usize,
) -> Vec<QuotaSnapshot> {
    let n = snapshots.len();
    if n <= max_pts || max_pts < 4 {
        return snapshots;
    }
    let t0 = snapshots[0].ts_ms;
    let span = (snapshots[n - 1].ts_ms - t0).max(1) as f64;
    let buckets = ((max_pts - 2) / 2).max(1);
    let mut extrema: Vec<Option<(usize, f64, usize, f64)>> = vec![None; buckets];
    for (idx, s) in snapshots.iter().enumerate().take(n - 1).skip(1) {
        let b = ((((s.ts_ms - t0) as f64 / span) * buckets as f64).floor() as isize)
            .clamp(0, buckets as isize - 1) as usize;
        let val = s
            .remaining_fraction
            .or(s.account_mine)
            .or(s.local_mine)
            .or(s.remaining_units)
            .unwrap_or(1.0);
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
    snapshots.into_iter().enumerate().filter_map(|(i, s)| keep[i].then_some(s)).collect()
}

fn snapshot_to_compact_json(s: QuotaSnapshot) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("bucket_key".into(), json!(s.bucket_key));
    obj.insert("constraint_id".into(), json!(s.constraint_id));
    obj.insert("ts_ms".into(), json!(s.ts_ms));
    if let Some(f) = s.remaining_fraction {
        obj.insert("remaining_fraction".into(), json!(round4(f)));
    }
    if let Some(u) = s.remaining_units {
        obj.insert("remaining_units".into(), json!(round4(u)));
    }
    if let Some(l) = s.limit_units {
        obj.insert("limit_units".into(), json!(round4(l)));
    }
    if let Some(lm) = s.local_mine {
        obj.insert("local_mine".into(), json!(round4(lm)));
    }
    if let Some(am) = s.account_mine {
        obj.insert("account_mine".into(), json!(round4(am)));
    }
    if let Some(pt) = s.pool_total {
        obj.insert("pool_total".into(), json!(round4(pt)));
    }
    if let Some(rt) = s.reset_at_ms {
        obj.insert("reset_at_ms".into(), json!(rt));
    }
    if s.errors_429 > 0 {
        obj.insert("errors_429".into(), json!(s.errors_429));
    }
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
    let (models, quota_profiles) = match cached_obs.as_ref() {
        Some(obs) => (obs.models.clone(), obs.quota_profiles.clone()),
        None => {
            let cat = crate::load_ui_models_from_store(cfg, &m.store, now_ms)?;
            let profile_vals: Vec<Value> = list_quota_profiles_readonly(&m.store)?
                .into_iter()
                .filter_map(|r| serde_json::to_value(r.record).ok())
                .collect();
            (cat.models, profile_vals)
        }
    };
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_profiles(&models, &quota_profiles);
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

fn is_shared_slot_profile(rec: &QuotaProfile) -> bool {
    const KEYS: [&str; 7] = [
        "guardrail", "guardrail_bounds", "guardrailBounds",
        "slot_telemetry", "slotTelemetry", "slotDetail", "slot_detail",
    ];
    rec.pool_kind == QuotaPoolKind::Slot
        || rec.constraints.iter().any(|c| matches!(c, QuotaConstraint::SharedPoolGuardrail { .. }))
        || rec.meta.as_ref().and_then(Value::as_object).is_some_and(|m| {
            m.get("poolKind").and_then(Value::as_str) == Some("slot")
                || KEYS.iter().any(|k| m.get(*k).is_some_and(Value::is_object))
        })
}

pub(crate) fn collect_usage_series_json(
    cfg: &ServerConfig,
    m: &MountedStore,
    p: &UsageQueryParams<'_>,
    now_ms: i64,
) -> Result<Value, String> {
    let since_ms = p.since_override.map(|s| s.max(0))
        .unwrap_or_else(|| p.win.duration_ms().map_or(0, |d| (now_ms - d).max(0)));
    let (agents, usage_agents) = if p.slots_only {
        (Vec::new(), Vec::new())
    } else {
        collect_observatory_agents(&m.store, cfg.stale_after_secs, now_ms)?
    };
    let cached_obs = cfg.caches.as_ref()
        .and_then(|c| c.0.try_get_observatory(&m.store, &m.store_path));
    let (models, default_model) = match cached_obs.as_ref() {
        Some(obs) => (obs.models.clone(), obs.default_model.clone()),
        None => {
            let cat = crate::load_ui_models_from_store(cfg, &m.store, now_ms)?;
            (cat.models, cat.default_model)
        }
    };
    let all_profile_rows = match cached_obs.as_ref() {
        Some(obs) => obs.profile_rows.clone(),
        None => list_quota_profiles_readonly(&m.store)?,
    };
    let mut profile_rows: Vec<_> = all_profile_rows
        .into_iter()
        .filter(|r| {
            p.bucket.is_none_or(|want| r.record.bucket_key == want || r.record.bucket_id == want)
                && (!p.slots_only || is_shared_slot_profile(&r.record))
        })
        .collect();
    let raw_snapshots = if p.slots_only {
        let mut out = Vec::new();
        for r in &profile_rows {
            out.extend(query_quota_snapshots_since_readonly(
                &m.store, Some(&r.record.bucket_key), since_ms, p.until_override,
            )?);
        }
        out
    } else {
        query_quota_snapshots_since_readonly(&m.store, p.bucket, since_ms, p.until_override)?
    };
    let earliest_sample_ms = raw_snapshots.iter().map(|s| s.ts_ms).min();
    let mut by_constraint: BTreeMap<(String, String), Vec<QuotaSnapshot>> = BTreeMap::new();
    for s in raw_snapshots {
        by_constraint.entry((s.bucket_key.clone(), s.constraint_id.clone())).or_default().push(s);
    }
    let per_series_cap = if p.bucket.is_some() { 180 }
        else { (750 / by_constraint.len().max(1)).clamp(45, 140) };
    let prefer_derived = p.since_override.is_none()
        && p.win.duration_ms().is_none_or(|d| d >= QUOTA_BURN_WINDOW_MS);
    if !p.slots_only && prefer_derived && p.until_override.is_none() {
        // Hydrate reset-epoch burn directly from the already-fetched `by_constraint` snapshots,
        // and overlay local `usage_rollups_1m` onto `SharedPoolGuardrail` `local_mine`.
        for row in &mut profile_rows {
            let bkey = row.record.bucket_key.clone();
            for c in &mut row.record.constraints {
                if let QuotaConstraint::RollingBudget {
                    id, burn_pct_per_hr, eta_to_exhaust_ms, ..
                } = c {
                    if let Some(list) = by_constraint.get(&(bkey.clone(), id.clone())) {
                        let _ = apply_reset_epoch_burn(c, list, now_ms);
                    } else {
                        *burn_pct_per_hr = None;
                        *eta_to_exhaust_ms = None;
                    }
                }
            }
        }
        if let Ok(target) = impromptu_telemetry::telemetry_store(&m.store) {
            let mut profiles: Vec<_> = profile_rows.iter().map(|r| r.record.clone()).collect();
            let _ = impromptu_telemetry::overlay_local_mine_from_rollups(&target, &mut profiles, now_ms);
            for (row, hydrated) in profile_rows.iter_mut().zip(profiles) {
                row.record = hydrated;
            }
        }
    } else if !p.slots_only {
        hydrate_profile_rows_readonly(
            cfg, &m.store, &m.store_path, &mut profile_rows, None, false, now_ms,
        )?;
    }
    let mut snapshot_vals = Vec::new();
    for (_, mut list) in by_constraint {
        list.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
        for s in downsample_constraint_snapshots(list, per_series_cap) {
            snapshot_vals.push(snapshot_to_compact_json(s));
        }
    }
    snapshot_vals.sort_by_key(|v| v.get("ts_ms").and_then(Value::as_i64).unwrap_or(0));
    let count_agents = crate::services::resolve_virtual_pool_agents(cfg, &m.store, &agents, &models, default_model.as_deref(), now_ms)?;
    let quota_profiles = enrich_sorted_quota_profiles(
        &profile_rows, &count_agents, &models, default_model.as_deref(), now_ms,
    );
    let trace_report = if p.slots_only {
        None
    } else {
        let agent_models = agent_model_map(&usage_agents);
        let model_lookup = ModelMetaLookup::from_models_and_profiles(&models, &quota_profiles);
        Some(query_usage_series(UsageQuery {
            store: &m.store, since_ms, until_ms: p.until_override, now_ms,
            is_all: p.win == QuotaWindow::WAll && p.since_override.is_none(),
            is_peak_hour: p.win == QuotaWindow::PeakHour,
            fixed_step_ms: p.win.fixed_step_ms(),
            endpoint_filter: p.endpoint, bucket_filter: p.bucket, agent_filter: p.agent,
            model_filter: p.model, slot_filter: p.slot, query_filter: p.query,
            group_by: p.group_by, group_focus: p.focus, rank_by: p.rank_by,
            fallback_earliest_ms: earliest_sample_ms,
            agent_models: &agent_models, model_lookup: &model_lookup,
        })?)
    };
    let typed_profiles: Vec<_> = profile_rows.iter().map(|r| r.record.clone()).collect();
    let empty_summary = json!({});
    let mut rollups = build_slot_and_endpoint_rollups_with_profiles(
        &models, trace_report.as_ref().map_or(&empty_summary, |t| &t.summary),
        &typed_profiles, p.endpoint,
    );
    if let Some(obs) = cached_obs.as_ref() {
        for sr in &mut rollups.slot_rollups {
            let Some(sid) = sr.get("slot_id").and_then(Value::as_str).map(str::to_string)
            else { continue; };
            let Some(full_sr) = obs.slot_rollups.iter()
                .find(|r| r.get("slot_id").and_then(Value::as_str) == Some(sid.as_str()))
            else { continue; };
            if let Some(obj) = sr.as_object_mut() {
                for key in ["guardrail_bounds", "slot_telemetry"] {
                    if let Some(v) = full_sr.get(key) {
                        obj.insert(key.into(), v.clone());
                    }
                }
                if obj.get("source_links").and_then(Value::as_array).is_none_or(Vec::is_empty) {
                    if let Some(links) = full_sr.get("source_links") {
                        obj.insert("source_links".into(), links.clone());
                    }
                }
            }
        }
    }
    for sr in &mut rollups.slot_rollups {
        compact_slot_rollup_for_series(sr, trace_report.is_none());
    }
    let Some(trace_report) = trace_report else {
        return Ok(json!({
            "ok": true, "slots_only": true, "store_id": m.store_id, "window": p.win.as_str(),
            "since_ms": since_ms, "until_ms": p.until_override, "now_ms": now_ms,
            "bucket": p.bucket, "quota_profiles": quota_profiles,
            "quota_snapshots": snapshot_vals, "slot_rollups": rollups.slot_rollups,
        }));
    };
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
        "quota_profiles": quota_profiles, "quota_snapshots": snapshot_vals,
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

/// Strips redundant `slot_rollups` fields unread by `plugins/models/ui/quota_model.ts`
/// (`slotRollupHistoryRow`, `parsePoint5m`, `parseSeries1h`) while preserving full-route
/// reconciliation summaries (`mine_*`, `by_endpoint`, `variant_breakdown`) when `!slots_only`.
fn compact_slot_rollup_for_series(sr: &mut Value, slots_only: bool) {
    let Some(obj) = sr.as_object_mut() else { return; };
    if slots_only {
        obj.retain(|k, _| matches!(k.as_str(), "slot_id" | "guardrail_bounds" | "slot_telemetry" | "source_links"));
    } else if obj.get("guardrail_bounds").and_then(|g| g.get("series_24h")).and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        if let Some(gr) = obj.get_mut("guardrail").and_then(Value::as_object_mut) {
            gr.remove("series24h");
        }
    }
    if let Some(pts) = obj.get_mut("guardrail_bounds").and_then(|g| g.get_mut("series_24h")).and_then(Value::as_array_mut) {
        for pt in pts.iter_mut().filter_map(Value::as_object_mut) {
            pt.retain(|k, v| {
                !(v.is_null()
                    || matches!(k.as_str(), "qps_share" | "input_tps_share" | "uncached_input_tps_share" | "output_tps_share")
                    || (v.as_bool() == Some(false) && matches!(k.as_str(), "endpoint_overloaded" | "volume_floor_met" | "would_trigger")))
            });
        }
    }
    if let Some(pts) = obj.get_mut("slot_telemetry").and_then(|s| s.get_mut("series_7d")).and_then(Value::as_array_mut) {
        for pt in pts.iter_mut().filter_map(Value::as_object_mut) {
            let has_unc = ["user_tokens_uncached_in", "mineUncachedIn", "user_uncached_in"]
                .iter()
                .any(|k| pt.get(*k).is_some_and(|v| !v.is_null()));
            pt.retain(|k, v| {
                !(v.is_null()
                    || matches!(
                        k.as_str(),
                        "user_total_tokens" | "pool_total_tokens" | "pool_smeared_compute_units"
                            | "pool_admitted_compute_units" | "pool_backend_generated_tokens" | "pool_ttft_mean_ms"
                    )
                    || (has_unc && matches!(k.as_str(), "user_tokens_cached" | "mineTokensCached")))
            });
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OwnedUsageQueryParams {
    pub include_series: bool,
    pub slots_only: bool,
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
            slots_only: false,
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
            slots_only: self.slots_only,
        }
    }

    pub(crate) fn cache_key(&self, m: &MountedStore) -> crate::services::UsageQueryCacheKey {
        crate::services::UsageQueryCacheKey {
            store_path: m.store_path.clone(),
            store_id: m.store_id.clone(),
            include_series: self.include_series,
            slots_only: self.slots_only,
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
    // Capture after `query_silent_usage_marker` (which opens sibling `telemetry.db`) and strictly
    // before reading so a concurrent `ingest_usage` cannot tag a stale body with the new stamp.
    let tel_stamp = crate::services::telemetry_db_stamp(&m.store_path);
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
            (db_stamp, tel_stamp),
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
