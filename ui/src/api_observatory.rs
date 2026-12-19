//! Thin UI projection & SWR cache wrapper for model observatory telemetry, quota history,
//! and switch-plan enrichment. Pure usage ingestion, query AST, rollups, and aggregation
//! live in `impromptu_telemetry`.

use crate::api::QuotaWindow;
use crate::multistore::MountedStore;
use crate::services::ObservatoryCacheEntry;
use crate::ServerConfig;
use impromptu_models::{
    compute_burn_pct_per_hr_1h, effective_model_health, list_quota_buckets, query_quota_history,
    QuotaBucket, QuotaSample,
};
use impromptu_store::{Store, VersionedRow};
use impromptu_swarm::{actor_to_ui_json, agent_list, is_roster_visible_actor};
use impromptu_telemetry::query::model_bucket_key;
pub(crate) use impromptu_telemetry::query::{ModelMetaLookup, UsageGroupBy};
use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups_with_buckets;
use impromptu_telemetry::views::{
    agent_effective_model, agent_model_map, round4, summarize_store_usage, StoreUsageQuery,
    DEFAULT_USAGE_WINDOW_MS,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Instant;

const BOUNDED_BURN_LOOKBACK_MS: i64 = 60 * 60 * 1000;
const LOW_HEADROOM_THRESHOLD: f64 = 0.15;
const CRITICAL_HEADROOM_THRESHOLD: f64 = 0.05;
const HEALTHY_ALT_HEADROOM: f64 = 0.50;
const MAX_ETA_EXHAUST_MS: i64 = 365 * 24 * 60 * 60 * 1000;

fn find_model_entry<'a>(models: &'a [Value], needle: &str) -> Option<&'a Value> {
    let matches_alias = |m: &&Value| {
        m.get("aliases")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some(needle)))
            || m.get("meta")
                .and_then(|meta| meta.get("aliases"))
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some(needle)))
    };
    models
        .iter()
        .find(|m| {
            m.get("id").and_then(Value::as_str) == Some(needle)
                || m.get("slug").and_then(Value::as_str) == Some(needle)
        })
        .or_else(|| models.iter().find(matches_alias))
        .or_else(|| {
            models
                .iter()
                .find(|m| m.get("display_name").and_then(Value::as_str) == Some(needle))
        })
}

fn model_is_healthy(m: &Value, now_ms: i64) -> bool {
    let avail = m.get("available").and_then(Value::as_bool).unwrap_or(true);
    let status = m.get("status").and_then(Value::as_str).unwrap_or("");
    let cooldown = m.get("cooldown_until").and_then(Value::as_i64);
    effective_model_health(status, avail, cooldown, now_ms).is_healthy()
}

fn round_pct(fraction: Option<f64>) -> Option<f64> {
    fraction.map(|f| (f.clamp(0.0, 1.0) * 1000.0).round() / 10.0)
}

fn compute_burn_pct_per_hr(samples: &[QuotaSample], now_ms: i64) -> Option<f64> {
    compute_burn_pct_per_hr_1h(samples, now_ms)
}

fn compute_eta_exhaust_ms(
    no_limit: bool,
    rem_pct: Option<f64>,
    burn_pct_per_hr: Option<f64>,
    delta_pct: Option<f64>,
) -> Option<i64> {
    if no_limit {
        return None;
    }
    let rp = rem_pct?;
    let rate = burn_pct_per_hr.and_then(|r| {
        if r > 0.001 {
            Some(r)
        } else if r < -0.001 && delta_pct.is_some_and(|d| d < 0.0) {
            Some(r.abs())
        } else {
            None
        }
    })?;
    Some(if rp <= 0.0 { 0 } else { (((rp / rate) * 3_600_000.0).round() as i64).min(MAX_ETA_EXHAUST_MS) })
}

fn enrich_quota_bucket(
    row: &VersionedRow<QuotaBucket>,
    active_counts: &HashMap<String, usize>,
    assigned_counts: &HashMap<String, usize>,
    derived_burn: Option<f64>,
    prefer_derived: bool,
    now_ms: i64,
) -> Value {
    let b = &row.record;
    let rem_pct = if b.no_limit { Some(100.0) } else { round_pct(b.remaining_fraction) };
    let used_pct = rem_pct.map(|p| ((100.0 - p) * 10.0).round() / 10.0);
    let used_units_est = match (b.capacity, b.remaining_units_est) {
        (Some(cap), Some(rem)) => Some((cap - rem).max(0.0)),
        _ => None,
    };
    let is_stale = now_ms.saturating_sub(b.updated_ms) > impromptu_models::QUOTA_BURN_WINDOW_MS;
    let burn_pct_per_hr = if b.no_limit {
        None
    } else if prefer_derived || is_stale {
        derived_burn
    } else {
        match b.burn_pct_per_hr {
            Some(r) if r >= 0.0 => Some(r),
            Some(neg) => derived_burn.or_else(|| Some((-neg).max(0.0))),
            None => derived_burn,
        }
    };
    let eta_exhaust_ms = compute_eta_exhaust_ms(b.no_limit, rem_pct, burn_pct_per_hr, b.delta_pct);
    json!({
        "bucket_key": b.bucket_key, "provider": b.provider, "surface": b.surface,
        "rollup_group": b.rollup_group,
        "bucket_id": b.bucket_id, "display_name": b.display_name, "sharing_scope": b.sharing_scope,
        "capacity": b.capacity, "capacity_unit": b.capacity_unit, "window": b.window, "no_limit": b.no_limit,
        "remaining_fraction": b.remaining_fraction, "remaining_pct": rem_pct, "used_pct": used_pct,
        "remaining_units_est": b.remaining_units_est, "used_units_est": used_units_est,
        "reset_time_ms": b.reset_time_ms, "reset_in_ms": b.reset_time_ms.map(|ts| (ts - now_ms).max(0)),
        "burn_pct_per_hr": burn_pct_per_hr, "eta_exhaust_ms": eta_exhaust_ms, "delta_pct": b.delta_pct,
        "active_agents_count": active_counts.get(&b.bucket_key).copied().unwrap_or(0),
        "assigned_agents_count": assigned_counts.get(&b.bucket_key).copied().unwrap_or(0),
        "meta": b.meta, "updated_ms": b.updated_ms, "updated_at": row.updated_at, "version": row.version,
    })
}

struct SwitchCandidate<'a> {
    score: (u8, i64, u8, u8),
    model: &'a Value,
    bucket: Option<&'a QuotaBucket>,
    headroom_pct: Option<f64>,
}

fn pick_switch_candidate<'a>(
    cur_model_name: &str,
    cur_provider: Option<&str>,
    cur_fraction: Option<f64>,
    models: &'a [Value],
    bucket_by_key: &HashMap<String, &'a QuotaBucket>,
    now_ms: i64,
) -> Option<(&'a Value, Option<&'a QuotaBucket>, Option<f64>)> {
    let mut best: Option<SwitchCandidate<'a>> = None;
    for cand in models {
        let cand_id = cand
            .get("slug")
            .and_then(Value::as_str)
            .or_else(|| cand.get("id").and_then(Value::as_str))
            .unwrap_or("");
        let is_low = cand.get("status").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("low"));
        if cand_id.is_empty() || cand_id == cur_model_name || is_low || !model_is_healthy(cand, now_ms) {
            continue;
        }
        let bkey = model_bucket_key(cand);
        let bucket = bkey.as_deref().and_then(|k| bucket_by_key.get(k).copied());
        let (no_limit, rem_frac) = match bucket {
            Some(b) if b.no_limit => (true, Some(1.0)),
            Some(b) => (false, b.remaining_fraction),
            None => (false, None),
        };
        if !no_limit {
            if let Some(f) = rem_frac {
                if (f < HEALTHY_ALT_HEADROOM && cur_fraction.is_some_and(|cf| f <= cf + 0.15))
                    || f <= LOW_HEADROOM_THRESHOLD
                {
                    continue;
                }
            }
        }
        let status_live = u8::from(
            cand.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("live")),
        );
        let headroom_bps =
            if no_limit { 10_000 } else { (rem_frac.unwrap_or(0.5) * 10_000.0).round() as i64 };
        let in_cfg = u8::from(
            cand.get("in_config")
                .and_then(Value::as_bool)
                .or_else(|| {
                    cand.get("meta").and_then(|m| m.get("in_config")).and_then(Value::as_bool)
                })
                .unwrap_or(true),
        );
        let same_prov = u8::from(
            cur_provider.is_some() && cand.get("provider").and_then(Value::as_str) == cur_provider,
        );
        let score = (status_live, headroom_bps, in_cfg, same_prov);
        if best.as_ref().is_none_or(|b| score > b.score) {
            best = Some(SwitchCandidate {
                score,
                model: cand,
                bucket,
                headroom_pct: round_pct(rem_frac),
            });
        }
    }
    best.map(|c| (c.model, c.bucket, c.headroom_pct))
}

#[derive(Serialize)]
struct SwitchRecommendation {
    #[serde(skip_serializing_if = "Option::is_none")]
    store_id: Option<String>,
    agent_id: String,
    current_model: String,
    current_bucket: Option<String>,
    current_headroom_pct: Option<f64>,
    reason: String,
    severity: &'static str,
    recommended_model: Option<String>,
    recommended_bucket: Option<String>,
    recommended_headroom_pct: Option<f64>,
}

pub(crate) fn build_switch_plan(
    agents: &[Value],
    models: &[Value],
    bucket_rows: &[VersionedRow<QuotaBucket>],
    now_ms: i64,
) -> Vec<Value> {
    let bucket_by_key: HashMap<String, &QuotaBucket> =
        bucket_rows.iter().map(|r| (r.record.bucket_key.clone(), &r.record)).collect();
    let bucket_by_id: HashMap<String, &QuotaBucket> =
        bucket_rows.iter().map(|r| (r.record.bucket_id.clone(), &r.record)).collect();

    let mut recs = Vec::new();
    for agent in agents {
        let Some(agent_id) = agent.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(cur_model_name) = agent_effective_model(agent) else {
            continue;
        };
        let cur_entry = find_model_entry(models, &cur_model_name);
        let cur_bucket_key = cur_entry.and_then(model_bucket_key);
        let cur_bucket = cur_bucket_key
            .as_deref()
            .and_then(|k| bucket_by_key.get(k).or_else(|| bucket_by_id.get(k)))
            .copied();

        let is_unavailable = cur_entry.is_some_and(|m| !model_is_healthy(m, now_ms));
        let recent_429 = agent
            .get("meta")
            .and_then(|m| m.get("recent_429_count"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cur_frac =
            cur_bucket.and_then(|b| if b.no_limit { Some(1.0) } else { b.remaining_fraction });
        let status_low = cur_entry
            .and_then(|m| m.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("low"));
        let low_headroom = status_low
            || (cur_bucket.is_some_and(|b| !b.no_limit)
                && cur_frac.is_some_and(|f| f <= LOW_HEADROOM_THRESHOLD));

        if !is_unavailable && recent_429 == 0 && !low_headroom {
            continue;
        }

        let mut reasons = Vec::new();
        if is_unavailable {
            let status = cur_entry
                .and_then(|m| m.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("unavailable");
            reasons.push(format!("model status is {status}"));
        }
        if recent_429 > 0 {
            reasons.push(format!("{recent_429} recent 429 rate-limit error(s)"));
        }
        if low_headroom {
            let pct = round_pct(cur_frac).unwrap_or(0.0);
            reasons.push(format!("bucket headroom {pct:.1}%"));
        }

        let severity = if is_unavailable
            || recent_429 > 0
            || cur_frac.is_some_and(|f| f <= CRITICAL_HEADROOM_THRESHOLD)
        {
            "P0"
        } else {
            "P1"
        };

        let cur_provider = cur_entry.and_then(|m| m.get("provider")).and_then(Value::as_str);
        let alt = pick_switch_candidate(
            &cur_model_name,
            cur_provider,
            cur_frac,
            models,
            &bucket_by_key,
            now_ms,
        );
        let (rec_model, rec_bucket, rec_pct) = match alt {
            Some((m, b, pct)) => (
                m.get("slug")
                    .and_then(Value::as_str)
                    .or_else(|| m.get("id").and_then(Value::as_str))
                    .map(str::to_string),
                b.map(|bk| bk.bucket_key.clone()),
                pct,
            ),
            None => (None, None, None),
        };

        let rec = SwitchRecommendation {
            store_id: agent.get("store_id").and_then(Value::as_str).map(str::to_string),
            agent_id: agent_id.to_string(),
            current_model: cur_model_name,
            current_bucket: cur_bucket.map(|b| b.bucket_key.clone()).or(cur_bucket_key),
            current_headroom_pct: round_pct(cur_frac),
            reason: reasons.join("; "),
            severity,
            recommended_model: rec_model,
            recommended_bucket: rec_bucket,
            recommended_headroom_pct: rec_pct,
        };
        if let Ok(v) = serde_json::to_value(rec) {
            recs.push(v);
        }
    }
    recs
}

fn count_bucket_agents(
    agents: &[Value],
    models: &[Value],
) -> (HashMap<String, usize>, HashMap<String, usize>) {
    let (mut active_counts, mut assigned_counts) = (HashMap::new(), HashMap::new());
    for agent in agents {
        let Some(model_name) = agent_effective_model(agent) else { continue; };
        let Some(bkey) = find_model_entry(models, &model_name).and_then(model_bucket_key) else {
            continue;
        };
        *assigned_counts.entry(bkey.clone()).or_insert(0) += 1;
        if agent.get("online").and_then(Value::as_bool).unwrap_or(false) {
            *active_counts.entry(bkey).or_insert(0) += 1;
        }
    }
    (active_counts, assigned_counts)
}

fn resolve_missing_bucket_burns(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    bucket_rows: &[VersionedRow<QuotaBucket>],
    now_ms: i64,
) -> Result<HashMap<String, Option<f64>>, String> {
    let missing: Vec<&str> = bucket_rows
        .iter()
        .filter(|r| {
            !r.record.no_limit
                && (r.record.burn_pct_per_hr.is_none_or(|v| v < 0.0)
                    || now_ms.saturating_sub(r.record.updated_ms)
                        > impromptu_models::QUOTA_BURN_WINDOW_MS)
        })
        .map(|r| r.record.bucket_key.as_str())
        .collect();
    if missing.is_empty() {
        return Ok(HashMap::new());
    }
    let mut burn_map =
        cfg.caches.as_ref().map(|c| c.0.snapshot_burn_map(store_path)).unwrap_or_default();
    let floor = (now_ms - BOUNDED_BURN_LOOKBACK_MS).max(0);
    let since_ms = if missing.iter().any(|k| !burn_map.contains_key(*k)) {
        floor
    } else {
        missing
            .iter()
            .filter_map(|k| burn_map.get(*k))
            .map(|b| b.last_sample_ts_ms.unwrap_or(b.checked_at_ms))
            .min()
            .unwrap_or(now_ms)
            .saturating_sub(60_000)
            .max(floor)
    };
    let mut new_samples = query_quota_history(store, None, since_ms, None)?;
    new_samples.sort_by_key(|s| s.ts_ms);
    for s in &new_samples {
        if let Some(frac) = s.remaining_fraction {
            burn_map.entry(s.bucket_key.clone()).or_default().push_sample(s.ts_ms, frac);
        }
    }
    for k in &missing {
        burn_map.entry((*k).to_string()).or_default().checked_at_ms = now_ms;
    }
    let out = missing
        .iter()
        .map(|k| ((*k).to_string(), burn_map.get(*k).and_then(|b| b.burn_pct_per_hr_at(now_ms))))
        .collect();
    if let Some(ref c) = cfg.caches {
        c.0.store_burn_map(store_path, burn_map);
    }
    Ok(out)
}

fn enrich_sorted_quota_buckets(
    bucket_rows: &[VersionedRow<QuotaBucket>],
    agents: &[Value],
    models: &[Value],
    derived_burns: &HashMap<String, Option<f64>>,
    prefer_derived: bool,
    now_ms: i64,
) -> Vec<Value> {
    let (active_counts, assigned_counts) = count_bucket_agents(agents, models);
    let mut enriched: Vec<(usize, f64, String, Value)> = bucket_rows
        .iter()
        .map(|row| {
            let active = active_counts.get(&row.record.bucket_key).copied().unwrap_or(0);
            let rem =
                if row.record.no_limit { 1.0 } else { row.record.remaining_fraction.unwrap_or(0.0) };
            let burn = derived_burns.get(&row.record.bucket_key).copied().flatten();
            let val = enrich_quota_bucket(
                row,
                &active_counts,
                &assigned_counts,
                burn,
                prefer_derived,
                now_ms,
            );
            (active, rem, row.record.bucket_key.clone(), val)
        })
        .collect();
    enriched.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)).then_with(|| a.2.cmp(&b.2))
    });
    enriched.into_iter().map(|e| e.3).collect()
}

fn hash_str_map(h: &mut std::collections::hash_map::DefaultHasher, m: &HashMap<String, String>) {
    use std::hash::Hash;
    let mut pairs: Vec<(&str, &str)> = m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.sort_unstable();
    pairs.hash(h);
}

fn usage_summary_meta_digest(
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    store_working: &HashMap<String, bool>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    hash_str_map(&mut h, agent_models);
    hash_str_map(&mut h, &model_lookup.slots);
    hash_str_map(&mut h, &model_lookup.buckets);
    hash_str_map(&mut h, &model_lookup.model_regimes);
    hash_str_map(&mut h, &model_lookup.bucket_regimes);
    let mut working: Vec<(&str, bool)> =
        store_working.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    working.sort_unstable();
    working.hash(&mut h);
    h.finish()
}

pub(crate) fn get_or_refresh_observatory_snapshot(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    now_ms: i64,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    if let Some(snap) = cfg.caches.as_ref().and_then(|c| c.0.try_get_observatory(store, store_path)) {
        return Ok(snap);
    }
    let flight = cfg.caches.as_ref().map(|c| c.0.observatory_flight_lock(store_path));
    let _flight_guard = flight.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(snap) = cfg.caches.as_ref().and_then(|c| c.0.try_get_observatory(store, store_path)) {
        return Ok(snap);
    }
    // Snapshot file stamps BEFORE `head_seq` and queries so concurrent writes during a scan cannot
    // be pinned as already reflected in the cached entry.
    let db_stamp = crate::services::db_file_stamp(store_path);
    let tel_stamp = crate::services::telemetry_db_stamp(store_path);
    let head_seq = store.head_seq().unwrap_or(0);
    let mut cat = crate::load_ui_models(cfg, store, store_path, now_ms)?;
    let (agents, usage_agents): (Cow<'_, [Value]>, Cow<'_, [Value]>) = match agents_opt {
        Some(a) => {
            let all = agent_list(store, None, None)?;
            let all_json: Vec<Value> =
                all.iter().map(|row| actor_to_ui_json(row, cfg.stale_after_secs, now_ms).3).collect();
            (Cow::Borrowed(a), Cow::Owned(all_json))
        }
        None => {
            let all = agent_list(store, None, None)?;
            let mut roster = Vec::with_capacity(all.len());
            let mut all_json = Vec::with_capacity(all.len());
            for row in &all {
                let val = actor_to_ui_json(row, cfg.stale_after_secs, now_ms).3;
                if is_roster_visible_actor(row, cfg.stale_after_secs, now_ms) {
                    roster.push(val.clone());
                }
                all_json.push(val);
            }
            (Cow::Owned(roster), Cow::Owned(all_json))
        }
    };
    let bucket_rows = list_quota_buckets(store)?;
    let derived_burns = resolve_missing_bucket_burns(cfg, store, store_path, &bucket_rows, now_ms)?;
    let quota_buckets = enrich_sorted_quota_buckets(
        &bucket_rows,
        &agents,
        &cat.models,
        &derived_burns,
        false,
        now_ms,
    );
    let switch_plan = build_switch_plan(&agents, &cat.models, &bucket_rows, now_ms);
    let since_ms = (now_ms - DEFAULT_USAGE_WINDOW_MS).max(0);
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_buckets(&cat.models, &quota_buckets);
    let meta_digest = if tel_stamp.is_some() && cfg.caches.is_some() {
        let working = impromptu_telemetry::views::live_store_agent_working(store, now_ms);
        Some(usage_summary_meta_digest(&agent_models, &model_lookup, &working))
    } else {
        None
    };
    let cached_usage = meta_digest.and_then(|digest| {
        cfg.caches.as_ref()?.0.try_get_usage_summary(store_path, tel_stamp, digest, now_ms)
    });
    let usage_summary = match cached_usage {
        Some(summary) => summary,
        None => {
            let usage = summarize_store_usage(StoreUsageQuery {
                store, since_ms, until_ms: None, now_ms, is_all: false, fixed_step_ms: None,
                endpoint_filter: None, bucket_filter: None, agent_filter: None, model_filter: None,
                slot_filter: None, query_filter: None, group_by: None, group_focus: None, rank_by: None,
                fallback_earliest_ms: None, agent_models: &agent_models, model_lookup: &model_lookup,
                include_series: false,
            })?;
            if let Some(ref cache) = cfg.caches {
                #[cfg(test)]
                cache.0.usage_scans.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(digest) = meta_digest {
                    cache.0.put_usage_summary(
                        store_path,
                        tel_stamp,
                        digest,
                        now_ms,
                        usage.summary.clone(),
                    );
                }
            }
            usage.summary
        }
    };
    let rollups = build_slot_and_endpoint_rollups_with_buckets(
        &cat.models,
        &usage_summary,
        &quota_buckets,
        None,
    );
    let slim_slot_rollups = rollups
        .slot_rollups
        .iter()
        .map(|item| {
            let mut cloned = item.clone();
            if let Some(gb) = cloned.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
                inject_guardrail_totals_24h(gb);
                gb.remove("series_24h");
            }
            if let Some(st) = cloned.get_mut("slot_telemetry").and_then(Value::as_object_mut) {
                st.remove("series_7d");
            }
            cloned
        })
        .collect();
    // Strip heavy time-series arrays (`guardrail_bounds.series_24h` and
    // `slot_telemetry.series_7d`) from cached `models` after precomputing `totals_24h` so
    // `/api/models` keeps model detail fields (`source_links`, `slot_telemetry`, `aggregate_samples`)
    // without duplicating 24h/7d arrays across every variant, while `/api/state` receives
    // `slim_models` (stripping those per-model detail sub-objects already absent from first render).
    for m in &mut cat.models {
        if let Some(gb) = m.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
            inject_guardrail_totals_24h(gb);
            gb.remove("series_24h");
        }
        if let Some(st) = m.get_mut("slot_telemetry").and_then(Value::as_object_mut) {
            st.remove("series_7d");
        }
    }
    let slim_models = cat.models.iter().map(slim_model_for_state).collect();
    let entry = std::sync::Arc::new(ObservatoryCacheEntry {
        cached_at: Instant::now(),
        models: cat.models,
        slim_models,
        default_model: cat.default_model,
        quota_buckets,
        bucket_rows,
        switch_plan,
        usage_summary,
        slot_rollups: rollups.slot_rollups,
        slim_slot_rollups,
        endpoint_rollups: rollups.endpoint_rollups,
        mine_usage_summary: rollups.mine_usage_summary,
        models_json_bytes: std::sync::OnceLock::new(),
    });
    if let Some(ref cache) = cfg.caches {
        cache.0.put_observatory_with_stamps(
            store_path,
            head_seq,
            db_stamp,
            tel_stamp,
            std::sync::Arc::clone(&entry),
        );
    }
    Ok(entry)
}

/// Stale-while-revalidate Observatory lookup for `/api/state`: returns the cached snapshot
/// immediately whenever `models`/`quota_buckets` haven't changed, triggering at most one
/// background refresh when TTL elapses or usage/quota/agent activity ticked.
pub(crate) fn get_or_refresh_observatory_snapshot_swr(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    now_ms: i64,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    let cur_seq = store.head_seq()?;
    get_or_refresh_observatory_snapshot_swr_at(cfg, store, store_path, agents_opt, cur_seq, now_ms)
}

pub(crate) fn get_or_refresh_observatory_snapshot_swr_at(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    cur_seq: u64,
    now_ms: i64,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    if let Some(ref cache) = cfg.caches {
        let (cached, needs_bg) = cache.0.try_get_observatory_swr_at(store, store_path, cur_seq);
        if let Some(snap) = cached {
            if needs_bg {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    if let Some(_refresh_guard) = cache.0.begin_observatory_refresh(store_path) {
                        let cfg_c = cfg.clone();
                        let store_c = store.clone();
                        let path_c = store_path.to_path_buf();
                        let cache_c = std::sync::Arc::clone(&cache.0);
                        handle.spawn_blocking(move || {
                            let _guard = _refresh_guard;
                            let bg_store = cache_c.background_store(&cfg_c, &store_c, &path_c);
                            if get_or_refresh_observatory_snapshot(
                                &cfg_c,
                                &bg_store,
                                &path_c,
                                None,
                                impromptu_store::epoch_now_ms(),
                            )
                            .is_err()
                            {
                                cache_c.drop_background_store(&path_c);
                            }
                        });
                    }
                }
            }
            return Ok(snap);
        }
    }
    get_or_refresh_observatory_snapshot(cfg, store, store_path, agents_opt, now_ms)
}

pub(crate) fn slim_model_for_state(m: &Value) -> Value {
    let mut cloned = m.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.remove("slot_telemetry");
        obj.remove("source_links");
        obj.remove("aggregate_samples");
        if let Some(gb) = obj.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
            inject_guardrail_totals_24h(gb);
            gb.remove("series_24h");
            gb.remove("source_links");
        }
    }
    cloned
}

fn inject_guardrail_totals_24h(gb: &mut serde_json::Map<String, Value>) {
    if gb.contains_key("totals_24h")
        || gb.get("endpoint_source").and_then(Value::as_str) == Some("unavailable")
    {
        return;
    }
    let Some(series) = gb.get("series_24h").and_then(Value::as_array) else {
        return;
    };
    if series.is_empty() {
        return;
    }
    let ws = gb
        .get("window_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 1.0)
        .unwrap_or(300.0);
    let mut reqs_24h = 0.0_f64;
    let mut tokens_24h = 0.0_f64;
    let mut uncached_24h = 0.0_f64;
    let mut has_uncached = false;
    for pt in series {
        let qps = pt.get("endpoint_qps").and_then(Value::as_f64).unwrap_or(0.0);
        let in_tps = pt.get("endpoint_input_tps").and_then(Value::as_f64).unwrap_or(0.0);
        let out_tps = pt.get("endpoint_output_tps").and_then(Value::as_f64).unwrap_or(0.0);
        reqs_24h += qps * ws;
        tokens_24h += (in_tps + out_tps) * ws;
        if let Some(uncached_in) = pt.get("endpoint_uncached_input_tps").and_then(Value::as_f64) {
            has_uncached = true;
            uncached_24h += (uncached_in + out_tps) * ws;
        }
    }
    gb.insert(
        "totals_24h".into(),
        json!({
            "reqs_24h": reqs_24h.round() as i64,
            "tokens_24h": tokens_24h.round() as i64,
            "non_cached_tokens_24h": has_uncached.then(|| uncached_24h.round() as i64),
        }),
    );
}

pub(crate) struct QuotaHistoryParams<'a> {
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

pub(crate) fn collect_quota_history_json(
    cfg: &ServerConfig,
    m: &MountedStore,
    p: &QuotaHistoryParams<'_>,
    now_ms: i64,
) -> Result<Value, String> {
    let since_ms = p.since_override.map(|s| s.max(0))
        .unwrap_or_else(|| p.win.duration_ms().map_or(0, |d| (now_ms - d).max(0)));
    let raw_samples = query_quota_history(&m.store, p.bucket, since_ms, None)?;
    let earliest_sample_ms = raw_samples.iter().map(|s| s.ts_ms).min();
    let mut by_bucket: BTreeMap<String, Vec<QuotaSample>> = BTreeMap::new();
    for s in raw_samples { by_bucket.entry(s.bucket_key.clone()).or_default().push(s); }
    let per_bucket_cap = if p.bucket.is_some() { 180 } else { (1200 / by_bucket.len().max(1)).clamp(60, 140) };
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
    let all_agents = agent_list(&m.store, None, None)?;
    let mut agents = Vec::with_capacity(all_agents.len());
    let mut usage_agents = Vec::with_capacity(all_agents.len());
    for r in &all_agents {
        let val = actor_to_ui_json(r, cfg.stale_after_secs, now_ms).3;
        if is_roster_visible_actor(r, cfg.stale_after_secs, now_ms) {
            agents.push(val.clone());
        }
        usage_agents.push(val);
    }
    // Reuse warm Observatory models & bucket_rows when cached to avoid 2 redundant Store scans
    // on quota-history cold misses.
    let cached_obs = cfg
        .caches
        .as_ref()
        .and_then(|c| c.0.try_get_observatory(&m.store, &m.store_path));
    let models = match cached_obs.as_ref() {
        Some(obs) => obs.models.clone(),
        None => crate::load_ui_models(cfg, &m.store, &m.store_path, now_ms)?.models,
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
        &derived_burns,
        prefer_derived,
        now_ms,
    );
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_buckets(&models, &quota_buckets);
    let trace_report = summarize_store_usage(StoreUsageQuery {
        store: &m.store, since_ms, until_ms: p.until_override, now_ms, is_all: p.win == QuotaWindow::WAll,
        fixed_step_ms: p.win.fixed_step_ms(), endpoint_filter: p.endpoint, bucket_filter: p.bucket,
        agent_filter: p.agent, model_filter: p.model, slot_filter: p.slot, query_filter: p.query,
        group_by: p.group_by, group_focus: p.focus, rank_by: p.rank_by, fallback_earliest_ms: earliest_sample_ms,
        agent_models: &agent_models, model_lookup: &model_lookup, include_series: true,
    })?;
    let mut rollups = build_slot_and_endpoint_rollups_with_buckets(
        &models,
        &trace_report.summary,
        &quota_buckets,
        p.endpoint,
    );
    // `cached_obs.models` strips heavy series_24h / series_7d arrays to keep /api/state and
    // /api/models slim; rehydrate those series from `cached_obs.slot_rollups` here so
    // `/api/quota/history` always returns the full time-series payloads without an extra Store read.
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
        "window_ms": trace_report.window_ms, "step_ms": trace_report.step_ms,
        "since_ms": since_ms, "until_ms": p.until_override, "now_ms": now_ms,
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
pub(crate) struct OwnedQuotaHistoryParams {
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

impl OwnedQuotaHistoryParams {
    pub(crate) fn default_24h() -> Self {
        Self {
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

    pub(crate) fn as_borrowed(&self) -> QuotaHistoryParams<'_> {
        QuotaHistoryParams {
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

    pub(crate) fn cache_key(&self, m: &MountedStore) -> crate::services::QuotaHistoryCacheKey {
        crate::services::QuotaHistoryCacheKey {
            store_path: m.store_path.clone(),
            store_id: m.store_id.clone(),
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

fn build_and_cache_quota_history_bytes(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &OwnedQuotaHistoryParams,
    now_ms: i64,
) -> Result<axum::body::Bytes, String> {
    // Snapshot head_seq, db_stamp, and silent_marker BEFORE querying so a concurrent silent
    // WAL write during collect_quota_history_json cannot be pinned as matching the pre-write body.
    let head_seq = m.store.head_seq().unwrap_or(0);
    let db_stamp = crate::services::db_file_stamp(&m.store_path);
    let silent_marker = crate::services::query_silent_usage_marker(&m.store);
    let val = collect_quota_history_json(cfg, m, &params.as_borrowed(), now_ms)?;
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
        serde_json::to_vec(&val).map_err(|e| format!("serialize quota history: {e}"))?,
    );
    if let Some(ref cache) = cfg.caches {
        cache.0.put_quota_history(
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

/// Pre-serialized `Bytes` lookup for `/api/usage/history`: returns cached `Bytes` in `< 1 ms`
/// whenever `head_seq`/`db_stamp` haven't invalidated usage/quota/model/agent tables, spawning at
/// most one background SWR refresh when TTL elapses or a burst sync (`>= 512` events) occurred.
pub(crate) fn collect_quota_history_bytes_swr(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &OwnedQuotaHistoryParams,
    now_ms: i64,
) -> Result<axum::body::Bytes, String> {
    if let Some(ref cache) = cfg.caches {
        let key = params.cache_key(m);
        let (cached, needs_bg) = cache.0.try_get_quota_history_swr(&m.store, &key);
        if let Some(bytes) = cached {
            if needs_bg {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    if let Some(_refresh_guard) = cache.0.begin_quota_history_refresh(&key) {
                        let cfg_c = cfg.clone();
                        let mut m_c = m.clone();
                        let params_c = params.clone();
                        let cache_c = std::sync::Arc::clone(&cache.0);
                        handle.spawn_blocking(move || {
                            let _guard = _refresh_guard;
                            m_c.store =
                                cache_c.background_store(&cfg_c, &m_c.store, &m_c.store_path);
                            if build_and_cache_quota_history_bytes(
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
    build_and_cache_quota_history_bytes(cfg, m, params, now_ms)
}
