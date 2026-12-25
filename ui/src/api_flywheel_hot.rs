//! Latency-critical HTTP handler & pure in-memory projection for
//! `GET /api/flywheel/dashboard?window=<6h|24h|4d|7d>&executor=<all|id>&source=<all|id>&tz_offset_min=<-840..840>`.
//!
//! Enforced by `verifiers/doctor.sh` (`*_hot.rs`): zero subprocesses, zero
//! blocking filesystem/network I/O, and zero unbounded/from-seq-0 Store scans.
//! All config parsing, Store pagination, and `EventsSince` indexing live in
//! [`crate::flywheel_index`] and run off the request path.

use crate::flywheel_index::{
    lookup_dashboard_swr, project_merge_train_metrics, seed_dashboard_snapshot_bounded,
    spawn_flywheel_bg_refresh, store_encoded_dashboard, BindingTriageKind, CanonicalItem,
    DashboardLookup, EncodedPayload, FlywheelBaseSnapshot, FlywheelTriageCounts, PipelineStage,
    QueuedBucket, STALE_SNAPSHOT_AFTER_MS,
};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::server::{blocking, build_json_etag_response, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
mod verdict;

use self::verdict::{
    binding_matches_source_filter, extract_prep_candidate_ids, finalize_verdict,
    format_bucket_label, local_day_start_epoch_ms, percentile_ms, push_dedup_attention,
    push_local_lane_attention, round2, summarize_promoting_targets, tier_counts_json,
    AttentionItem, AttentionKind, AttentionSeverity, AutoFixingItem, FinalizedVerdict,
    LocalLaneAttentionInput, QUEUE_READY_SLA_MS,
};
pub(crate) use self::verdict::{parse_tz_offset_min, sanitize_filter_token, FlywheelWindow, MERGE_TRAIN_ERROR_THRESHOLD};
use impromptu_store::epoch_now_ms;
use impromptu_tasks::BlockerCategory;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

const MAX_ACTIVE_ITEMS_RETURNED: usize = 250;
const ACTIVE_STAGE_COUNT: usize = PipelineStage::ACTIVE.len();
const FUNNEL_STAGE_COUNT: usize = PipelineStage::FUNNEL.len();

fn stage_counts_map(counts: &[isize; ACTIVE_STAGE_COUNT]) -> Value {
    let mut m = Map::with_capacity(ACTIVE_STAGE_COUNT);
    for (i, st) in PipelineStage::ACTIVE.iter().enumerate() {
        m.insert(st.as_str().to_string(), Value::from(counts[i].max(0) as u64));
    }
    Value::Object(m)
}

/// Projects an immutable [`FlywheelBaseSnapshot`] for one `(window, executor, source)`
/// slice in a single `O(items + transitions + buckets)` pass with zero I/O (default UTC).
#[cfg(test)]
pub(crate) fn project_dashboard_json(
    snap: &FlywheelBaseSnapshot,
    window: FlywheelWindow,
    executor_filter: Option<&str>,
    source_filter: Option<&str>,
    now_ms: i64,
) -> Value {
    project_dashboard_json_with_tz(snap, window, executor_filter, source_filter, 0, now_ms)
}

/// Projects an immutable [`FlywheelBaseSnapshot`] for one `(window, executor, source, tz_offset_min)`
/// slice in a single `O(items + transitions + buckets)` pass with zero I/O.
pub(crate) fn project_dashboard_json_with_tz(
    snap: &FlywheelBaseSnapshot,
    window: FlywheelWindow,
    executor_filter: Option<&str>,
    source_filter: Option<&str>,
    tz_offset_min: i32,
    now_ms: i64,
) -> Value {
    let started = Instant::now();
    let window_ms = window.duration_ms();
    let window_start_ms = now_ms - window_ms;
    let window_hours = (window_ms as f64) / 3_600_000.0;
    let utc_day_start_ms = now_ms.div_euclid(86_400_000) * 86_400_000;
    let local_day_start_ms = local_day_start_epoch_ms(now_ms, tz_offset_min);
    let one_hr_ago_ms = now_ms - 3_600_000;
    let prep_candidate_ids = extract_prep_candidate_ids(snap.active_prep.as_ref());

    // Unified un-clamped triage_counts shared 1:1 with `/health` and `/triage`.
    // Note: pending bindings often have `executor_id == None` (executor selected at Accept),
    // so bindings without an assigned executor match the default store executor (or unfiltered).
    let mut triage_counts = FlywheelTriageCounts::default();
    let mut health_triage_counts = FlywheelTriageCounts::default();
    for b in &snap.bindings {
        if executor_filter.is_some_and(|ef| {
            b.executor_id
                .as_deref()
                .is_some_and(|be| be != ef)
                || (b.executor_id.is_none() && ef != snap.default_store_exec_id)
        }) {
            continue;
        }
        if binding_matches_source_filter(b.source_id.as_deref(), b.suite_id.is_some(), source_filter)
        {
            triage_counts.record(b.triage, b.execution_terminal, now_ms);
        }
        if b.suite_id.is_some()
            || b.source_id
                .as_deref()
                .is_some_and(|s| s == "health" || s.starts_with("health:"))
        {
            health_triage_counts.record(b.triage, b.execution_terminal, now_ms);
        }
    }
    let materialized_pending_triage = triage_counts.pending;
    if source_filter.is_none() && executor_filter.is_none() {
        triage_counts.pending = triage_counts.pending.max(snap.triage_floors.pending);
        triage_counts.snoozed = triage_counts.snoozed.max(snap.triage_floors.snoozed);
        triage_counts.dismissed = triage_counts.dismissed.max(snap.triage_floors.dismissed);
    }
    let pending_triage_count = triage_counts.pending;

    // Resolve latest stall-recovery timestamp inside `[window_start_ms, now_ms]` (`OD-4`).
    let currently_stalled = snap.dispatch.circuit_open
        || snap.dispatch.external_pause_active
        || snap.train_health.baseline_red.is_some()
        || snap.train_health.blocked_culprit_rev.is_some();
    let latest_recovery_ms = (!currently_stalled)
        .then(|| {
            snap.recovery_timestamps_ms
                .iter()
                .copied()
                .filter(|&ts| ts >= window_start_ms && ts <= now_ms)
                .max()
        })
        .flatten();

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
    let mut landed_tiers = [0usize; 4];

    let mut stage_counts = [0usize; FUNNEL_STAGE_COUNT];
    let mut stage_by_exec = vec![0usize; FUNNEL_STAGE_COUNT * n_exec];
    let mut stage_oldest: [Option<(i64, &str)>; FUNNEL_STAGE_COUNT] = [None; FUNNEL_STAGE_COUNT];
    let mut stage_dwell: [Vec<i64>; FUNNEL_STAGE_COUNT] = Default::default();
    let mut cycle_samples = Vec::new();
    let mut post_recovery_samples = Vec::new();
    let mut landed_since_recovery = 0usize;
    let mut display_items: Vec<&CanonicalItem> = Vec::new();
    let mut active_items_by_id: HashMap<&str, &CanonicalItem> = HashMap::new();
    let mut attention_blocked_items: Vec<&CanonicalItem> = Vec::new();
    let mut parked_items_json: Vec<Value> = Vec::new();

    // Disjoint 4-way partition of `PipelineStage::Queued`:
    // `queued == ready + dag_waiting + attention_blocked + stopped`.
    let mut ready_count = 0usize;
    let mut dag_waiting_count = 0usize;
    let mut attention_blocked_count = 0usize;
    let mut stopped_count = 0usize;
    let mut oldest_ready_age_ms: Option<i64> = None;
    let mut oldest_attention_blocked_age_ms: Option<i64> = None;
    let mut approved_in_batch = 0usize;
    let mut approved_waiting_batch = 0usize;
    let mut landed_all_time = 0usize;
    let mut closed_no_change_all_time = 0usize;
    let mut closed_no_change_in_window = 0usize;
    let mut closed_no_change_by_reason: BTreeMap<String, usize> = BTreeMap::new();
    let mut landed_today_local = 0usize;
    let mut landed_today_utc = 0usize;
    let mut landed_last_1h = 0usize;
    let mut promoting_target_entries: HashMap<&str, i64> = HashMap::new();

    for it in &snap.items {
        let match_exec = executor_filter.is_none_or(|ef| it.executor_id == ef);
        let match_src =
            binding_matches_source_filter(Some(it.source_id.as_str()), false, source_filter);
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

        if is_active {
            active_items_by_id.insert(it.id.as_str(), it);
            if it.dispatch_parked {
                parked_items_json.push(json!({
                    "task_id": it.id,
                    "title": it.title,
                    "priority": it.priority,
                    "parked_stage": it.stage.as_str(),
                    "reason": it.blocker.as_ref().map(|b| b.summary.as_str()),
                    "parked_at_ms": it.stage_entered_ms,
                    "blocks_count": it.blocks_count,
                }));
            }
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
            let end_ms = next_at.map_or(now_ms, |t| t.min(now_ms));
            if tp.at_ms <= now_ms && end_ms >= window_start_ms {
                stage_dwell[si].push(end_ms.saturating_sub(tp.at_ms).max(0));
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
                let age = now_ms.saturating_sub(it.stage_entered_ms).max(0);
                match it.queued_bucket.unwrap_or(QueuedBucket::Ready) {
                    QueuedBucket::Ready => {
                        ready_count += 1;
                        oldest_ready_age_ms =
                            Some(oldest_ready_age_ms.map_or(age, |cur| cur.max(age)));
                    }
                    QueuedBucket::DagWaiting => {
                        dag_waiting_count += 1;
                    }
                    QueuedBucket::AttentionBlocked => {
                        attention_blocked_count += 1;
                        oldest_attention_blocked_age_ms = Some(
                            oldest_attention_blocked_age_ms.map_or(age, |cur| cur.max(age)),
                        );
                        attention_blocked_items.push(it);
                    }
                    QueuedBucket::Stopped => {
                        stopped_count += 1;
                    }
                }
            }
            PipelineStage::Approved => {
                if prep_candidate_ids.contains(it.id.as_str()) {
                    approved_in_batch += 1;
                } else {
                    approved_waiting_batch += 1;
                }
            }
            PipelineStage::Submitted => {
                if let Some(r) = it.change_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    promoting_target_entries
                        .entry(r)
                        .and_modify(|cur| *cur = (*cur).max(it.stage_entered_ms))
                        .or_insert(it.stage_entered_ms);
                }
            }
            PipelineStage::Landed => {
                landed_all_time += 1;
                if let Some(lms) = it.landed_ms {
                    if landed_in_win {
                        let cycle_ms = lms.saturating_sub(it.created_ms).max(0);
                        cycle_samples.push(cycle_ms);
                        landed_tiers[it.batch_tier.index()] += 1;
                        if let Some(rec_ms) = latest_recovery_ms {
                            if lms >= rec_ms {
                                landed_since_recovery += 1;
                                if it.created_ms >= rec_ms {
                                    post_recovery_samples.push(cycle_ms);
                                }
                            }
                        }
                    }
                    if lms >= local_day_start_ms && lms <= now_ms {
                        landed_today_local += 1;
                    }
                    if lms >= utc_day_start_ms && lms <= now_ms {
                        landed_today_utc += 1;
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
            PipelineStage::Cancelled => {
                if let Some(ref reason) = it.closed_no_change_reason {
                    closed_no_change_all_time += 1;
                    *closed_no_change_by_reason.entry(reason.clone()).or_insert(0) += 1;
                    if it
                        .closed_no_change_ms
                        .is_some_and(|ms| ms >= window_start_ms && ms <= now_ms)
                    {
                        closed_no_change_in_window += 1;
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
                    let age = now_ms.saturating_sub(it.stage_entered_ms).max(0);
                    if stage_oldest[fi].is_none_or(|(cur, _)| age > cur) {
                        stage_oldest[fi] = Some((age, it.id.as_str()));
                    }
                }
            }
            display_items.push(it);
        }
    }

    let todo_count = ready_count;
    let blocked_count = dag_waiting_count + attention_blocked_count;
    let total_done = landed_all_time + closed_no_change_all_time;

    cycle_samples.sort_unstable();
    post_recovery_samples.sort_unstable();
    let post_recovery_cycle = latest_recovery_ms.map(|recovered_at_ms| {
        json!({
            "recovered_at_ms": recovered_at_ms,
            "sample_count": post_recovery_samples.len(),
            "landed_since_recovery": landed_since_recovery,
            "median_ms": percentile_ms(&post_recovery_samples, 0.50),
            "p90_ms": percentile_ms(&post_recovery_samples, 0.90),
        })
    });

    // Healthy `dag_waiting` and intentional `stopped` tasks NEVER trigger a false `queued`
    // bottleneck (`specs/flywheel.md` §2.2): `Queued` competes only when `attention_blocked > 0`
    // or `ready > 0` with oldest ready wait breaching `QUEUE_READY_SLA_MS` (`45m`).
    let queued_bottleneck_eligible = attention_blocked_count > 0
        || (ready_count > 0 && oldest_ready_age_ms.is_some_and(|age| age > QUEUE_READY_SLA_MS));
    let mut bottleneck_stage: Option<PipelineStage> = None;
    let mut bottleneck_score: i128 = -1;
    let mut stage_medians = [None; FUNNEL_STAGE_COUNT];
    let mut stage_p90s = [None; FUNNEL_STAGE_COUNT];
    for (fi, &st) in PipelineStage::FUNNEL.iter().enumerate() {
        stage_dwell[fi].sort_unstable();
        stage_medians[fi] = percentile_ms(&stage_dwell[fi], 0.50);
        stage_p90s[fi] = percentile_ms(&stage_dwell[fi], 0.90);
        if st.is_active() && stage_counts[fi] > 0 {
            if st == PipelineStage::Queued && !queued_bottleneck_eligible {
                continue;
            }
            let (cnt, oldest) = if st == PipelineStage::Queued {
                let actionable = (attention_blocked_count + ready_count).max(1) as i128;
                let max_age = oldest_attention_blocked_age_ms
                    .into_iter()
                    .chain(oldest_ready_age_ms)
                    .max()
                    .unwrap_or(0) as i128;
                (actionable, max_age)
            } else {
                (
                    stage_counts[fi] as i128,
                    stage_oldest[fi].map_or(0, |x| x.0 as i128),
                )
            };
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
            "by_tier": tier_counts_json(tiers),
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

    let (promoting_targets, promoting_target_tip, promoting_refs) =
        summarize_promoting_targets(&promoting_target_entries);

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

    let disp = &snap.dispatch;
    let (circuit_breaker_state, circuit_breaker_label) =
        if disp.has_open_canary_breaker() && disp.external_pause_active {
            ("paused_breaker_open", "Paused (breaker open)".to_string())
        } else if disp.is_externally_paused() {
            ("paused", "Paused".to_string())
        } else if disp.circuit_open {
            ("open", "Open".to_string())
        } else if disp.parked_count > 0 {
            ("partial", format!("{} parked", disp.parked_count))
        } else {
            ("closed", "OK".to_string())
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
        if st == PipelineStage::Queued {
            if attention_blocked_count > 0 {
                let oldest = oldest_attention_blocked_age_ms.unwrap_or(0);
                return Some(format!(
                    "{attention_blocked_count} parked/blocked item(s) in Queued (oldest {}m)",
                    (oldest / 60_000).max(0)
                ));
            }
            let oldest = oldest_ready_age_ms.unwrap_or(0);
            return Some(format!(
                "{ready_count} ready item(s) in Queued (oldest {}m)",
                (oldest / 60_000).max(0)
            ));
        }
        let fi = st.funnel_index()?;
        let oldest = stage_oldest[fi].map_or(0, |x| x.0);
        Some(format!(
            "{} item(s) in {} (oldest {}m)",
            stage_counts[fi],
            st.label(),
            (oldest / 60_000).max(0)
        ))
    });

    // Build deduplicated `attention_items[]` (`Needs You`) and disjoint `auto_fixing[]`
    // (`Swarm Auto-Fixing`) per `specs/flywheel.md` §§2.1, 2.4.
    let mut attention_seen: HashMap<String, usize> = HashMap::new();
    let mut attention_items: Vec<AttentionItem> = Vec::new();
    let include_local_lanes =
        executor_filter.is_none_or(|ef| ef == snap.default_store_exec_id) && source_filter.is_none();
    if include_local_lanes {
        let th = &snap.train_health;
        push_local_lane_attention(
            &mut attention_seen,
            &mut attention_items,
            &LocalLaneAttentionInput {
                now_ms,
                executor_id: &snap.default_store_exec_id,
                ready_count,
                approved_count,
                submitted_count,
                open_canary_breaker: disp.has_open_canary_breaker(),
                externally_paused: disp.is_externally_paused(),
                circuit_opened_at_ms: disp.circuit_opened_at_ms,
                circuit_reason: disp.circuit_reason.as_deref(),
                parked_count: disp.parked_count,
                blocked_culprit_rev: th.blocked_culprit_rev,
                promote_updated_at_ms: th.promote_updated_at_ms,
                promote_last_error: th.promote_last_error.as_deref(),
                baseline_red: th.baseline_red.as_ref(),
                merge_backoff_until_ms: th.merge_backoff_until_ms,
                merge_consecutive_errors: th.merge_consecutive_errors,
                merge_last_error: th.merge_last_error.as_deref(),
                merge_last_error_at_ms: th.merge_last_error_at_ms,
            },
        );
    }

    if executor_filter.is_none_or(|ef| ef == snap.default_store_exec_id) {
        for alert in &snap.health_alerts {
            let suite_src = format!("health:{}", alert.suite_id);
            if !binding_matches_source_filter(Some(suite_src.as_str()), true, source_filter) {
                continue;
            }
            let age = alert
                .last_run_at_ms
                .map_or(0, |t| (now_ms - t).max(0));
            push_dedup_attention(
                &mut attention_seen,
                &mut attention_items,
                AttentionItem {
                    subject: format!("suite:{}", alert.suite_id),
                    kind: AttentionKind::Gate,
                    severity: if alert.blocking {
                        AttentionSeverity::Blocking
                    } else {
                        AttentionSeverity::ActionNeeded
                    },
                    priority: 0,
                    title: format!("Health suite '{}' needs attention", alert.label),
                    detail: alert.reason.clone(),
                    blocks_count: 0,
                    age_ms: age,
                    primary_action: "run_health_suite",
                    task_id: None,
                    binding_id: None,
                    expected_revision: None,
                    suite_id: Some(alert.suite_id.clone()),
                    source_id: Some(suite_src),
                    executor_id: Some(snap.default_store_exec_id.clone()),
                },
            );
        }
    }

    for it in attention_blocked_items
        .iter()
        .copied()
        .chain(active_items_by_id.values().copied().filter(|it| it.dispatch_parked))
    {
        let blocker_cat = it.blocker.as_ref().map(|b| b.category);
        let is_failure_parked =
            it.dispatch_parked || matches!(blocker_cat, Some(BlockerCategory::Failure));
        let is_human_gate = it.raw_status.eq_ignore_ascii_case("awaiting_trust")
            || matches!(blocker_cat, Some(BlockerCategory::Waiting));
        let (kind, primary_action) = if is_failure_parked {
            (AttentionKind::Parked, "unpark_task")
        } else if is_human_gate {
            (AttentionKind::Gate, "open_task")
        } else {
            (AttentionKind::Stranded, "open_task")
        };
        let detail = it
            .blocker
            .as_ref()
            .map(|b| b.summary.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if it.blocks_count > 0 {
                    format!("{} · blocks {} task(s)", it.raw_status, it.blocks_count)
                } else {
                    format!("Status: {}", it.raw_status)
                }
            });
        push_dedup_attention(
            &mut attention_seen,
            &mut attention_items,
            AttentionItem {
                subject: format!("task:{}", it.id),
                kind,
                severity: AttentionSeverity::ActionNeeded,
                priority: it.priority.clamp(0, 4),
                title: it.title.clone(),
                detail,
                blocks_count: it.blocks_count,
                age_ms: now_ms.saturating_sub(it.stage_entered_ms).max(0),
                primary_action,
                task_id: Some(it.id.clone()),
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: Some(it.source_id.clone()),
                executor_id: Some(it.executor_id.clone()),
            },
        );
    }

    let all_active_by_id: HashMap<&str, &CanonicalItem> = snap
        .items
        .iter()
        .filter(|it| it.stage.is_active())
        .map(|it| (it.id.as_str(), it))
        .collect();
    let mut auto_fixing: Vec<AutoFixingItem> = Vec::new();
    for b in &snap.bindings {
        if executor_filter.is_some_and(|ef| {
            b.executor_id.as_deref().is_some_and(|be| be != ef)
                || (b.executor_id.is_none() && ef != snap.default_store_exec_id)
        }) {
            continue;
        }
        if !binding_matches_source_filter(
            b.source_id.as_deref(),
            b.suite_id.is_some(),
            source_filter,
        ) {
            continue;
        }
        if b.triage.is_pending_at(now_ms) {
            let src_label = b.source_id.as_deref().unwrap_or("flywheel");
            push_dedup_attention(
                &mut attention_seen,
                &mut attention_items,
                AttentionItem {
                    subject: format!("binding:{}", b.binding_id),
                    kind: AttentionKind::Triage,
                    severity: AttentionSeverity::ActionNeeded,
                    priority: b.priority.clamp(0, 4),
                    title: b.title.clone(),
                    detail: format!("Awaiting triage from {src_label}"),
                    blocks_count: 0,
                    age_ms: (now_ms - b.created_at_ms).max(0),
                    primary_action: "accept_triage",
                    task_id: None,
                    binding_id: Some(b.binding_id.clone()),
                    expected_revision: b.expected_revision.clone(),
                    suite_id: b.suite_id.clone(),
                    source_id: b.source_id.clone(),
                    executor_id: b.executor_id.clone(),
                },
            );
        } else if b.triage == BindingTriageKind::Fixing && !b.execution_terminal {
            let linked = b
                .execution_id
                .as_deref()
                .and_then(|tid| all_active_by_id.get(tid).copied());
            let task_stalled = linked.is_some_and(|it| {
                it.dispatch_parked
                    || matches!(
                        it.queued_bucket,
                        Some(QueuedBucket::AttentionBlocked | QueuedBucket::Stopped)
                    )
            });
            if task_stalled {
                continue;
            }
            auto_fixing.push(AutoFixingItem {
                subject: format!("binding:{}", b.binding_id),
                kind: "triage_fix",
                title: b.title.clone(),
                binding_id: Some(b.binding_id.clone()),
                expected_revision: b.expected_revision.clone(),
                source_id: b.source_id.clone(),
                suite_id: b.suite_id.clone(),
                task_id: b.execution_id.clone(),
                task_title: linked.map(|t| t.title.clone()),
                task_stage: linked.map(|t| t.stage.as_str()),
                task_status: linked.map(|t| t.raw_status.clone()),
                task_owner: linked.and_then(|t| t.owner.clone()),
                change_ref: linked.and_then(|t| t.change_ref.clone()),
                age_ms: (now_ms - b.updated_at_ms).max(0),
            });
        }
    }
    for it in active_items_by_id.values().copied() {
        if it.conflict_peeled
            && !it.dispatch_parked
            && !matches!(
                it.queued_bucket,
                Some(QueuedBucket::AttentionBlocked | QueuedBucket::Stopped)
            )
        {
            auto_fixing.push(AutoFixingItem {
                subject: format!("peel:{}", it.id),
                kind: "conflict_peel",
                title: format!("Auto-rebasing peeled change for {}", it.id),
                binding_id: None,
                expected_revision: None,
                source_id: Some(it.source_id.clone()),
                suite_id: None,
                task_id: Some(it.id.clone()),
                task_title: Some(it.title.clone()),
                task_stage: Some(it.stage.as_str()),
                task_status: Some(it.raw_status.clone()),
                task_owner: it.owner.clone(),
                change_ref: it.change_ref.clone(),
                age_ms: now_ms.saturating_sub(it.updated_at_ms).max(0),
            });
        }
    }

    let active_non_stopped_wip = active_wip.saturating_sub(stopped_count);
    let submit_active = snap.active_prep.is_some();
    let FinalizedVerdict {
        state: verdict_state,
        severity: verdict_severity,
        headline: verdict_headline,
        needs_you_count,
        blocking_count,
        action_needed_count,
        attention_by_kind,
        oldest_waiting_age_ms,
        attention_items_total,
        attention_items_truncated,
        auto_fixing_total,
        auto_fixing_truncated,
    } = finalize_verdict(
        &mut attention_items,
        &mut auto_fixing,
        pending_triage_count,
        materialized_pending_triage,
        active_non_stopped_wip,
        submit_active,
        submitted_count,
    );

    display_items.sort_by(|a, b| match (a.stage.is_active(), b.stage.is_active()) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (true, true) => a
            .priority
            .cmp(&b.priority)
            .then_with(|| b.stage.cmp(&a.stage))
            .then_with(|| a.stage_entered_ms.cmp(&b.stage_entered_ms))
            .then_with(|| a.id.cmp(&b.id)),
        (false, false) => b
            .landed_ms
            .unwrap_or(b.stage_entered_ms)
            .cmp(&a.landed_ms.unwrap_or(a.stage_entered_ms))
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| a.id.cmp(&b.id)),
    });
    let items_total = display_items.len();
    let items_truncated = items_total > MAX_ACTIVE_ITEMS_RETURNED;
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
                "stage_age_ms": now_ms.saturating_sub(it.stage_entered_ms).max(0),
                "total_age_ms": it.landed_ms.unwrap_or(now_ms).saturating_sub(it.created_ms).max(0),
                "batch_tier": it.batch_tier.as_str(),
                "change_ref": it.change_ref,
                "url": it.url,
                "updated_at_ms": it.updated_at_ms,
                "queued_bucket": it.queued_bucket,
                "blocks_count": it.blocks_count,
                "blocker": it.blocker,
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
                "enabled": meta.enabled,
                "stack_layer": meta.stack_layer,
                "shadowed_layers": meta.shadowed_layers,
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
        .map(|(id, meta)| {
            let (act, lnd) = src_stats.get(id.as_str()).copied().unwrap_or((0, 0));
            json!({
                "id": id,
                "label": meta.label,
                "kind": meta.kind,
                "triage": meta.triage,
                "executor": meta.executor,
                "enabled": meta.enabled,
                "stack_layer": meta.stack_layer,
                "shadowed_layers": meta.shadowed_layers,
                "active_count": act,
                "landed_count": lnd,
            })
        })
        .collect();
    let cfg_execs: Vec<Value> = snap
        .configured_executors
        .iter()
        .map(|e| json!({"id": e.id, "label": e.label, "kind": e.kind, "enabled": e.enabled, "stack_layer": e.stack_layer, "shadowed_layers": e.shadowed_layers}))
        .collect();
    let cfg_srcs: Vec<Value> = snap
        .configured_sources
        .iter()
        .map(|s| json!({"id": s.id, "label": s.label, "kind": s.kind, "triage": s.triage, "executor": s.executor, "enabled": s.enabled, "stack_layer": s.stack_layer, "shadowed_layers": s.shadowed_layers}))
        .collect();

    let th = &snap.train_health;
    let submit_lane_state = if th.merge_paused {
        "paused"
    } else if th.baseline_red.is_some() {
        "baseline_red"
    } else if th.merge_backoff_until_ms.is_some_and(|u| u > now_ms) {
        "backoff"
    } else {
        snap.active_prep
            .as_ref()
            .and_then(|v| v.get("phase").and_then(Value::as_str))
            .unwrap_or(if approved_count > 0 { "draining" } else { "idle" })
    };
    let promote_lane_state = if th.promote_paused {
        "paused"
    } else if th.blocked_culprit_rev.is_some() {
        "blocked"
    } else if submitted_count > 0 {
        "promoting"
    } else {
        "idle"
    };
    let mt = project_merge_train_metrics(&snap.merge_train_events, window_start_ms, now_ms);
    let mt_pass_pct = (mt.batches_assembled > 0).then(|| {
        round2((mt.batches_submitted as f64 / mt.batches_assembled as f64) * 100.0).min(100.0)
    });
    let compute_ms = round2(started.elapsed().as_secs_f64() * 1000.0);

    let verdict_json = json!({
        "state": verdict_state,
        "severity": verdict_severity,
        "headline": verdict_headline,
        "needs_you_count": needs_you_count,
        "blocking_count": blocking_count,
        "action_needed_count": action_needed_count,
        "auto_fixing_count": auto_fixing_total,
        "by_kind": attention_by_kind,
        "oldest_waiting_age_ms": oldest_waiting_age_ms,
        "active_suites_count": snap.active_suites_count,
        "clean_suites_count": snap.clean_suites_count,
        "live_promoted_rev": snap.last_promoted_rev,
        "last_promoted_binary_rev": snap.last_promoted_binary_rev,
    });
    let mut summary_map = Map::with_capacity(48);
    summary_map.insert("needs_you_count".into(), json!(needs_you_count));
    summary_map.insert("blocking_count".into(), json!(blocking_count));
    summary_map.insert("action_needed_count".into(), json!(action_needed_count));
    summary_map.insert("auto_fixing_count".into(), json!(auto_fixing_total));
    summary_map.insert("pending_triage_count".into(), json!(pending_triage_count));
    summary_map.insert("triage_counts".into(), json!(triage_counts));
    summary_map.insert("active_wip".into(), json!(active_wip));
    summary_map.insert("queued".into(), json!(queued_count));
    summary_map.insert("ready".into(), json!(ready_count));
    summary_map.insert("dag_waiting".into(), json!(dag_waiting_count));
    summary_map.insert("attention_blocked".into(), json!(attention_blocked_count));
    summary_map.insert("stopped".into(), json!(stopped_count));
    summary_map.insert("oldest_ready_age_ms".into(), json!(oldest_ready_age_ms));
    summary_map.insert("todo_count".into(), json!(todo_count));
    summary_map.insert("blocked_count".into(), json!(blocked_count));
    summary_map.insert("working".into(), json!(working_count));
    summary_map.insert("in_review".into(), json!(in_review_count));
    summary_map.insert("in_flight".into(), json!(in_flight_count));
    summary_map.insert("workers_active".into(), json!(workers_active));
    summary_map.insert("workers_max".into(), json!(workers_max));
    summary_map.insert("reviewers_active".into(), json!(reviewers_active));
    summary_map.insert("approved".into(), json!(approved_count));
    summary_map.insert("approved_in_batch".into(), json!(approved_in_batch));
    summary_map.insert("approved_waiting_batch".into(), json!(approved_waiting_batch));
    summary_map.insert("submitted".into(), json!(submitted_count));
    summary_map.insert("promoting_targets".into(), json!(promoting_targets));
    summary_map.insert("promoting_target_tip".into(), json!(promoting_target_tip));
    summary_map.insert("promoting_refs".into(), json!(promoting_refs));
    summary_map.insert("live_promoted_rev".into(), json!(snap.last_promoted_rev));
    summary_map.insert(
        "last_promoted_binary_rev".into(),
        json!(snap.last_promoted_binary_rev),
    );
    summary_map.insert("landed_in_window".into(), json!(landed_in_window));
    summary_map.insert("landed_by_tier".into(), tier_counts_json(landed_tiers));
    summary_map.insert("landed_today".into(), json!(landed_today_local));
    summary_map.insert("landed_today_local".into(), json!(landed_today_local));
    summary_map.insert("landed_today_utc".into(), json!(landed_today_utc));
    summary_map.insert("landed_last_1h".into(), json!(landed_last_1h));
    summary_map.insert("landed_all_time".into(), json!(landed_all_time));
    summary_map.insert(
        "closed_no_change_in_window".into(),
        json!(closed_no_change_in_window),
    );
    summary_map.insert(
        "closed_no_change_all_time".into(),
        json!(closed_no_change_all_time),
    );
    summary_map.insert(
        "closed_no_change_by_reason".into(),
        json!(closed_no_change_by_reason),
    );
    summary_map.insert("total_done".into(), json!(total_done));
    summary_map.insert("changes_per_hr".into(), json!(changes_per_hr));
    summary_map.insert("rolling_changes_per_hr".into(), json!(rolling_changes_per_hr));
    summary_map.insert(
        "bottleneck_stage".into(),
        json!(bottleneck_stage.map(PipelineStage::as_str)),
    );
    summary_map.insert("bottleneck_reason".into(), json!(bottleneck_reason));
    summary_map.insert("cycle_sample_count".into(), json!(cycle_samples.len()));
    summary_map.insert(
        "median_cycle_ms".into(),
        json!(percentile_ms(&cycle_samples, 0.50)),
    );
    summary_map.insert(
        "p90_cycle_ms".into(),
        json!(percentile_ms(&cycle_samples, 0.90)),
    );
    summary_map.insert("post_recovery_cycle".into(), json!(post_recovery_cycle));

    let lane_health_json = json!({
        "submit_lane": {
            "state": submit_lane_state,
            "paused": th.merge_paused,
            "pause_reason": th.merge_pause_reason,
            "paused_by": th.merge_paused_by,
            "queued": approved_count,
            "in_batch": approved_in_batch,
            "waiting_batch": approved_waiting_batch,
            "active": usize::from(submit_active),
            "active_prep": snap.active_prep,
            "baseline_red": th.baseline_red,
            "backoff_until_ms": th.merge_backoff_until_ms.filter(|&u| u > now_ms),
            "consecutive_errors": th.merge_consecutive_errors,
            "last_error": th.merge_last_error,
        },
        "promote_lane": {
            "state": promote_lane_state,
            "paused": th.promote_paused,
            "pause_reason": th.promote_pause_reason,
            "paused_by": th.promote_paused_by,
            "promoting": submitted_count,
            "promoting_targets": promoting_targets,
            "target_tip": promoting_target_tip,
            "live_promoted_rev": snap.last_promoted_rev,
            "last_promoted_rev": snap.last_promoted_rev,
            "last_promoted_binary_rev": snap.last_promoted_binary_rev,
            "blocked_culprit_rev": th.blocked_culprit_rev,
            "last_error": th.promote_last_error,
        },
        "merge_train": {
            "window": window.as_str(),
            "batches_assembled": mt.batches_assembled,
            "batches_submitted": mt.batches_submitted,
            "batches_promoted": mt.batches_promoted,
            "pass_pct": mt_pass_pct,
            "tasks_peeled": mt.peeled_conflicts,
            "tasks_peeled_unit": "tasks",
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
            "label": circuit_breaker_label,
            "parked_count": disp.parked_count,
            "parked_items": parked_items_json,
            "stopped_count": stopped_count,
            "circuit_open": disp.circuit_open,
            "external_pause_active": disp.external_pause_active,
        },
        "per_executor": per_exec_health,
    });

    json!({
        "window": window.as_str(),
        "executor": executor_filter.unwrap_or("all"),
        "source": source_filter.unwrap_or("all"),
        "tz_offset_min": tz_offset_min,
        "today_start_ms": local_day_start_ms,
        "now_ms": now_ms,
        "compute_ms": compute_ms,
        "warming": snap.warming,
        "truncated": snap.truncated,
        "snapshot_gen": snap.generation,
        "stale_after_ms": STALE_SNAPSHOT_AFTER_MS,
        "verdict": verdict_json,
        "triage_counts": triage_counts,
        "health_triage_counts": health_triage_counts,
        "attention_items_total": attention_items_total,
        "attention_items_truncated": attention_items_truncated,
        "attention_items": attention_items,
        "auto_fixing_total": auto_fixing_total,
        "auto_fixing_truncated": auto_fixing_truncated,
        "auto_fixing": auto_fixing,
        "executors": executors_json,
        "sources": sources_json,
        "configured_executors": cfg_execs,
        "configured_sources": cfg_srcs,
        "summary": Value::Object(summary_map),
        "stages": stages_json,
        "pressure_series": {
            "bucket_ms": p_step,
            "buckets": pressure_buckets,
        },
        "throughput_series": {
            "bucket_ms": tp_step,
            "buckets": throughput_buckets,
        },
        "lane_health": lane_health_json,
        "items_total": items_total,
        "items_truncated": items_truncated,
        "items": items_json,
    })
}

fn project_and_cache(
    snap: &FlywheelBaseSnapshot,
    store_path: &std::path::Path,
    window: FlywheelWindow,
    executor: Option<&str>,
    source: Option<&str>,
    tz_offset_min: i32,
    now_ms: i64,
) -> Result<EncodedPayload, ApiErr> {
    let val = project_dashboard_json_with_tz(snap, window, executor, source, tz_offset_min, now_ms);
    let raw = Bytes::from(
        serde_json::to_vec(&val)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    let payload = EncodedPayload { raw, gzip };
    store_encoded_dashboard(
        crate::flywheel_index::DashboardCacheScope {
            store_path,
            window: window.as_str(),
            executor,
            source,
            tz_offset_min,
        },
        snap.generation,
        now_ms,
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
    let tz_offset_min =
        parse_tz_offset_min(q.get("tz_offset_min").map(String::as_str)).map_err(ApiErr::bad)?;
    let store_id = extract_store_id_param(&q, None)?;
    let MountedStore {
        store, store_path, ..
    } = resolve_target_store(&s, store_id.as_deref())?;

    let (payload, needs_refresh) = match lookup_dashboard_swr(
        &store_path,
        window.as_str(),
        executor.as_deref(),
        source.as_deref(),
        tz_offset_min,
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
                tz_offset_min,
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
                    tz_offset_min,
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
