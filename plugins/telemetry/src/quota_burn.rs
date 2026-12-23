//! Reset-epoch quota burn-rate calculator, snapshot derivation/retention, and vendor-neutral
//! typed [`QuotaProfileMeta`] drilldown helpers for `quota_profiles` and `quota_snapshots`.

use crate::events::{
    CapabilityValue, DerivationKind, GuardrailAxis, QuotaConstraint, QuotaProfile, QuotaSnapshot,
    UnavailableReason,
};
use crate::usage_events_store::{query_quota_snapshots_on_target, QuotaSnapshotRecord};
use impromptu_core::redact::redact_secrets;
use impromptu_store::{Caller, CommitOp, Filter, OrderBy, Store, TableQuery};
use impromptu_turn::QuotaWindow;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Trailing lookback window (6 hours) used for reset-epoch burn-rate estimation.
pub const QUOTA_BURN_WINDOW_MS: i64 = 6 * 3_600_000;
/// Display label for [`QUOTA_BURN_WINDOW_MS`].
pub const QUOTA_BURN_WINDOW_LABEL: &str = "6h";
/// Minimum elapsed span (5 minutes) within a single reset epoch required to report a burn rate.
pub const QUOTA_BURN_MIN_SPAN_MS: i64 = 5 * 60_000;
/// Upward jump in `remaining_fraction` (`+5pp`) that starts a new reset epoch even if `reset_at_ms`
/// was omitted or unchanged across samples.
pub const QUOTA_RESET_JUMP_FRACTION: f64 = 0.05;
/// Forward shift in `reset_at_ms` (`> 60s`) that marks a new reset cycle (tolerating minor clock
/// jitter on computed `now + reset_after` timestamps within the same cycle).
pub const QUOTA_RESET_CYCLE_TOLERANCE_MS: i64 = 60_000;
/// Cap on extrapolated exhaustion ETA (30 days) so near-zero burn rates do not overflow.
pub const MAX_ETA_EXHAUST_MS: i64 = 30 * 86_400_000;

/// Canonical trailing-5-minute evaluation window (`300_000 ms`) for shared-pool guardrails & dials.
pub const TRAILING_5M_WINDOW_MS: i64 = 5 * 60_000;
pub use impromptu_turn::quota_contract::QUOTA_SNAPSHOT_RETENTION_MS;
/// Maximum retained `quota_snapshots` rows per `(bucket_key, constraint_id)` pair.
pub const MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT: usize = 2_000;
/// Hard ceiling on per-query `quota_snapshots` rows returned over RPC/HTTP.
pub const MAX_QUOTA_SNAPSHOT_QUERY_LIMIT: usize = 5_000;
/// Reserved `models.quota_dial` value forcing generic max constraint-pressure dial mode.
pub const QUOTA_DIAL_DEFAULT_MODE: &str = "default";

const MS_PER_HOUR: f64 = 3_600_000.0;
const PRUNE_BATCH_LIMIT: usize = 500;

/// Reset-epoch burn-rate estimate for a single `(bucket_key, constraint_id)` series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConstraintBurnEstimate {
    /// Non-negative hourly depletion rate (`fraction / hour`), or explicit
    /// `Unavailable { reason: NoSamplesInEpoch }` when fewer than 2 samples (or `< 5m` span)
    /// exist inside the active reset epoch.
    pub burn_rate_per_hour: CapabilityValue<f64>,
    /// Projected milliseconds until `remaining_fraction` reaches `0.0` at `burn_rate_per_hour`,
    /// `Some(0)` when already exhausted, or `None` when burn is `0` or `Unavailable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_to_exhaust_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch_start_ms: Option<i64>,
    pub epoch_samples: usize,
    pub reset_detected: bool,
}

impl ConstraintBurnEstimate {
    pub fn no_samples(reset_detected: bool, epoch_start_ms: Option<i64>, samples: usize) -> Self {
        Self {
            burn_rate_per_hour: CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
            eta_to_exhaust_ms: None,
            epoch_start_ms,
            epoch_samples: samples,
            reset_detected,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BurnPoint {
    ts_ms: i64,
    remaining: f64,
    reset_at_ms: Option<i64>,
}

fn is_reset_epoch_boundary(prev: BurnPoint, next: BurnPoint) -> bool {
    if next.remaining - prev.remaining > QUOTA_RESET_JUMP_FRACTION {
        return true;
    }
    match (prev.reset_at_ms, next.reset_at_ms) {
        (Some(pr), Some(nr)) if pr > 0 && nr > 0 => {
            if nr.saturating_sub(pr) > QUOTA_RESET_CYCLE_TOLERANCE_MS {
                return true;
            }
            pr <= next.ts_ms && nr > next.ts_ms
        }
        (Some(pr), None) if pr > 0 && pr <= next.ts_ms => true,
        _ => false,
    }
}

/// Computes `eta_to_exhaust_ms` from current `remaining_fraction` and non-negative
/// `burn_rate_per_hour` (fraction/hour).
pub fn compute_eta_to_exhaust_ms(
    remaining_fraction: Option<f64>,
    burn_rate_per_hour: Option<f64>,
) -> Option<i64> {
    let rem = remaining_fraction.filter(|r| r.is_finite())?.clamp(0.0, 1.0);
    if rem <= 0.0 {
        return Some(0);
    }
    let rate = burn_rate_per_hour.filter(|b| b.is_finite() && *b > 0.0)?;
    let eta_f = (rem / rate) * MS_PER_HOUR;
    if !eta_f.is_finite() || eta_f <= 0.0 || eta_f > MAX_ETA_EXHAUST_MS as f64 {
        return None;
    }
    Some((eta_f.round() as i64).clamp(0, MAX_ETA_EXHAUST_MS))
}

/// Computes the reset-epoch burn rate and exhaustion ETA for one constraint from arbitrary
/// [`QuotaSnapshot`] history (which may be unsorted and span multiple reset boundaries).
///
/// Never produces a negative burn rate and never divides across a reset boundary (`reset_at_ms`
/// advance or `> +5pp` upward jump in `remaining_fraction`).
pub fn compute_reset_epoch_burn(
    snapshots: &[QuotaSnapshot],
    current_remaining_fraction: Option<f64>,
    current_reset_at_ms: Option<i64>,
    now_ms: i64,
) -> ConstraintBurnEstimate {
    // If the constraint's own reset timestamp has already passed without a post-reset sample,
    // the prior cycle's slope no longer applies.
    if current_reset_at_ms.is_some_and(|r| r > 0 && r <= now_ms) {
        return ConstraintBurnEstimate::no_samples(true, None, 0);
    }

    let window_start = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
    let mut pts: Vec<BurnPoint> = snapshots
        .iter()
        .filter(|s| s.ts_ms >= window_start && s.ts_ms <= now_ms)
        .filter_map(|s| {
            let rem = s.effective_remaining_fraction()?;
            if !rem.is_finite() {
                return None;
            }
            Some(BurnPoint {
                ts_ms: s.ts_ms,
                remaining: rem.clamp(0.0, 1.0),
                reset_at_ms: s.reset_at_ms.filter(|&r| r > 0),
            })
        })
        .collect();
    if pts.is_empty() {
        let mut est = ConstraintBurnEstimate::no_samples(false, None, 0);
        if current_remaining_fraction.is_some_and(|r| r.is_finite() && r <= 0.0) {
            est.eta_to_exhaust_ms = Some(0);
        }
        return est;
    }

    pts.sort_by_key(|p| p.ts_ms);
    // Collapse duplicate timestamps to their latest sample.
    let mut dedup: Vec<BurnPoint> = Vec::with_capacity(pts.len());
    for pt in pts {
        if let Some(last) = dedup.last_mut() {
            if last.ts_ms == pt.ts_ms {
                *last = pt;
                continue;
            }
        }
        dedup.push(pt);
    }

    let mut epoch_idx = 0usize;
    let mut reset_detected = false;
    for i in 1..dedup.len() {
        if is_reset_epoch_boundary(dedup[i - 1], dedup[i]) {
            epoch_idx = i;
            reset_detected = true;
        }
    }

    let epoch = &dedup[epoch_idx..];
    let last = epoch[epoch.len() - 1];
    // Reject if the latest sample belonged to a cycle that already reset before `now_ms` or
    // before `current_reset_at_ms`.
    if let Some(lr) = last.reset_at_ms {
        if lr <= now_ms
            || current_reset_at_ms
                .is_some_and(|cr| cr.saturating_sub(lr) > QUOTA_RESET_CYCLE_TOLERANCE_MS)
        {
            return ConstraintBurnEstimate::no_samples(true, None, 0);
        }
    }
    // Also detect an unsnapshotted live upward jump between `last` and `current_remaining_fraction`.
    if let Some(cur_rem) = current_remaining_fraction.filter(|r| r.is_finite()) {
        if cur_rem.clamp(0.0, 1.0) - last.remaining > QUOTA_RESET_JUMP_FRACTION {
            return ConstraintBurnEstimate::no_samples(true, Some(now_ms), 1);
        }
    }

    let first = epoch[0];
    let effective_rem = current_remaining_fraction.or(Some(last.remaining));
    if epoch.len() < 2 || last.ts_ms.saturating_sub(first.ts_ms) < QUOTA_BURN_MIN_SPAN_MS {
        let mut est =
            ConstraintBurnEstimate::no_samples(reset_detected, Some(first.ts_ms), epoch.len());
        if effective_rem.is_some_and(|r| r.is_finite() && r <= 0.0) {
            est.eta_to_exhaust_ms = Some(0);
        }
        return est;
    }

    let elapsed_hours = (last.ts_ms - first.ts_ms) as f64 / MS_PER_HOUR;
    // Sub-threshold upward jitter (`<= 5pp`) clamps cleanly to `0.0` (never negative).
    let delta = (first.remaining - last.remaining).max(0.0);
    let raw_rate = if elapsed_hours > 0.0 { (delta / elapsed_hours).max(0.0) } else { 0.0 };
    let rate = if raw_rate.is_finite() { (raw_rate * 100_000.0).round() / 100_000.0 } else { 0.0 };
    let eta = compute_eta_to_exhaust_ms(effective_rem, Some(rate));
    ConstraintBurnEstimate {
        burn_rate_per_hour: CapabilityValue::derived(
            rate,
            DerivationKind::QuotaSlopeWithinResetEpoch,
            last.ts_ms,
        ),
        eta_to_exhaust_ms: eta,
        epoch_start_ms: Some(first.ts_ms),
        epoch_samples: epoch.len(),
        reset_detected,
    }
}

/// Applies reset-epoch burn-rate estimates to a single [`QuotaConstraint::RollingBudget`], keeping
/// `burn_pct_per_hr` (`0.0..=100.0+` %/hr) non-negative and setting `None` when the current reset
/// epoch has `< 2` samples or `< 5m` span.
pub fn apply_reset_epoch_burn(
    constraint: &mut QuotaConstraint,
    snapshots: &[QuotaSnapshot],
    now_ms: i64,
) -> Option<ConstraintBurnEstimate> {
    let QuotaConstraint::RollingBudget {
        remaining_fraction,
        remaining_units,
        limit_units,
        reset_at_ms,
        burn_pct_per_hr,
        eta_to_exhaust_ms,
        ..
    } = constraint
    else {
        return None;
    };
    let cur_rem = remaining_fraction.or_else(|| match (*remaining_units, *limit_units) {
        (Some(rem), Some(lim)) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
        _ => None,
    });
    let est = compute_reset_epoch_burn(snapshots, cur_rem, *reset_at_ms, now_ms);
    *burn_pct_per_hr =
        est.burn_rate_per_hour.value().copied().map(|r| ((r * 100.0) * 1_000.0).round() / 1_000.0);
    *eta_to_exhaust_ms = est.eta_to_exhaust_ms;
    Some(est)
}

/// Hydrates reset-epoch burn rates across every `RollingBudget` constraint on `profile` from
/// `target` (`telemetry.db`).
pub fn hydrate_profile_burn_from_store(
    target: &Store,
    profile: &mut QuotaProfile,
    now_ms: i64,
) -> Result<BTreeMap<String, ConstraintBurnEstimate>, String> {
    let mut estimates = BTreeMap::new();
    let has_rolling =
        profile.constraints.iter().any(|c| matches!(c, QuotaConstraint::RollingBudget { .. }));
    if !has_rolling {
        return Ok(estimates);
    }
    let since_ms = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS).max(0);
    for c in &mut profile.constraints {
        if !matches!(c, QuotaConstraint::RollingBudget { .. }) {
            continue;
        }
        let cid = c.constraint_id().to_string();
        let snaps = query_quota_snapshots_on_target(
            target,
            Some(&profile.bucket_key),
            Some(&cid),
            since_ms,
            Some(now_ms),
            MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT,
        )?;
        if let Some(est) = apply_reset_epoch_burn(c, &snaps, now_ms) {
            estimates.insert(cid, est);
        }
    }
    Ok(estimates)
}

#[derive(Debug, Default, Clone, Copy)]
struct LocalRateTotals {
    requests: i64,
    input_total: i64,
    input_uncached: i64,
    output_total: i64,
    weighted_units: f64,
    last_ts_ms: i64,
}

/// Overlays real-time `local_mine` trailing-window rates from local `usage_rollups_1m` onto
/// `SharedPoolGuardrail` axes whose `local_mine` is currently `Unavailable`, never mutating
/// `account_mine` or `pool_total` and tagging fallback shares with
/// [`DerivationKind::AccountFallbackToLocalMine`].
pub fn overlay_local_mine_from_rollups(
    target: &Store,
    profiles: &mut [QuotaProfile],
    now_ms: i64,
) -> Result<(), String> {
    let mut max_window_ms: i64 = 0;
    for p in profiles.iter() {
        for c in &p.constraints {
            if let QuotaConstraint::SharedPoolGuardrail { window_ms, axes, .. } = c {
                if axes.iter().any(|a| a.local_mine.is_unavailable()) {
                    max_window_ms = max_window_ms.max(*window_ms);
                }
            }
        }
    }
    if max_window_ms <= 0 {
        return Ok(());
    }
    let since_bucket = (now_ms.saturating_sub(max_window_ms).max(0) / 60_000) * 60_000;
    let rows = crate::rollups_store::query_rollup_tier_rows(
        target,
        crate::rollups_store::RollupTier::M1,
        since_bucket,
        Some(now_ms),
    )?;
    if rows.is_empty() {
        return Ok(());
    }

    for p in profiles.iter_mut() {
        let mut updated_axes = false;
        for c in &mut p.constraints {
            let QuotaConstraint::SharedPoolGuardrail { window_ms, axes, .. } = c else {
                continue;
            };
            if *window_ms <= 0 || !axes.iter().any(|a| a.local_mine.is_unavailable()) {
                continue;
            }
            let win_since = (now_ms.saturating_sub(*window_ms).max(0) / 60_000) * 60_000;
            let mut tot = LocalRateTotals::default();
            let mut matched = false;
            for r in &rows {
                if r.bucket_ts_ms < win_since || r.bucket_key != p.bucket_key {
                    continue;
                }
                matched = true;
                tot.requests = tot.requests.saturating_add(r.http_attempts.max(r.completed_turns));
                let uncached = r
                    .input_uncached
                    .saturating_add(r.cache_write_5m)
                    .saturating_add(r.cache_write_1h)
                    .saturating_add(r.cache_write_other)
                    .saturating_add(r.input_tool_use);
                tot.input_uncached = tot.input_uncached.saturating_add(uncached);
                tot.input_total = tot.input_total.saturating_add(uncached.saturating_add(r.cache_read));
                tot.output_total = tot
                    .output_total
                    .saturating_add(r.output_visible.saturating_add(r.output_thought));
                tot.weighted_units += r.weighted_units.max(0.0);
                tot.last_ts_ms = tot.last_ts_ms.max(r.last_ts_ms);
            }
            if !matched {
                continue;
            }
            let secs = (*window_ms as f64 / 1_000.0).max(1.0);
            let as_of = if tot.last_ts_ms > 0 { tot.last_ts_ms } else { now_ms };
            let r4 = |v: f64| ((v / secs).max(0.0) * 10_000.0).round() / 10_000.0;
            for ax in axes.iter_mut() {
                if !ax.local_mine.is_unavailable() {
                    continue;
                }
                let rate = match ax.axis {
                    crate::events::GuardrailAxisKind::Qps => r4(tot.requests as f64),
                    crate::events::GuardrailAxisKind::InputTps => r4(tot.input_total as f64),
                    crate::events::GuardrailAxisKind::UncachedInputTps => {
                        r4(tot.input_uncached as f64)
                    }
                    crate::events::GuardrailAxisKind::OutputTps => r4(tot.output_total as f64),
                    crate::events::GuardrailAxisKind::WeightedTps => r4(tot.weighted_units),
                };
                ax.with_local_mine_if_missing(CapabilityValue::reported(rate, as_of));
                updated_axes = true;
            }
        }
        if updated_axes {
            if let Some(mut meta) = QuotaProfileMeta::from_profile(p) {
                if !meta.metrics_5m.is_empty() {
                    if let Some(QuotaConstraint::SharedPoolGuardrail { axes, .. }) =
                        p.shared_pool_guardrail()
                    {
                        for ax in axes {
                            if let Some(m) =
                                meta.metrics_5m.iter_mut().find(|m| m.id == ax.axis.as_str())
                            {
                                if m.local_mine.is_none() {
                                    m.local_mine = ax.local_mine.value().copied();
                                }
                                if m.account_mine.is_none() && m.share_usage.is_none() {
                                    m.share_usage = ax.share.value().copied();
                                    m.share_from_local_fallback =
                                        ax.share.value().map(|_| true);
                                }
                            }
                        }
                        if !meta.metrics_5m.is_empty() {
                            if let Ok(metrics_val) = serde_json::to_value(&meta.metrics_5m) {
                                if let Some(Value::Object(obj)) = p.meta.as_mut() {
                                    obj.insert("metrics5m".to_string(), metrics_val);
                                } else if let Ok(next_meta) = meta.to_value() {
                                    p.meta = next_meta;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub use impromptu_turn::quota_contract::snapshots_from_profile;

pub(crate) fn enforce_quota_snapshot_retention(
    target: &Store,
    caller: &Caller,
    actor: &str,
    touched_constraints: &HashSet<(String, String)>,
    reference_now_ms: i64,
) -> Result<usize, String> {
    let mut deleted = 0usize;
    let cutoff = reference_now_ms.saturating_sub(QUOTA_SNAPSHOT_RETENTION_MS);
    if cutoff > 0 {
        loop {
            let expired = target.table_query::<QuotaSnapshotRecord>(
                TableQuery::new()
                    .filter(Filter::lt("ts_ms", cutoff))
                    .order_by(OrderBy::asc("ts_ms"))
                    .order_by(OrderBy::asc("id"))
                    .limit(PRUNE_BATCH_LIMIT),
            )?;
            if expired.is_empty() {
                break;
            }
            let n = expired.len();
            let ops: Vec<CommitOp> = expired
                .into_iter()
                .map(|r| CommitOp::table_delete::<QuotaSnapshotRecord>(actor, r.id, true))
                .collect();
            target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
            deleted += n;
            if n < PRUNE_BATCH_LIMIT {
                break;
            }
        }
    }

    for (bucket_key, constraint_id) in touched_constraints {
        let fetch_cap = MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT.saturating_add(PRUNE_BATCH_LIMIT);
        loop {
            let rows = target.table_query::<QuotaSnapshotRecord>(
                TableQuery::new()
                    .filter(Filter::eq("bucket_key", bucket_key.as_str()))
                    .filter(Filter::eq("constraint_id", constraint_id.as_str()))
                    .order_by(OrderBy::desc("ts_ms"))
                    .order_by(OrderBy::desc("id"))
                    .limit(fetch_cap),
            )?;
            if rows.len() <= MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT {
                break;
            }
            let total = rows.len();
            let ops: Vec<CommitOp> = rows
                .into_iter()
                .skip(MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT)
                .map(|r| CommitOp::table_delete::<QuotaSnapshotRecord>(actor, r.id, true))
                .collect();
            let n = ops.len();
            target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
            deleted += n;
            if total < fetch_cap {
                break;
            }
        }
    }

    Ok(deleted)
}

// ── Vendor-neutral typed drilldown metadata on QuotaProfile.meta ──────────────────────────────────

fn validate_non_neg_finite(name: &str, v: f64) -> Result<f64, String> {
    if !v.is_finite() || v < 0.0 {
        return Err(format!("quota_profile.meta '{name}' must be finite and non-negative"));
    }
    Ok(v)
}

fn validate_opt_non_neg_finite(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    v.map(|n| validate_non_neg_finite(name, n)).transpose()
}

fn validate_opt_unit_ratio(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => Ok(Some(n)),
        Some(_) => Err(format!("quota_profile.meta '{name}' must be finite in 0.0..=1.0")),
    }
}

fn validate_opt_pct(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(n) if n.is_finite() && (0.0..=100.0).contains(&n) => Ok(Some(n)),
        Some(_) => Err(format!("quota_profile.meta '{name}' must be finite in 0.0..=100.0")),
    }
}

fn clean_opt_str(s: Option<String>) -> Option<String> {
    s.map(|v| redact_secrets(v.trim())).filter(|v| !v.is_empty())
}

fn is_safe_quota_target_route(route: &str) -> bool {
    for prefix in ["?view=quota", "?view=guardrails", "?view=usage"] {
        if let Some(rest) = route.strip_prefix(prefix) {
            return rest.is_empty() || rest.starts_with('&');
        }
    }
    false
}

/// Shared-pool guardrail health state derived from live capacity and error signals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailHealth {
    Healthy,
    Busy,
    Degraded,
    Overloaded,
    #[default]
    Unknown,
}

impl GuardrailHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Busy => "busy",
            Self::Degraded => "degraded",
            Self::Overloaded => "overloaded",
            Self::Unknown => "unknown",
        }
    }
}

/// External documentation or dashboard link attached to a [`QuotaProfileMeta`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaSourceLink {
    pub label: String,
    pub url: String,
}

impl QuotaSourceLink {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.label = redact_secrets(self.label.trim());
        self.url = redact_secrets(self.url.trim());
        if self.label.is_empty() {
            return Err("quota_profile.meta 'sourceLinks.label' must not be empty".into());
        }
        let lower = self.url.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            return Err("quota_profile.meta 'sourceLinks.url' must be http(s)".into());
        }
        Ok(self)
    }
}

/// Vendor-neutral topbar dial signal published in [`QuotaProfileMeta::dial`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaDialSignal {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger_pct: Option<f64>,
}

impl QuotaDialSignal {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.source = redact_secrets(self.source.trim());
        if self.source.is_empty() {
            return Err("quota_profile.meta 'dial.source' must not be empty".into());
        }
        if self.source.eq_ignore_ascii_case(QUOTA_DIAL_DEFAULT_MODE) {
            return Err(
                "quota_profile.meta 'dial.source' must not use reserved value 'default'".into(),
            );
        }
        self.value = validate_opt_non_neg_finite("dial.value", self.value)?;
        self.cap = validate_opt_non_neg_finite("dial.cap", self.cap)?;
        self.ratio = validate_opt_non_neg_finite("dial.ratio", self.ratio)?;
        self.unit = clean_opt_str(self.unit);
        self.label = clean_opt_str(self.label);
        self.window = clean_opt_str(self.window);
        self.target_pool = clean_opt_str(self.target_pool);
        self.target_route = clean_opt_str(self.target_route);
        if let Some(ref route) = self.target_route {
            if !is_safe_quota_target_route(route) {
                return Err(
                    "quota_profile.meta 'dial.targetRoute' must start with '?view=quota', '?view=guardrails', or '?view=usage'"
                        .into(),
                );
            }
        }
        if self.ts_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'dial.tsMs' must be positive".into());
        }
        if self.stale_after_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'dial.staleAfterMs' must be positive".into());
        }
        self.warn_pct = validate_opt_pct("dial.warnPct", self.warn_pct)?;
        self.danger_pct = validate_opt_pct("dial.dangerPct", self.danger_pct)?;
        if let (Some(w), Some(d)) = (self.warn_pct, self.danger_pct) {
            if w > d {
                return Err("quota_profile.meta 'dial.warnPct' must be <= 'dial.dangerPct'".into());
            }
        }
        Ok(self)
    }

    pub fn is_blocked(&self) -> bool {
        self.cap == Some(0.0) && self.ratio.is_none()
    }

    pub fn resolved_ratio(&self) -> Option<f64> {
        if let Some(r) = self.ratio {
            return Some(r);
        }
        if let (Some(v), Some(c)) = (self.value, self.cap) {
            if c > 0.0 {
                return Some(v / c);
            }
        }
        None
    }
}

/// Trailing-5-minute per-axis telemetry sample for drilldown cards and custom dials.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaMetric5m {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_usage: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_from_local_fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_floor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
}

impl QuotaMetric5m {
    pub fn from_axis(ax: &GuardrailAxis) -> Self {
        let local_mine = ax.local_mine.value().copied();
        let account_mine = ax.account_mine.value().copied();
        let share_from_local_fallback = match &ax.share {
            CapabilityValue::Derived {
                formula: DerivationKind::AccountFallbackToLocalMine,
                ..
            } => Some(true),
            CapabilityValue::Reported { .. } | CapabilityValue::Derived { .. } => Some(false),
            CapabilityValue::Unavailable { .. } => None,
        };
        let ts_ms = [
            ax.account_mine.as_of_ms(),
            ax.pool_total.as_of_ms(),
            ax.local_mine.as_of_ms(),
        ]
        .into_iter()
        .flatten()
        .filter(|&t| t > 0)
        .max();
        Self {
            id: ax.axis.as_str().to_string(),
            label: ax.axis.default_label().to_string(),
            local_mine,
            account_mine,
            level: ax.effective_ceiling(),
            unit: Some(ax.unit.clone().unwrap_or_else(|| ax.axis.default_unit().to_string())),
            share_limit: ax.limit_share,
            share_usage: ax.share.value().copied(),
            share_from_local_fallback,
            pool: ax.pool_total.value().copied(),
            min_floor: ax.min_floor,
            ts_ms,
        }
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = redact_secrets(self.id.trim());
        if self.id.is_empty() {
            return Err("quota_profile.meta 'metrics5m.id' must not be empty".into());
        }
        self.label = redact_secrets(self.label.trim());
        if self.label.is_empty() {
            self.label = self.id.clone();
        }
        self.local_mine = validate_opt_non_neg_finite("metrics5m.localMine", self.local_mine)?;
        self.account_mine =
            validate_opt_non_neg_finite("metrics5m.accountMine", self.account_mine)?;
        self.level = validate_opt_non_neg_finite("metrics5m.level", self.level)?;
        self.unit = clean_opt_str(self.unit);
        self.share_limit = validate_opt_unit_ratio("metrics5m.shareLimit", self.share_limit)?;
        self.share_usage = validate_opt_non_neg_finite("metrics5m.shareUsage", self.share_usage)?;
        self.pool = validate_opt_non_neg_finite("metrics5m.pool", self.pool)?;
        self.min_floor = validate_opt_non_neg_finite("metrics5m.minFloor", self.min_floor)?;
        if self.ts_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'metrics5m.tsMs' must be positive".into());
        }
        Ok(self)
    }

    /// Preferred per-user value (`account_mine`, else `local_mine`).
    pub fn effective_mine(&self) -> Option<f64> {
        self.account_mine.or(self.local_mine)
    }

    pub fn is_blocked_level(&self) -> bool {
        if self.min_floor.is_some_and(|f| f > 0.0) {
            return false;
        }
        match (self.level, self.share_limit) {
            (Some(l), Some(s)) => l == 0.0 && s == 0.0,
            (Some(l), None) => l == 0.0,
            (None, Some(s)) => s == 0.0,
            (None, None) => false,
        }
    }

    pub fn usage_of_level_ratio(&self) -> Option<f64> {
        let mine = self.effective_mine();
        if let (Some(u), Some(l)) = (mine, self.level) {
            if l > 0.0 {
                return Some(u / l);
            }
        }
        if let (Some(su), Some(sl)) = (self.share_usage, self.share_limit) {
            if sl > 0.0 {
                return Some(su / sl);
            }
        }
        if let (Some(u), Some(sl)) = (mine, self.share_limit) {
            if sl > 0.0 && u == 0.0 {
                return Some(0.0);
            }
        }
        None
    }
}

/// 3-series 24h guardrail time-series point (`local_mine_*`, `account_mine_*`, `pool_*` kept
/// strictly separate so real-time local rollups never overwrite delayed upstream account rates).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct GuardrailSeriesPoint {
    pub ts_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_qps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_qps: Option<f64>,
    pub pool_qps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_in_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_in_tps: Option<f64>,
    pub pool_in_tps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_uncached_in_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_uncached_in_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_uncached_in_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_out_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_out_tps: Option<f64>,
    pub pool_out_tps: f64,
}

impl GuardrailSeriesPoint {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.local_mine_qps =
            validate_opt_non_neg_finite("series24h.localMineQps", self.local_mine_qps)?;
        self.account_mine_qps =
            validate_opt_non_neg_finite("series24h.accountMineQps", self.account_mine_qps)?;
        self.pool_qps = validate_non_neg_finite("series24h.poolQps", self.pool_qps)?;
        self.local_mine_in_tps =
            validate_opt_non_neg_finite("series24h.localMineInTps", self.local_mine_in_tps)?;
        self.account_mine_in_tps =
            validate_opt_non_neg_finite("series24h.accountMineInTps", self.account_mine_in_tps)?;
        self.pool_in_tps = validate_non_neg_finite("series24h.poolInTps", self.pool_in_tps)?;
        self.local_mine_uncached_in_tps = validate_opt_non_neg_finite(
            "series24h.localMineUncachedInTps",
            self.local_mine_uncached_in_tps,
        )?;
        self.account_mine_uncached_in_tps = validate_opt_non_neg_finite(
            "series24h.accountMineUncachedInTps",
            self.account_mine_uncached_in_tps,
        )?;
        self.pool_uncached_in_tps = validate_opt_non_neg_finite(
            "series24h.poolUncachedInTps",
            self.pool_uncached_in_tps,
        )?;
        self.local_mine_out_tps =
            validate_opt_non_neg_finite("series24h.localMineOutTps", self.local_mine_out_tps)?;
        self.account_mine_out_tps =
            validate_opt_non_neg_finite("series24h.accountMineOutTps", self.account_mine_out_tps)?;
        self.pool_out_tps = validate_non_neg_finite("series24h.poolOutTps", self.pool_out_tps)?;
        Ok(self)
    }
}

/// 3-series multi-window guardrail summary (`local_mine_*`, `account_mine_*`, `pool_*`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct SlotWindowSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_hours: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_hours: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_requests: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_requests: Option<f64>,
    pub pool_requests: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_errors_429: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_errors_429: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_errors_429: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_tokens_in: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_tokens_in: Option<f64>,
    pub pool_tokens_in: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_tokens_cached: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_tokens_cached: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_uncached_in: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_uncached_in: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_uncached_in: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_tokens_out: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_tokens_out: Option<f64>,
    pub pool_tokens_out: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine_tokens_thought: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine_tokens_thought: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_tokens_thought: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_share_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_share_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_from_local_fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_util_pct: Option<f64>,
}

impl SlotWindowSummary {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.local_mine_requests =
            validate_opt_non_neg_finite("windows.localMineRequests", self.local_mine_requests)?;
        self.account_mine_requests = validate_opt_non_neg_finite(
            "windows.accountMineRequests",
            self.account_mine_requests,
        )?;
        self.pool_requests = validate_non_neg_finite("windows.poolRequests", self.pool_requests)?;
        self.local_mine_errors_429 =
            validate_opt_non_neg_finite("windows.localMineErrors429", self.local_mine_errors_429)?;
        self.account_mine_errors_429 = validate_opt_non_neg_finite(
            "windows.accountMineErrors429",
            self.account_mine_errors_429,
        )?;
        self.pool_errors_429 =
            validate_opt_non_neg_finite("windows.poolErrors429", self.pool_errors_429)?;
        self.local_mine_tokens_in =
            validate_opt_non_neg_finite("windows.localMineTokensIn", self.local_mine_tokens_in)?;
        self.account_mine_tokens_in = validate_opt_non_neg_finite(
            "windows.accountMineTokensIn",
            self.account_mine_tokens_in,
        )?;
        self.pool_tokens_in = validate_non_neg_finite("windows.poolTokensIn", self.pool_tokens_in)?;
        self.local_mine_tokens_cached = validate_opt_non_neg_finite(
            "windows.localMineTokensCached",
            self.local_mine_tokens_cached,
        )?;
        self.account_mine_tokens_cached = validate_opt_non_neg_finite(
            "windows.accountMineTokensCached",
            self.account_mine_tokens_cached,
        )?;
        self.local_mine_uncached_in = validate_opt_non_neg_finite(
            "windows.localMineUncachedIn",
            self.local_mine_uncached_in,
        )?;
        self.account_mine_uncached_in = validate_opt_non_neg_finite(
            "windows.accountMineUncachedIn",
            self.account_mine_uncached_in,
        )?;
        self.pool_uncached_in =
            validate_opt_non_neg_finite("windows.poolUncachedIn", self.pool_uncached_in)?;
        self.local_mine_tokens_out =
            validate_opt_non_neg_finite("windows.localMineTokensOut", self.local_mine_tokens_out)?;
        self.account_mine_tokens_out = validate_opt_non_neg_finite(
            "windows.accountMineTokensOut",
            self.account_mine_tokens_out,
        )?;
        self.pool_tokens_out =
            validate_non_neg_finite("windows.poolTokensOut", self.pool_tokens_out)?;
        self.local_mine_tokens_thought = validate_opt_non_neg_finite(
            "windows.localMineTokensThought",
            self.local_mine_tokens_thought,
        )?;
        self.account_mine_tokens_thought = validate_opt_non_neg_finite(
            "windows.accountMineTokensThought",
            self.account_mine_tokens_thought,
        )?;
        self.pool_tokens_thought =
            validate_opt_non_neg_finite("windows.poolTokensThought", self.pool_tokens_thought)?;
        self.request_share_pct =
            validate_opt_pct("windows.requestSharePct", self.request_share_pct)?;
        self.token_share_pct = validate_opt_pct("windows.tokenSharePct", self.token_share_pct)?;
        self.cache_hit_pct = validate_opt_pct("windows.cacheHitPct", self.cache_hit_pct)?;
        self.ttft_p50_ms = validate_opt_non_neg_finite("windows.ttftP50Ms", self.ttft_p50_ms)?;
        self.decode_util_pct = validate_opt_pct("windows.decodeUtilPct", self.decode_util_pct)?;
        if self.ts_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'windows.tsMs' must be positive".into());
        }
        Ok(self)
    }
}

/// Optional vendor-neutral presentation & drilldown metadata stored in [`QuotaProfile::meta`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaProfileMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_term_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail_health: Option<GuardrailHealth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail_rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dial: Option<QuotaDialSignal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub metrics_5m: Vec<QuotaMetric5m>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series_24h: Vec<GuardrailSeriesPoint>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<QuotaWindow, SlotWindowSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub source_links: Vec<QuotaSourceLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_cadence_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_engine: Option<String>,
}

impl QuotaProfileMeta {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.source = clean_opt_str(self.source);
        self.note = clean_opt_str(self.note);
        self.unit_label = clean_opt_str(self.unit_label);
        self.window_label = clean_opt_str(self.window_label);
        self.short_term_limit = clean_opt_str(self.short_term_limit);
        self.tier = clean_opt_str(self.tier);
        self.service_tier = clean_opt_str(self.service_tier);
        self.request_id = clean_opt_str(self.request_id);
        self.account_user = clean_opt_str(self.account_user);
        self.account_source = clean_opt_str(self.account_source);
        self.pool_source = clean_opt_str(self.pool_source);
        self.guardrail_rule = clean_opt_str(self.guardrail_rule);
        self.guardrail_note = clean_opt_str(self.guardrail_note);
        self.local_engine = clean_opt_str(self.local_engine);
        self.dial = self.dial.map(QuotaDialSignal::normalized).transpose()?;
        self.models = self
            .models
            .into_iter()
            .map(|m| redact_secrets(m.trim()))
            .filter(|m| !m.is_empty())
            .collect();
        self.metrics_5m = self
            .metrics_5m
            .into_iter()
            .map(QuotaMetric5m::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        self.series_24h = self
            .series_24h
            .into_iter()
            .map(GuardrailSeriesPoint::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        let mut clean_windows = BTreeMap::new();
        for (k, v) in self.windows {
            clean_windows.insert(k, v.normalized()?);
        }
        self.windows = clean_windows;
        self.source_links = self
            .source_links
            .into_iter()
            .map(QuotaSourceLink::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        if self.refresh_cadence_ms.is_some_and(|ms| ms <= 0) {
            return Err("quota_profile.meta 'refreshCadenceMs' must be positive".into());
        }
        Ok(self)
    }

    pub fn to_value(&self) -> Result<Option<Value>, String> {
        let clean = self.clone().normalized()?;
        if clean.is_empty() {
            return Ok(None);
        }
        serde_json::to_value(clean).map(Some).map_err(|e| e.to_string())
    }

    pub fn from_profile(profile: &QuotaProfile) -> Option<Self> {
        let raw = profile.meta.as_ref()?;
        serde_json::from_value::<Self>(raw.clone()).ok().and_then(|m| m.normalized().ok())
    }
}
