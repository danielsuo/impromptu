//! Latency-critical HTTP handler & pure in-memory projection for
//! `GET /api/flywheel/dashboard?window=<6h|24h|4d|7d>&executor=<all|id>&source=<all|id>`.
//!
//! Enforced by `verifiers/doctor.sh` (`*_hot.rs`): zero subprocesses, zero
//! blocking filesystem/network I/O, and zero unbounded/from-seq-0 Store scans.
//! All config parsing, Store pagination, and `EventsSince` indexing live in
//! [`crate::flywheel_index`] and run off the request path.

use crate::flywheel_index::{
    lookup_dashboard_swr, seed_dashboard_snapshot_bounded, spawn_flywheel_bg_refresh,
    store_encoded_dashboard, CanonicalItem, DashboardLookup, EncodedPayload, FlywheelBaseSnapshot,
    PipelineStage, STALE_SNAPSHOT_AFTER_MS,
};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::server::{blocking, build_json_etag_response, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_store::epoch_now_ms;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

const MAX_ACTIVE_ITEMS_RETURNED: usize = 250;
const ACTIVE_STAGE_COUNT: usize = PipelineStage::ACTIVE.len();
const FUNNEL_STAGE_COUNT: usize = PipelineStage::FUNNEL.len();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FlywheelWindow {
    H6,
    H24,
    D4,
    D7,
}

impl FlywheelWindow {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, String> {
        let s = raw.unwrap_or("24h").trim().to_ascii_lowercase();
        match s.as_str() {
            "" | "24h" => Ok(Self::H24),
            "6h" => Ok(Self::H6),
            "4d" => Ok(Self::D4),
            "7d" => Ok(Self::D7),
            other => Err(format!(
                "invalid window '{other}': expected one of 6h, 24h, 4d, 7d"
            )),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::H6 => "6h",
            Self::H24 => "24h",
            Self::D4 => "4d",
            Self::D7 => "7d",
        }
    }

    const fn duration_ms(self) -> i64 {
        match self {
            Self::H6 => 6 * 3_600_000,
            Self::H24 => 24 * 3_600_000,
            Self::D4 => 4 * 24 * 3_600_000,
            Self::D7 => 7 * 24 * 3_600_000,
        }
    }

    const fn pressure_bucket_ms(self) -> i64 {
        match self {
            Self::H6 => 10 * 60_000,
            Self::H24 => 30 * 60_000,
            Self::D4 => 2 * 3_600_000,
            Self::D7 => 4 * 3_600_000,
        }
    }

    const fn throughput_bucket_ms(self) -> i64 {
        match self {
            Self::H6 | Self::H24 => 3_600_000,
            Self::D4 => 2 * 3_600_000,
            Self::D7 => 4 * 3_600_000,
        }
    }
}

fn sanitize_filter_token(raw: Option<&str>, max_len: usize) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.eq_ignore_ascii_case("all") || s == "*" {
        return Ok(None);
    }
    if s.len() > max_len {
        return Err(format!("filter parameter exceeds {max_len} characters"));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
    {
        return Err(format!("invalid filter parameter '{s}'"));
    }
    Ok(Some(s.to_ascii_lowercase()))
}

fn percentile_ms(sorted: &[i64], p: f64) -> Option<i64> {
    match sorted.len() {
        0 => None,
        1 => Some(sorted[0]),
        n => {
            let idx = ((n - 1) as f64 * p).round() as usize;
            Some(sorted[idx.min(n - 1)])
        }
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn format_bucket_label(ts_ms: i64, window: FlywheelWindow) -> String {
    let secs = ts_ms.div_euclid(1000);
    let day_secs = secs.rem_euclid(86_400);
    let hh = day_secs / 3600;
    let mm = (day_secs % 3600) / 60;
    match window {
        FlywheelWindow::H6 | FlywheelWindow::H24 => format!("{hh:02}:{mm:02}"),
        FlywheelWindow::D4 | FlywheelWindow::D7 => {
            let days_since_epoch = secs.div_euclid(86_400);
            format!("D{} {hh:02}:00", days_since_epoch.rem_euclid(31) + 1)
        }
    }
}

fn stage_counts_map(counts: &[isize; ACTIVE_STAGE_COUNT]) -> Value {
    let mut m = Map::with_capacity(ACTIVE_STAGE_COUNT);
    for (i, st) in PipelineStage::ACTIVE.iter().enumerate() {
        m.insert(st.as_str().to_string(), Value::from(counts[i].max(0) as u64));
    }
    Value::Object(m)
}

/// Projects an immutable [`FlywheelBaseSnapshot`] for one `(window, executor, source)`
/// slice in a single `O(items + transitions + buckets)` pass with zero I/O.
pub(crate) fn project_dashboard_json(
    snap: &FlywheelBaseSnapshot,
    window: FlywheelWindow,
    executor_filter: Option<&str>,
    source_filter: Option<&str>,
    now_ms: i64,
) -> Value {
    let started = Instant::now();
    let window_ms = window.duration_ms();
    let window_start_ms = now_ms - window_ms;
    let window_hours = (window_ms as f64) / 3_600_000.0;
    let utc_day_start_ms = now_ms.div_euclid(86_400_000) * 86_400_000;
    let one_hr_ago_ms = now_ms - 3_600_000;

    let mut pending_triage_count = snap
        .pending_bindings
        .iter()
        .filter(|(src, kind)| {
            source_filter.is_none_or(|sf| src.as_deref() == Some(sf)) && kind.is_pending_at(now_ms)
        })
        .count();
    if source_filter.is_none() {
        pending_triage_count = pending_triage_count.max(snap.pending_triage_floor);
    }

    let visible_executors: Vec<&str> = snap
        .executor_meta
        .keys()
        .map(String::as_str)
        .filter(|id| executor_filter.is_none_or(|ef| *id == ef))
        .collect();
    let n_exec = visible_executors.len();
    let exec_index: HashMap<&str, usize> = visible_executors
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();

    let mut exec_stats: HashMap<&str, (usize, usize)> =
        HashMap::with_capacity(snap.executor_meta.len());
    let mut src_stats: HashMap<&str, (usize, usize)> =
        HashMap::with_capacity(snap.source_meta.len());

    // Pressure bucket sample timestamps + flat difference arrays (exact WIP conservation).
    let p_step = window.pressure_bucket_ms();
    let p_start = window_start_ms.div_euclid(p_step) * p_step;
    let p_end = now_ms.div_euclid(p_step) * p_step;
    let n_p = ((p_end - p_start) / p_step + 1).max(0) as usize;
    let sample_ts: Vec<i64> = (0..n_p)
        .map(|b| (p_start + (b as i64) * p_step + p_step - 1).min(now_ms))
        .collect();
    let mut p_stage_diff = vec![[0isize; ACTIVE_STAGE_COUNT]; n_p];
    let mut p_exec_diff = vec![[0isize; ACTIVE_STAGE_COUNT]; n_p * n_exec];

    // Throughput bucket flat accumulators (direct O(1) indexing per landed item).
    let tp_step = window.throughput_bucket_ms();
    let tp_start = window_start_ms.div_euclid(tp_step) * tp_step;
    let tp_end = now_ms.div_euclid(tp_step) * tp_step;
    let n_tp = ((tp_end - tp_start) / tp_step + 1).max(0) as usize;
    let mut tp_totals = vec![0usize; n_tp];
    let mut tp_exec = vec![0usize; n_tp * n_exec];
    let mut tp_tiers = vec![[0usize; 4]; n_tp];

    let mut stage_counts = [0usize; FUNNEL_STAGE_COUNT];
    let mut stage_by_exec = vec![0usize; FUNNEL_STAGE_COUNT * n_exec];
    let mut stage_oldest: [Option<(i64, &str)>; FUNNEL_STAGE_COUNT] = [None; FUNNEL_STAGE_COUNT];
    let mut stage_dwell: [Vec<i64>; FUNNEL_STAGE_COUNT] = Default::default();
    let mut cycle_samples = Vec::new();
    let mut display_items: Vec<&CanonicalItem> = Vec::new();

    let mut todo_count = 0usize;
    let mut blocked_count = 0usize;
    let mut landed_today = 0usize;
    let mut landed_last_1h = 0usize;
    let mut promoting_refs_seen: HashSet<&str> = HashSet::new();
    let mut promoting_first: Option<&str> = None;
    let mut promoting_last: Option<&str> = None;

    for it in &snap.items {
        let match_exec = executor_filter.is_none_or(|ef| it.executor_id == ef);
        let match_src = source_filter.is_none_or(|sf| it.source_id == sf);
        if !match_exec && !match_src {
            continue;
        }
        let is_active = it.stage.is_active();
        let landed_in_win = it.stage == PipelineStage::Landed
            && it.landed_ms.is_some_and(|ms| ms >= window_start_ms && ms <= now_ms);

        if match_src {
            let ent = exec_stats.entry(it.executor_id.as_str()).or_insert((0, 0));
            if is_active {
                ent.0 += 1;
            } else if landed_in_win {
                ent.1 += 1;
            }
        }
        if match_exec {
            let ent = src_stats.entry(it.source_id.as_str()).or_insert((0, 0));
            if is_active {
                ent.0 += 1;
            } else if landed_in_win {
                ent.1 += 1;
            }
        }
        if !(match_exec && match_src) {
            continue;
        }

        let ei = exec_index.get(it.executor_id.as_str()).copied();

        // Dwell times + pressure difference-array contribution.
        let overlaps_pressure = n_p > 0
            && it.transitions.first().is_some_and(|f| f.at_ms <= sample_ts[n_p - 1])
            && it
                .transitions
                .last()
                .is_some_and(|l| l.stage.is_active() || l.at_ms > sample_ts[0]);
        for (i, tp) in it.transitions.iter().enumerate() {
            let Some(si) = tp.stage.active_index() else {
                continue;
            };
            let next_at = it.transitions.get(i + 1).map(|nxt| nxt.at_ms);
            let end_ms = next_at.unwrap_or(now_ms);
            if end_ms >= window_start_ms {
                stage_dwell[si].push((end_ms - tp.at_ms).max(0));
            }
            if overlaps_pressure {
                let lo = sample_ts.partition_point(|&s| s < tp.at_ms);
                let hi = match next_at {
                    Some(end) => sample_ts.partition_point(|&s| s < end),
                    None => n_p,
                };
                if lo < hi {
                    p_stage_diff[lo][si] += 1;
                    if hi < n_p {
                        p_stage_diff[hi][si] -= 1;
                    }
                    if let Some(e) = ei {
                        p_exec_diff[lo * n_exec + e][si] += 1;
                        if hi < n_p {
                            p_exec_diff[hi * n_exec + e][si] -= 1;
                        }
                    }
                }
            }
        }

        match it.stage {
            PipelineStage::Queued => {
                if it.raw_status.eq_ignore_ascii_case("blocked")
                    || it.raw_status.eq_ignore_ascii_case("awaiting_trust")
                {
                    blocked_count += 1;
                } else {
                    todo_count += 1;
                }
            }
            PipelineStage::Submitted => {
                if let Some(r) = it.change_ref.as_deref() {
                    if promoting_refs_seen.insert(r) {
                        promoting_first.get_or_insert(r);
                        promoting_last = Some(r);
                    }
                }
            }
            PipelineStage::Landed => {
                if let Some(lms) = it.landed_ms {
                    if landed_in_win {
                        cycle_samples.push((lms - it.created_ms).max(0));
                    }
                    if lms >= utc_day_start_ms && lms <= now_ms {
                        landed_today += 1;
                    }
                    if lms >= one_hr_ago_ms && lms <= now_ms {
                        landed_last_1h += 1;
                    }
                    if lms >= tp_start && lms <= now_ms {
                        let bi = ((lms - tp_start) / tp_step) as usize;
                        if bi < n_tp {
                            tp_totals[bi] += 1;
                            tp_tiers[bi][it.batch_tier.index()] += 1;
                            if let Some(e) = ei {
                                tp_exec[bi * n_exec + e] += 1;
                            }
                        }
                    }
                }
            }
            _ => {}
        }

        if is_active || landed_in_win {
            if let Some(fi) = it.stage.funnel_index() {
                stage_counts[fi] += 1;
                if let Some(e) = ei {
                    stage_by_exec[fi * n_exec + e] += 1;
                }
                if is_active {
                    let age = (now_ms - it.stage_entered_ms).max(0);
                    if stage_oldest[fi].is_none_or(|(cur, _)| age > cur) {
                        stage_oldest[fi] = Some((age, it.id.as_str()));
                    }
                }
            }
            display_items.push(it);
        }
    }

    cycle_samples.sort_unstable();

    let mut bottleneck_stage: Option<PipelineStage> = None;
    let mut bottleneck_score: i128 = -1;
    let mut stage_medians = [None; FUNNEL_STAGE_COUNT];
    let mut stage_p90s = [None; FUNNEL_STAGE_COUNT];
    for (fi, &st) in PipelineStage::FUNNEL.iter().enumerate() {
        stage_dwell[fi].sort_unstable();
        stage_medians[fi] = percentile_ms(&stage_dwell[fi], 0.50);
        stage_p90s[fi] = percentile_ms(&stage_dwell[fi], 0.90);
        if st.is_active() && stage_counts[fi] > 0 {
            let cnt = stage_counts[fi] as i128;
            let oldest = stage_oldest[fi].map_or(0, |x| x.0 as i128);
            let ref_dwell = stage_p90s[fi].unwrap_or(oldest as i64).max(1) as i128;
            let score = cnt * ref_dwell + oldest / 1000;
            if score > bottleneck_score {
                bottleneck_score = score;
                bottleneck_stage = Some(st);
            }
        }
    }

    let stages_json: Vec<Value> = PipelineStage::FUNNEL
        .iter()
        .enumerate()
        .map(|(fi, &st)| {
            let mut by_exec = Map::with_capacity(n_exec);
            for (e, &eid) in visible_executors.iter().enumerate() {
                by_exec.insert(eid.to_string(), Value::from(stage_by_exec[fi * n_exec + e]));
            }
            let oldest = stage_oldest[fi];
            json!({
                "id": st.as_str(),
                "label": st.label(),
                "is_active": st.is_active(),
                "count": stage_counts[fi],
                "by_executor": Value::Object(by_exec),
                "median_dwell_ms": stage_medians[fi],
                "p90_dwell_ms": stage_p90s[fi],
                "oldest_age_ms": oldest.map(|x| x.0),
                "oldest_item_id": oldest.map(|x| x.1),
                "is_bottleneck": bottleneck_stage == Some(st),
            })
        })
        .collect();

    // Prefix-sum pressure difference arrays.
    let mut cur_stage = [0isize; ACTIVE_STAGE_COUNT];
    let mut cur_exec = vec![[0isize; ACTIVE_STAGE_COUNT]; n_exec];
    let mut pressure_buckets = Vec::with_capacity(n_p);
    for b in 0..n_p {
        let t = p_start + (b as i64) * p_step;
        let mut total = 0u64;
        for si in 0..ACTIVE_STAGE_COUNT {
            cur_stage[si] += p_stage_diff[b][si];
            total += cur_stage[si].max(0) as u64;
        }
        let mut by_exec = Map::with_capacity(n_exec);
        for (e, &eid) in visible_executors.iter().enumerate() {
            let d = &p_exec_diff[b * n_exec + e];
            for si in 0..ACTIVE_STAGE_COUNT {
                cur_exec[e][si] += d[si];
            }
            by_exec.insert(eid.to_string(), stage_counts_map(&cur_exec[e]));
        }
        pressure_buckets.push(json!({
            "ts_ms": t,
            "label": format_bucket_label(t, window),
            "by_stage": stage_counts_map(&cur_stage),
            "by_executor": Value::Object(by_exec),
            "total": total,
        }));
    }

    // Throughput buckets with honest partial current bucket & rolling completed avg.
    let mut completed_rates = Vec::with_capacity(n_tp);
    let mut throughput_buckets = Vec::with_capacity(n_tp);
    for b in 0..n_tp {
        let bt = tp_start + (b as i64) * tp_step;
        let partial = now_ms < bt + tp_step;
        let elapsed_ms = if partial { (now_ms - bt).max(1) } else { tp_step };
        let effective_ms = if partial { elapsed_ms.max(60_000) } else { tp_step };
        let elapsed_fraction = (effective_ms as f64 / tp_step as f64).clamp(0.0, 1.0);
        let denom_hrs = (effective_ms as f64) / 3_600_000.0;
        let total = tp_totals[b];
        let rate_per_hr = round2(total as f64 / denom_hrs);
        if !partial {
            completed_rates.push(rate_per_hr);
        }
        let rolling = if completed_rates.is_empty() {
            rate_per_hr
        } else {
            let slice = &completed_rates[completed_rates.len().saturating_sub(3)..];
            round2(slice.iter().sum::<f64>() / slice.len() as f64)
        };
        let mut by_exec = Map::with_capacity(n_exec);
        let mut rate_by_exec = Map::with_capacity(n_exec);
        for (e, &eid) in visible_executors.iter().enumerate() {
            let cnt = tp_exec[b * n_exec + e];
            by_exec.insert(eid.to_string(), Value::from(cnt));
            rate_by_exec.insert(eid.to_string(), Value::from(round2(cnt as f64 / denom_hrs)));
        }
        let tiers = tp_tiers[b];
        throughput_buckets.push(json!({
            "ts_ms": bt,
            "label": format_bucket_label(bt, window),
            "partial": partial,
            "elapsed_fraction": (elapsed_fraction * 1000.0).round() / 1000.0,
            "denom_hrs": denom_hrs,
            "total": total,
            "rate_per_hr": rate_per_hr,
            "rolling_avg_per_hr": rolling,
            "by_executor": Value::Object(by_exec),
            "rate_by_executor": Value::Object(rate_by_exec),
            "by_tier": {
                "docs": tiers[0],
                "ui": tiers[1],
                "binary": tiers[2],
                "other": tiers[3],
            },
        }));
    }

    let queued_count = stage_counts[0];
    let working_count = stage_counts[1];
    let in_review_count = stage_counts[2];
    let approved_count = stage_counts[3];
    let submitted_count = stage_counts[4];
    let landed_in_window = stage_counts[5];
    let in_flight_count = working_count + in_review_count;
    let active_wip: usize = stage_counts[..ACTIVE_STAGE_COUNT].iter().sum();

    let promoting_refs = match (promoting_first, promoting_last) {
        (Some(first), Some(last)) if promoting_refs_seen.len() > 1 => {
            let short_last = if last.len() > 4 && last.is_char_boundary(last.len() - 4) {
                &last[last.len() - 4..]
            } else {
                last
            };
            Some(format!("{first}..{short_last}"))
        }
        (Some(first), _) => Some(first.to_string()),
        _ => None,
    };

    let mut workers_active = 0usize;
    let mut workers_max = 0usize;
    let mut reviewers_active = 0usize;
    for &eid in &visible_executors {
        if let Some(cap) = snap.executor_capacity.get(eid) {
            workers_active += cap.workers_active.unwrap_or(0);
            workers_max += cap.workers_max.unwrap_or(0);
            reviewers_active += cap.reviewers_active.unwrap_or(0);
        } else if eid == snap.default_store_exec_id {
            workers_active += working_count;
            reviewers_active += in_review_count;
        }
    }
    if workers_max == 0 && exec_index.contains_key(snap.default_store_exec_id.as_str()) {
        workers_max = snap.worker_pool_max.unwrap_or(0);
    }

    let disp = snap.dispatch;
    let circuit_breaker_state = if disp.external_pause_active {
        "paused"
    } else if disp.circuit_open {
        "open"
    } else if disp.parked_count > 0 {
        "partial"
    } else {
        "closed"
    };

    let mut per_exec_health = BTreeMap::new();
    for (eid, meta) in &snap.executor_meta {
        if let Some(ref val) = meta.lane_health {
            per_exec_health.insert(eid.as_str(), val);
        }
    }

    let changes_per_hr = round2(landed_in_window as f64 / window_hours);
    let rolling_changes_per_hr = if completed_rates.is_empty() {
        changes_per_hr
    } else {
        let slice = &completed_rates[completed_rates.len().saturating_sub(3)..];
        round2(slice.iter().sum::<f64>() / slice.len() as f64)
    };
    let bottleneck_reason = bottleneck_stage.and_then(|st| {
        let fi = st.funnel_index()?;
        let oldest = stage_oldest[fi].map_or(0, |x| x.0);
        Some(format!(
            "{} item(s) in {} (oldest {}m)",
            stage_counts[fi],
            st.label(),
            (oldest / 60_000).max(0)
        ))
    });

    display_items.sort_by(|a, b| {
        b.stage
            .is_active()
            .cmp(&a.stage.is_active())
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| b.stage.cmp(&a.stage))
            .then_with(|| a.stage_entered_ms.cmp(&b.stage_entered_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    display_items.truncate(MAX_ACTIVE_ITEMS_RETURNED);
    let items_json: Vec<Value> = display_items
        .into_iter()
        .map(|it| {
            json!({
                "id": it.id,
                "title": it.title,
                "executor_id": it.executor_id,
                "executor_label": it.executor_label,
                "source_id": it.source_id,
                "source_label": it.source_label,
                "stage": it.stage.as_str(),
                "stage_label": it.stage.label(),
                "is_active": it.stage.is_active(),
                "raw_status": it.raw_status,
                "priority": it.priority,
                "stage_age_ms": (now_ms - it.stage_entered_ms).max(0),
                "total_age_ms": (it.landed_ms.unwrap_or(now_ms) - it.created_ms).max(0),
                "batch_tier": it.batch_tier.as_str(),
                "change_ref": it.change_ref,
                "url": it.url,
                "updated_at_ms": it.updated_at_ms,
            })
        })
        .collect();

    let executors_json: Vec<Value> = snap
        .executor_meta
        .iter()
        .map(|(id, meta)| {
            let (act, lnd) = exec_stats.get(id.as_str()).copied().unwrap_or((0, 0));
            let upd = if meta.is_local_store { Some(now_ms) } else { meta.updated_at_ms };
            let stale = upd.is_some_and(|u| now_ms - u > STALE_SNAPSHOT_AFTER_MS);
            json!({
                "id": id,
                "label": meta.label,
                "kind": meta.kind,
                "active_count": act,
                "landed_count": lnd,
                "changes_per_hr": round2(lnd as f64 / window_hours),
                "available": meta.available,
                "updated_at_ms": upd,
                "stale": stale,
            })
        })
        .collect();

    let sources_json: Vec<Value> = snap
        .source_meta
        .iter()
        .map(|(id, (label, kind))| {
            let (act, lnd) = src_stats.get(id.as_str()).copied().unwrap_or((0, 0));
            json!({
                "id": id,
                "label": label,
                "kind": kind,
                "active_count": act,
                "landed_count": lnd,
            })
        })
        .collect();

    let submit_lane_state = snap
        .active_prep
        .as_ref()
        .and_then(|v| v.get("phase").and_then(Value::as_str))
        .unwrap_or(if approved_count > 0 { "draining" } else { "idle" });
    let mt = &snap.merge_train;
    let compute_ms = round2(started.elapsed().as_secs_f64() * 1000.0);

    json!({
        "window": window.as_str(),
        "executor": executor_filter.unwrap_or("all"),
        "source": source_filter.unwrap_or("all"),
        "now_ms": now_ms,
        "compute_ms": compute_ms,
        "warming": snap.warming,
        "truncated": snap.truncated,
        "snapshot_gen": snap.generation,
        "stale_after_ms": STALE_SNAPSHOT_AFTER_MS,
        "executors": executors_json,
        "sources": sources_json,
        "summary": {
            "pending_triage_count": pending_triage_count,
            "active_wip": active_wip,
            "queued": queued_count,
            "todo_count": todo_count,
            "blocked_count": blocked_count,
            "working": working_count,
            "in_review": in_review_count,
            "in_flight": in_flight_count,
            "workers_active": workers_active,
            "workers_max": workers_max,
            "reviewers_active": reviewers_active,
            "approved": approved_count,
            "submitted": submitted_count,
            "promoting_refs": promoting_refs,
            "landed_in_window": landed_in_window,
            "landed_today": landed_today,
            "landed_last_1h": landed_last_1h,
            "changes_per_hr": changes_per_hr,
            "rolling_changes_per_hr": rolling_changes_per_hr,
            "bottleneck_stage": bottleneck_stage.map(PipelineStage::as_str),
            "bottleneck_reason": bottleneck_reason,
            "median_cycle_ms": percentile_ms(&cycle_samples, 0.50),
            "p90_cycle_ms": percentile_ms(&cycle_samples, 0.90),
        },
        "stages": stages_json,
        "pressure_series": {
            "bucket_ms": p_step,
            "buckets": pressure_buckets,
        },
        "throughput_series": {
            "bucket_ms": tp_step,
            "buckets": throughput_buckets,
        },
        "lane_health": {
            "submit_lane": {
                "state": submit_lane_state,
                "queued": approved_count,
                "active": usize::from(snap.active_prep.is_some()),
                "active_prep": snap.active_prep,
            },
            "promote_lane": {
                "state": if submitted_count > 0 { "promoting" } else { "idle" },
                "promoting": submitted_count,
                "last_promoted_rev": snap.last_promoted_rev,
            },
            "merge_train": {
                "batches_assembled": mt.batches_assembled,
                "batches_submitted": mt.batches_submitted,
                "batches_promoted": mt.batches_promoted,
                "peeled_conflicts": mt.peeled_conflicts,
                "last_batch_id": mt.last_batch_id,
                "last_prep_ms": mt.last_prep_ms,
                "last_verify_ms": mt.last_verify_ms,
                "last_submit_ms": mt.last_submit_ms,
                "last_promote_ms": mt.last_promote_ms,
                "last_overlap_ms": mt.last_overlap_ms,
                "total_overlap_ms": mt.total_overlap_ms,
            },
            "circuit_breaker": {
                "state": circuit_breaker_state,
                "parked_count": disp.parked_count,
                "circuit_open": disp.circuit_open,
                "external_pause_active": disp.external_pause_active,
            },
            "per_executor": per_exec_health,
        },
        "items": items_json,
    })
}

fn project_and_cache(
    snap: &FlywheelBaseSnapshot,
    store_path: &std::path::Path,
    window: FlywheelWindow,
    executor: Option<&str>,
    source: Option<&str>,
    now_ms: i64,
) -> Result<EncodedPayload, ApiErr> {
    let val = project_dashboard_json(snap, window, executor, source, now_ms);
    let raw = Bytes::from(
        serde_json::to_vec(&val)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    let payload = EncodedPayload { raw, gzip };
    store_encoded_dashboard(
        store_path,
        window.as_str(),
        executor,
        source,
        snap.generation,
        payload.clone(),
    );
    Ok(payload)
}

pub(crate) async fn handle_get_flywheel_dashboard(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let window = FlywheelWindow::parse(q.get("window").map(String::as_str)).map_err(ApiErr::bad)?;
    let executor =
        sanitize_filter_token(q.get("executor").map(String::as_str), 64).map_err(ApiErr::bad)?;
    let source =
        sanitize_filter_token(q.get("source").map(String::as_str), 128).map_err(ApiErr::bad)?;
    let store_id = extract_store_id_param(&q, None)?;
    let MountedStore {
        store, store_path, ..
    } = resolve_target_store(&s, store_id.as_deref())?;

    let (payload, needs_refresh) = match lookup_dashboard_swr(
        &store_path,
        window.as_str(),
        executor.as_deref(),
        source.as_deref(),
    ) {
        DashboardLookup::Encoded {
            payload,
            needs_refresh,
        } => (payload, needs_refresh),
        DashboardLookup::Snapshot {
            snapshot,
            needs_refresh,
        } => {
            let payload = project_and_cache(
                &snapshot,
                &store_path,
                window,
                executor.as_deref(),
                source.as_deref(),
                epoch_now_ms(),
            )?;
            (payload, needs_refresh)
        }
        DashboardLookup::Miss => {
            let cfg_path = s.cfg.config_path.clone();
            let store_b = store.clone();
            let path_b = store_path.clone();
            let exec_b = executor.clone();
            let src_b = source.clone();
            blocking(move || {
                let now_ms = epoch_now_ms();
                let snap = seed_dashboard_snapshot_bounded(
                    cfg_path.as_deref(),
                    &store_b,
                    &path_b,
                    now_ms,
                )
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                let payload = project_and_cache(
                    &snap,
                    &path_b,
                    window,
                    exec_b.as_deref(),
                    src_b.as_deref(),
                    now_ms,
                )?;
                Ok::<_, ApiErr>((payload, snap.warming))
            })
            .await?
        }
    };

    if needs_refresh {
        spawn_flywheel_bg_refresh(&s.cfg, &store, &store_path);
    }

    Ok(build_json_etag_response(
        &method,
        &headers,
        payload.raw,
        payload.gzip,
    ))
}

#[cfg(test)]
#[path = "api_flywheel_test.rs"]
mod tests;
