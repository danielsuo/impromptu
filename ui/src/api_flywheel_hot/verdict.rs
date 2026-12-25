//! Canonical 3-state `FlywheelVerdict`, `AttentionItem` (`Needs You`), `AutoFixingItem`
//! (`Swarm Auto-Fixing`), windowing, and timezone/revision KPI primitives (`specs/flywheel.md`
//! §§2.1–2.2, §2.4, `M1.2`, `OD-4`).
//!
//! Pure domain module: zero filesystem/network I/O and zero UI-layer dependencies so
//! `/api/flywheel/dashboard`, future `M2.1` control APIs, and `M3.3` glanceable `imp.view@1`
//! blocks share one canonical verdict and attention-ranking contract.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// Cap on `attention_items[]` serialized per response (`attention_items_total` stays exact).
pub const MAX_ATTENTION_ITEMS_RETURNED: usize = 100;
/// Cap on `auto_fixing[]` serialized per response (`auto_fixing_total` stays exact).
pub const MAX_AUTO_FIXING_RETURNED: usize = 100;
/// Queue SLA before runnable `ready` items raise a `queued` bottleneck (`specs/flywheel.md` §2.2).
pub const QUEUE_READY_SLA_MS: i64 = 45 * 60_000;
/// Merge-train consecutive error threshold for `Needs You` attention (`specs/flywheel.md` §2.4).
pub const MERGE_TRAIN_ERROR_THRESHOLD: u32 = 3;
/// Valid viewer timezone offset range in minutes east of UTC (`UTC-14:00..=UTC+14:00`).
pub const MIN_TZ_OFFSET_MIN: i32 = -840;
/// Upper bound of valid viewer timezone offsets in minutes east of UTC.
pub const MAX_TZ_OFFSET_MIN: i32 = 840;

/// Canonical 3-state Flywheel verdict (`specs/flywheel.md` §2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlywheelVerdictState {
    NeedsYou,
    SwarmWorking,
    HealthyIdle,
}

/// Top-level severity accompanying [`FlywheelVerdictState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictSeverity {
    Blocking,
    ActionNeeded,
    None,
}

/// Severity of one [`AttentionItem`] in `Needs You` (`Blocking` sorts before `ActionNeeded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSeverity {
    Blocking,
    ActionNeeded,
}

impl AttentionSeverity {
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Blocking => 0,
            Self::ActionNeeded => 1,
        }
    }
}

/// Canonical `Needs You` item category (`specs/flywheel.md` §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Breaker,
    Train,
    Parked,
    Triage,
    Stranded,
    Gate,
}

/// Exact per-category counts summing to `verdict.needs_you_count`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AttentionKindBreakdown {
    pub breaker: usize,
    pub train: usize,
    pub parked: usize,
    pub triage: usize,
    pub stranded: usize,
    pub gate: usize,
}

impl AttentionKindBreakdown {
    pub fn record(&mut self, kind: AttentionKind) {
        match kind {
            AttentionKind::Breaker => self.breaker += 1,
            AttentionKind::Train => self.train += 1,
            AttentionKind::Parked => self.parked += 1,
            AttentionKind::Triage => self.triage += 1,
            AttentionKind::Stranded => self.stranded += 1,
            AttentionKind::Gate => self.gate += 1,
        }
    }
}

/// One deduplicated human-actionable card in `Needs You` (`attention_items[]`).
#[derive(Clone, Debug, Serialize)]
pub struct AttentionItem {
    /// Canonical deduplication subject (`lane:*`, `suite:<id>`, `task:<id>`, `binding:<id>`).
    pub subject: String,
    pub kind: AttentionKind,
    pub severity: AttentionSeverity,
    pub priority: i64,
    pub title: String,
    pub detail: String,
    pub blocks_count: usize,
    pub age_ms: i64,
    pub primary_action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor_id: Option<String>,
}

/// One autonomous repair entry in `Swarm Auto-Fixing` (`auto_fixing[]`), strictly disjoint from
/// [`AttentionItem`].
#[derive(Clone, Debug, Serialize)]
pub struct AutoFixingItem {
    pub subject: String,
    pub kind: &'static str,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_ref: Option<String>,
    pub age_ms: i64,
}

/// Canonical Flywheel dashboard observation window (`6h`, `24h`, `4d`, `7d`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlywheelWindow {
    H6,
    H24,
    D4,
    D7,
}

impl FlywheelWindow {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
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

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::H6 => "6h",
            Self::H24 => "24h",
            Self::D4 => "4d",
            Self::D7 => "7d",
        }
    }

    #[must_use]
    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::H6 => 6 * 3_600_000,
            Self::H24 => 24 * 3_600_000,
            Self::D4 => 4 * 24 * 3_600_000,
            Self::D7 => 7 * 24 * 3_600_000,
        }
    }

    #[must_use]
    pub const fn pressure_bucket_ms(self) -> i64 {
        match self {
            Self::H6 => 10 * 60_000,
            Self::H24 => 30 * 60_000,
            Self::D4 => 2 * 3_600_000,
            Self::D7 => 4 * 3_600_000,
        }
    }

    #[must_use]
    pub const fn throughput_bucket_ms(self) -> i64 {
        match self {
            Self::H6 | Self::H24 => 3_600_000,
            Self::D4 => 2 * 3_600_000,
            Self::D7 => 4 * 3_600_000,
        }
    }
}

/// Validates and normalizes an optional filter query parameter (`all` / `*` / empty -> `None`).
pub fn sanitize_filter_token(raw: Option<&str>, max_len: usize) -> Result<Option<String>, String> {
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

/// Nearest-rank interpolated percentile over a pre-sorted slice of millisecond durations.
#[must_use]
pub fn percentile_ms(sorted: &[i64], p: f64) -> Option<i64> {
    match sorted.len() {
        0 => None,
        1 => Some(sorted[0]),
        n => {
            let idx = ((n - 1) as f64 * p).round() as usize;
            Some(sorted[idx.min(n - 1)])
        }
    }
}

/// Rounds a floating-point rate to 2 decimal places.
#[must_use]
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Formats a bucket start timestamp label for [`FlywheelWindow`].
#[must_use]
pub fn format_bucket_label(ts_ms: i64, window: FlywheelWindow) -> String {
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

/// Formats `[docs, ui, binary, other]` batch-tier counts as JSON.
#[must_use]
pub fn tier_counts_json(tiers: [usize; 4]) -> Value {
    json!({
        "docs": tiers[0],
        "ui": tiers[1],
        "binary": tiers[2],
        "other": tiers[3],
    })
}

/// Parses optional `tz_offset_min` (signed minutes east of UTC, default `0` UTC; `OD-4`).
pub fn parse_tz_offset_min(raw: Option<&str>) -> Result<i32, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    let mins = s.parse::<i32>().map_err(|_| {
        format!(
            "invalid tz_offset_min '{s}': expected integer minutes in {MIN_TZ_OFFSET_MIN}..={MAX_TZ_OFFSET_MIN}"
        )
    })?;
    if !(MIN_TZ_OFFSET_MIN..=MAX_TZ_OFFSET_MIN).contains(&mins) {
        return Err(format!(
            "invalid tz_offset_min '{mins}': expected {MIN_TZ_OFFSET_MIN}..={MAX_TZ_OFFSET_MIN}"
        ));
    }
    Ok(mins)
}

/// Computes local-midnight epoch timestamp (in UTC ms) for `now_ms` at `tz_offset_min` east of UTC.
#[must_use]
pub const fn local_day_start_epoch_ms(now_ms: i64, tz_offset_min: i32) -> i64 {
    let offset_ms = (tz_offset_min as i64) * 60_000;
    let shifted = now_ms.saturating_add(offset_ms);
    (shifted.div_euclid(86_400_000) * 86_400_000).saturating_sub(offset_ms)
}

/// Matches a triage binding against an optional normalized `source` filter, guaranteeing
/// `source=health` uses the identical health-subset predicate as `/api/flywheel/health` and
/// `/api/flywheel/triage?source=health` (prefix `health:*`, bare `health`, or `health_suite_id`).
#[must_use]
pub fn binding_matches_source_filter(
    source_id: Option<&str>,
    has_suite_id: bool,
    filter: Option<&str>,
) -> bool {
    match filter {
        None => true,
        Some("health") => {
            has_suite_id || source_id.is_some_and(|s| s == "health" || s.starts_with("health:"))
        }
        Some("self") => {
            has_suite_id
                || source_id.is_some_and(|s| {
                    matches!(s, "self" | "health" | "shift_left") || s.starts_with("health:")
                })
        }
        Some(sf) => source_id == Some(sf),
    }
}

#[must_use]
pub fn parse_numeric_rev(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("cl/")
        .or_else(|| trimmed.strip_prefix('@'))
        .or_else(|| trimmed.strip_prefix('#'))
        .or_else(|| trimmed.strip_prefix('r'))
        .unwrap_or(trimmed);
    (!stripped.is_empty() && stripped.bytes().all(|b| b.is_ascii_digit()))
        .then(|| stripped.parse::<u64>().ok())
        .flatten()
}

#[must_use]
pub fn format_target_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('@') {
        format!("@{rest}")
    } else {
        format!("@{trimmed}")
    }
}

/// Orders distinct promoting target refs oldest..newest (ascending numeric rev when numeric,
/// otherwise ascending `stage_entered_ms`) and formats `to @<tip>` (`+<k-1>` when multiple).
#[must_use]
pub fn summarize_promoting_targets(
    entries: &HashMap<&str, i64>,
) -> (Vec<String>, Option<String>, Option<String>) {
    if entries.is_empty() {
        return (Vec::new(), None, None);
    }
    let mut ordered: Vec<(&str, Option<u64>, i64)> = entries
        .iter()
        .map(|(&r, &entered_ms)| (r, parse_numeric_rev(r), entered_ms))
        .collect();
    ordered.sort_by(|a, b| match (a.1, b.1) {
        (Some(ra), Some(rb)) => ra.cmp(&rb).then_with(|| a.0.cmp(b.0)),
        _ => a.2.cmp(&b.2).then_with(|| a.0.cmp(b.0)),
    });
    let targets: Vec<String> = ordered.into_iter().map(|(r, _, _)| r.to_string()).collect();
    let tip = targets.last().cloned();
    let label = tip.as_deref().map(|t| {
        let formatted = format_target_ref(t);
        if targets.len() > 1 {
            format!("to {formatted} (+{})", targets.len() - 1)
        } else {
            format!("to {formatted}")
        }
    });
    (targets, tip, label)
}

/// Extracts candidate task IDs currently staged in an active merge-train preparation payload.
#[must_use]
pub fn extract_prep_candidate_ids(active_prep: Option<&Value>) -> HashSet<&str> {
    let mut out = HashSet::new();
    let Some(prep) = active_prep else {
        return out;
    };
    for key in ["candidate_task_ids", "task_ids"] {
        if let Some(arr) = prep.get(key).and_then(Value::as_array) {
            for v in arr {
                if let Some(id) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(id);
                }
            }
        }
    }
    if let Some(arr) = prep.get("candidates").and_then(Value::as_array) {
        for v in arr {
            if let Some(id) = v
                .get("task_id")
                .or_else(|| v.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.insert(id);
            }
        }
    }
    out
}

/// Inserts `item` into `items` deduplicated by `subject`, upgrading in place if higher severity.
pub fn push_dedup_attention(
    seen: &mut HashMap<String, usize>,
    items: &mut Vec<AttentionItem>,
    item: AttentionItem,
) {
    if let Some(&idx) = seen.get(&item.subject) {
        if item.severity.rank() < items[idx].severity.rank() {
            items[idx] = item;
        }
        return;
    }
    seen.insert(item.subject.clone(), items.len());
    items.push(item);
}

/// Local dispatch/submit/promote lane state feeding `Needs You` attention items.
pub struct LocalLaneAttentionInput<'a> {
    pub now_ms: i64,
    pub executor_id: &'a str,
    pub ready_count: usize,
    pub approved_count: usize,
    pub submitted_count: usize,
    pub open_canary_breaker: bool,
    pub externally_paused: bool,
    pub circuit_opened_at_ms: Option<i64>,
    pub circuit_reason: Option<&'a str>,
    pub parked_count: usize,
    pub blocked_culprit_rev: Option<u64>,
    pub promote_updated_at_ms: Option<i64>,
    pub promote_last_error: Option<&'a str>,
    pub baseline_red: Option<&'a Value>,
    pub merge_backoff_until_ms: Option<i64>,
    pub merge_consecutive_errors: u32,
    pub merge_last_error: Option<&'a str>,
    pub merge_last_error_at_ms: Option<i64>,
}

/// Appends canonical breaker, pause, promote-culprit, baseline-red, and merge-backoff attention
/// items for the local Store executor (`specs/flywheel.md` §§2.1, 2.4).
pub fn push_local_lane_attention(
    seen: &mut HashMap<String, usize>,
    items: &mut Vec<AttentionItem>,
    inp: &LocalLaneAttentionInput<'_>,
) {
    let breaker_age = inp
        .circuit_opened_at_ms
        .map_or(0, |t| (inp.now_ms - t).max(0));
    if inp.open_canary_breaker {
        push_dedup_attention(
            seen,
            items,
            AttentionItem {
                subject: "lane:dispatch:breaker".to_string(),
                kind: AttentionKind::Breaker,
                severity: AttentionSeverity::Blocking,
                priority: 0,
                title: "Circuit breaker open — new task dispatch halted".to_string(),
                detail: inp.circuit_reason.map(str::to_string).unwrap_or_else(|| {
                    format!(
                        "{} task(s) parked; holds {} ready",
                        inp.parked_count, inp.ready_count
                    )
                }),
                blocks_count: inp.ready_count,
                age_ms: breaker_age,
                primary_action: "reset_breaker",
                task_id: None,
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: None,
                executor_id: Some(inp.executor_id.to_string()),
            },
        );
    }
    if inp.externally_paused {
        push_dedup_attention(
            seen,
            items,
            AttentionItem {
                subject: "lane:dispatch:pause".to_string(),
                kind: AttentionKind::Breaker,
                severity: AttentionSeverity::ActionNeeded,
                priority: 0,
                title: "Task dispatch paused — resume when ready".to_string(),
                detail: inp
                    .circuit_reason
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Holds {} ready task(s)", inp.ready_count)),
                blocks_count: inp.ready_count,
                age_ms: breaker_age,
                primary_action: "resume_dispatch",
                task_id: None,
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: None,
                executor_id: Some(inp.executor_id.to_string()),
            },
        );
    }
    if let Some(culprit_rev) = inp.blocked_culprit_rev {
        let age = inp
            .promote_updated_at_ms
            .map_or(0, |t| (inp.now_ms - t).max(0));
        push_dedup_attention(
            seen,
            items,
            AttentionItem {
                subject: "lane:promote".to_string(),
                kind: AttentionKind::Train,
                severity: AttentionSeverity::Blocking,
                priority: 0,
                title: format!("Promote lane halted on culprit @{culprit_rev}"),
                detail: inp
                    .promote_last_error
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Holds {} promoting change(s)", inp.submitted_count)),
                blocks_count: inp.submitted_count,
                age_ms: age,
                primary_action: "kick_train",
                task_id: None,
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: None,
                executor_id: Some(inp.executor_id.to_string()),
            },
        );
    }
    if let Some(br) = inp.baseline_red {
        let br_age = br
            .get("detected_at_ms")
            .or_else(|| br.get("since_ms"))
            .and_then(Value::as_i64)
            .or(inp.merge_last_error_at_ms)
            .map_or(0, |t| (inp.now_ms - t).max(0));
        let br_detail = br
            .get("reason")
            .or_else(|| br.get("summary"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| inp.merge_last_error.map(str::to_string))
            .unwrap_or_else(|| format!("Holds {} approved change(s)", inp.approved_count));
        push_dedup_attention(
            seen,
            items,
            AttentionItem {
                subject: "lane:submit".to_string(),
                kind: AttentionKind::Train,
                severity: AttentionSeverity::Blocking,
                priority: 0,
                title: "Submit lane halted — baseline verification red".to_string(),
                detail: br_detail,
                blocks_count: inp.approved_count,
                age_ms: br_age,
                primary_action: "kick_train",
                task_id: None,
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: None,
                executor_id: Some(inp.executor_id.to_string()),
            },
        );
    } else if inp.merge_backoff_until_ms.is_some_and(|u| u > inp.now_ms)
        || inp.merge_consecutive_errors >= MERGE_TRAIN_ERROR_THRESHOLD
    {
        let age = inp
            .merge_last_error_at_ms
            .map_or(0, |t| (inp.now_ms - t).max(0));
        let halted_past_recovery = inp.merge_consecutive_errors >= MERGE_TRAIN_ERROR_THRESHOLD;
        push_dedup_attention(
            seen,
            items,
            AttentionItem {
                subject: "lane:submit".to_string(),
                kind: AttentionKind::Train,
                severity: if halted_past_recovery {
                    AttentionSeverity::Blocking
                } else {
                    AttentionSeverity::ActionNeeded
                },
                priority: i64::from(!halted_past_recovery),
                title: format!(
                    "Submit lane backing off after {} consecutive error(s)",
                    inp.merge_consecutive_errors.max(1)
                ),
                detail: inp
                    .merge_last_error
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Holds {} approved change(s)", inp.approved_count)),
                blocks_count: inp.approved_count,
                age_ms: age,
                primary_action: "kick_train",
                task_id: None,
                binding_id: None,
                expected_revision: None,
                suite_id: None,
                source_id: None,
                executor_id: Some(inp.executor_id.to_string()),
            },
        );
    }
}

/// Ranked & bounded verdict rollup produced by [`finalize_verdict`].
pub struct FinalizedVerdict {
    pub state: FlywheelVerdictState,
    pub severity: VerdictSeverity,
    pub headline: String,
    pub needs_you_count: usize,
    pub blocking_count: usize,
    pub action_needed_count: usize,
    pub attention_by_kind: AttentionKindBreakdown,
    pub oldest_waiting_age_ms: Option<i64>,
    pub attention_items_total: usize,
    pub attention_items_truncated: bool,
    pub auto_fixing_total: usize,
    pub auto_fixing_truncated: bool,
}

/// Deterministically sorts, counts, bounds, and rolls up `attention_items` and `auto_fixing` into
/// the canonical 3-state `FlywheelVerdict` (`specs/flywheel.md` §§2.1, 2.4).
pub fn finalize_verdict(
    attention_items: &mut Vec<AttentionItem>,
    auto_fixing: &mut Vec<AutoFixingItem>,
    pending_triage_count: usize,
    materialized_pending_triage: usize,
    active_non_stopped_wip: usize,
    submit_active: bool,
    promoting_count: usize,
) -> FinalizedVerdict {
    attention_items.sort_by(|a, b| {
        a.severity
            .rank()
            .cmp(&b.severity.rank())
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| b.blocks_count.cmp(&a.blocks_count))
            .then_with(|| b.age_ms.cmp(&a.age_ms))
            .then_with(|| a.subject.cmp(&b.subject))
    });
    auto_fixing.sort_by(|a, b| {
        b.age_ms
            .cmp(&a.age_ms)
            .then_with(|| a.subject.cmp(&b.subject))
    });

    let mut blocking_count = 0usize;
    let mut action_needed_count = 0usize;
    let mut attention_by_kind = AttentionKindBreakdown::default();
    let mut oldest_waiting_age_ms: Option<i64> = None;
    for item in attention_items.iter() {
        match item.severity {
            AttentionSeverity::Blocking => blocking_count += 1,
            AttentionSeverity::ActionNeeded => action_needed_count += 1,
        }
        attention_by_kind.record(item.kind);
        oldest_waiting_age_ms =
            Some(oldest_waiting_age_ms.map_or(item.age_ms, |cur| cur.max(item.age_ms)));
    }
    let unmaterialized_triage = pending_triage_count.saturating_sub(materialized_pending_triage);
    if unmaterialized_triage > 0 {
        action_needed_count += unmaterialized_triage;
        attention_by_kind.triage += unmaterialized_triage;
    }
    let needs_you_count = blocking_count + action_needed_count;
    let attention_items_total = needs_you_count;
    let attention_items_truncated =
        attention_items.len() > MAX_ATTENTION_ITEMS_RETURNED || unmaterialized_triage > 0;
    attention_items.truncate(MAX_ATTENTION_ITEMS_RETURNED);

    let auto_fixing_total = auto_fixing.len();
    let auto_fixing_truncated = auto_fixing_total > MAX_AUTO_FIXING_RETURNED;
    auto_fixing.truncate(MAX_AUTO_FIXING_RETURNED);

    let (state, severity, headline) = if needs_you_count > 0 {
        let sev = if blocking_count > 0 {
            VerdictSeverity::Blocking
        } else {
            VerdictSeverity::ActionNeeded
        };
        let head = if blocking_count > 0 {
            attention_items
                .first()
                .map(|a| format!("Blocked: {}", a.title))
                .unwrap_or_else(|| format!("Blocked ({blocking_count})"))
        } else if needs_you_count == 1 {
            "1 item needs you".to_string()
        } else {
            format!("{needs_you_count} items need you")
        };
        (FlywheelVerdictState::NeedsYou, sev, head)
    } else if active_non_stopped_wip > 0
        || submit_active
        || promoting_count > 0
        || auto_fixing_total > 0
    {
        (
            FlywheelVerdictState::SwarmWorking,
            VerdictSeverity::None,
            "Swarm working".to_string(),
        )
    } else {
        (
            FlywheelVerdictState::HealthyIdle,
            VerdictSeverity::None,
            "All clear".to_string(),
        )
    };

    FinalizedVerdict {
        state,
        severity,
        headline,
        needs_you_count,
        blocking_count,
        action_needed_count,
        attention_by_kind,
        oldest_waiting_age_ms,
        attention_items_total,
        attention_items_truncated,
        auto_fixing_total,
        auto_fixing_truncated,
    }
}
