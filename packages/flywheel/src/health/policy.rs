//! Pure severity, monotonic-ratchet classification, and schedule/path freshness policy for
//! `[flywheel.health.suites]`.
//!
//! Keeps gate impact ([`HealthDisplayStatus`]), strict hard-limit compliance (`ratchet_ok` +
//! `has_ratchet`), baselined debt (`baseline_capped`), and schedule/path evaluation freshness
//! ([`HealthSuiteFreshness`]) strictly orthogonal so non-blocking suites, tightened ratchets,
//! and cron/path-filtered suites never emit false failure, warning, or stale alarms.

use super::{
    parse_cron_field, FlywheelHealthSnapshot, HealthMetric, HealthSeverity, MetricDirection,
};
use crate::config::{HealthGateMode, HealthSuiteConfig};
use crate::triage::{FlywheelBinding, TriageState};
use chrono::{Datelike, TimeZone, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use impromptu_core::state::{Node, NodeQuery, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Grace window (`5m`) after a matching-path promotion before an unchecked suite flips `stale`.
pub const PATH_FRESHNESS_GRACE_MS: i64 = 5 * 60_000;

/// Floor (`30m`) on cron freshness budgets so high-frequency crons never flap `stale` between ticks.
pub const MIN_CRON_FRESHNESS_BUDGET_MS: i64 = 30 * 60_000;

/// Coalescing debounce window (`60s`) before auto-running a suite whose triage fix task promoted.
pub const POST_FIX_RECHECK_DEBOUNCE_MS: i64 = 60_000;

/// Maximum concurrent targeted post-fix health suite re-runs.
pub const MAX_CONCURRENT_POST_FIX_RECHECKS: usize = 2;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const MAX_CRON_LOOKAHEAD_DAYS: i64 = 366 * 4;

/// Gate-aware operational status projected for each [`super::HealthSuiteStatus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthDisplayStatus {
    BlockingFail,
    RunError,
    NeedsTriage,
    Fixing,
    Advisory,
    Passing,
    NotRun,
}

impl HealthDisplayStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BlockingFail => "blocking_fail",
            Self::RunError => "run_error",
            Self::NeedsTriage => "needs_triage",
            Self::Fixing => "fixing",
            Self::Advisory => "advisory",
            Self::Passing => "passing",
            Self::NotRun => "not_run",
        }
    }
}

/// Honest metric-level classification without 80%-proximity false warnings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthMetricCheckState {
    OverLimit,
    WithinLimit,
    AboveGoal,
    AtGoal,
    Observed,
}

impl HealthMetricCheckState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OverLimit => "over_limit",
            Self::WithinLimit => "within_limit",
            Self::AboveGoal => "above_goal",
            Self::AtGoal => "at_goal",
            Self::Observed => "observed",
        }
    }
}

/// Orthogonal per-suite finding & metric counts separating active issues from triage state and
/// baseline-capped debt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthSuiteCounts {
    pub unhandled_errors: usize,
    pub unhandled_warnings: usize,
    pub fixing: usize,
    pub snoozed: usize,
    pub dismissed: usize,
    pub baseline_capped: usize,
    pub over_limit: usize,
    pub within_limit: usize,
    pub above_goal: usize,
    pub at_goal: usize,
}

/// Schedule- and path-aware freshness state for a health suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthFreshnessState {
    Current,
    ScheduledOk,
    Stale,
    NeverRun,
    Disabled,
    Retired,
}

impl HealthFreshnessState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::ScheduledOk => "scheduled_ok",
            Self::Stale => "stale",
            Self::NeverRun => "never_run",
            Self::Disabled => "disabled",
            Self::Retired => "retired",
        }
    }
}

/// Truthful freshness projection shared across backend status and UI scorecards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthSuiteFreshness {
    pub state: HealthFreshnessState,
    pub label: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_relevant_rev: Option<u64>,
    pub fix_promoted_since_run: bool,
}

/// Classifies a single [`HealthMetric`] without inflating within-limit proximity into warnings.
pub fn classify_metric(m: &HealthMetric) -> HealthMetricCheckState {
    match (m.baseline, m.target) {
        (Some(lim), target) => {
            let breached = match m.direction {
                MetricDirection::Down => m.value > lim,
                MetricDirection::Up => m.value < lim,
            };
            if breached {
                return HealthMetricCheckState::OverLimit;
            }
            let at_goal = match target {
                Some(goal) => match m.direction {
                    MetricDirection::Down => m.value <= goal,
                    MetricDirection::Up => m.value >= goal,
                },
                None => m.direction == MetricDirection::Down && lim == 0.0 && m.value <= 0.0,
            };
            if at_goal {
                HealthMetricCheckState::AtGoal
            } else {
                HealthMetricCheckState::WithinLimit
            }
        }
        (None, Some(goal)) => {
            let at_goal = match m.direction {
                MetricDirection::Down => m.value <= goal,
                MetricDirection::Up => m.value >= goal,
            };
            if at_goal {
                HealthMetricCheckState::AtGoal
            } else {
                HealthMetricCheckState::AboveGoal
            }
        }
        (None, None) => HealthMetricCheckState::Observed,
    }
}

/// Returns `true` when `m` has an explicit `target` that `m.value` has not yet reached (while not
/// breaching any hard `baseline`).
pub fn metric_has_goal_gap(m: &HealthMetric) -> bool {
    match classify_metric(m) {
        HealthMetricCheckState::AboveGoal => true,
        HealthMetricCheckState::WithinLimit => m.target.is_some(),
        _ => false,
    }
}

/// Returns `true` when a suite enforces at least one hard ratchet limit (configured `ratchet_file`
/// or inline `metric.baseline`).
pub fn suite_has_ratchet(ratchet_file: Option<&str>, metrics: &[HealthMetric]) -> bool {
    ratchet_file.is_some_and(|s| !s.trim().is_empty())
        || metrics.iter().any(|m| m.baseline.is_some())
}

fn metric_has_active_debt_cap(m: &HealthMetric) -> bool {
    let Some(lim) = m.baseline else {
        return false;
    };
    match m.direction {
        MetricDirection::Down => {
            let floor = m.target.unwrap_or(0.0);
            lim > floor && m.value > floor && m.value <= lim
        }
        MetricDirection::Up => m
            .target
            .is_some_and(|goal| lim < goal && m.value < goal && m.value >= lim),
    }
}

fn label_mentions_gate(label: &str, gate_id: &str) -> bool {
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut rest = label;
        while let Some(s) = rest.find(open) {
            let after = &rest[s + 1..];
            let Some(e) = after.find(close) else {
                break;
            };
            if after[..e]
                .split(|c: char| matches!(c, '/' | ',' | ';' | '|') || c.is_ascii_whitespace())
                .any(|tok| !tok.is_empty() && tok.eq_ignore_ascii_case(gate_id))
            {
                return true;
            }
            rest = &after[e + 1..];
        }
    }
    false
}

/// Determines whether a violation represents pre-existing debt capped under a non-zero ratchet
/// ceiling rather than a net-new regression.
pub fn infer_baseline_capped(
    gate_id: &str,
    severity: HealthSeverity,
    explicit_capped: bool,
    metrics: &[HealthMetric],
    ratchet_ok: bool,
) -> bool {
    infer_baseline_capped_in_suite(
        gate_id,
        severity,
        explicit_capped,
        None,
        false,
        metrics,
        ratchet_ok,
    )
}

pub(super) fn infer_baseline_capped_in_suite(
    gate_id: &str,
    severity: HealthSeverity,
    explicit_capped: bool,
    last_status: Option<&str>,
    has_binding: bool,
    metrics: &[HealthMetric],
    ratchet_ok: bool,
) -> bool {
    if explicit_capped {
        return true;
    }
    if has_binding {
        return false;
    }
    let is_raw_fail = last_status.is_some_and(|s| s.trim().eq_ignore_ascii_case("fail"));
    let gid = gate_id.trim();
    if !gid.is_empty() {
        let matched: Vec<&HealthMetric> = metrics
            .iter()
            .filter(|m| m.id.trim().eq_ignore_ascii_case(gid) || label_mentions_gate(&m.label, gid))
            .collect();
        if !matched.is_empty() {
            let all_within = matched
                .iter()
                .all(|m| classify_metric(m) != HealthMetricCheckState::OverLimit);
            let any_debt_cap = matched.iter().any(|m| metric_has_active_debt_cap(m));
            if !all_within || !any_debt_cap {
                return false;
            }
            return match severity {
                HealthSeverity::Error => {
                    matched.iter().all(|m| m.baseline.is_some()) && (!is_raw_fail || !ratchet_ok)
                }
                HealthSeverity::Warning | HealthSeverity::Info => true,
            };
        }
    }
    gid.is_empty()
        && severity == HealthSeverity::Warning
        && ratchet_ok
        && !is_raw_fail
        && !metrics.is_empty()
        && metrics.iter().all(|m| m.baseline.is_some())
        && metrics.iter().any(metric_has_active_debt_cap)
}

pub(super) fn annotate_snapshot_baseline_capped(
    snap: &mut FlywheelHealthSnapshot,
    ratchet_ok: bool,
    ctx: &HealthStoreContext,
) {
    let source_name = format!("health:{}", snap.suite_id);
    let mut fp_to_bound = BTreeSet::new();
    for b in ctx.bindings.values() {
        if b.source_name != source_name {
            continue;
        }
        if let Some(arr) = b.metadata.get("fingerprints").and_then(Value::as_array) {
            for fp in arr.iter().filter_map(Value::as_str) {
                fp_to_bound.insert(fp);
            }
        } else if let Some(fp) = b.metadata.get("fingerprint").and_then(Value::as_str) {
            fp_to_bound.insert(fp);
        }
    }
    let last_status = snap.last_status.clone();
    let metrics = snap.metrics.clone();
    for v in &mut snap.open_violations {
        let is_bound = v
            .binding_id
            .as_deref()
            .is_some_and(|bid| ctx.bindings.contains_key(bid))
            || fp_to_bound.contains(v.fingerprint.as_str());
        v.baseline_capped = infer_baseline_capped_in_suite(
            &v.gate_id,
            v.severity,
            v.baseline_capped,
            Some(&last_status),
            is_bound,
            &metrics,
            ratchet_ok,
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BindingDisposition {
    Unhandled,
    Fixing { task_id: Option<String> },
    Snoozed,
    Dismissed,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PromotedTaskRecord {
    pub task_id: String,
    pub binding_id: Option<String>,
    pub promoted_rev: Option<u64>,
    pub promoted_at_ms: i64,
    pub paths: Vec<String>,
    pub is_active: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct HealthStoreContext {
    pub current_promoted_rev: Option<u64>,
    pub bindings: BTreeMap<String, FlywheelBinding>,
    pub tasks: BTreeMap<String, PromotedTaskRecord>,
    /// Lowercased configured executor ID -> `true` when `kind == "impromptu"`.
    pub executor_is_local: BTreeMap<String, bool>,
}

impl HealthStoreContext {
    fn is_local_executor(&self, exec_id: Option<&str>) -> bool {
        let Some(id) = exec_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        if let Some(&is_local) = self.executor_is_local.get(&id.to_ascii_lowercase()) {
            return is_local;
        }
        crate::triage::is_local_store_executor(None, Some(id))
    }
}

fn parse_rev_value(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return (n > 0).then_some(n);
    }
    let s = val.as_str()?.trim();
    let tail = s
        .strip_prefix("cl/")
        .or_else(|| s.strip_prefix("rev/"))
        .or_else(|| s.strip_prefix('@'))
        .unwrap_or(s);
    tail.parse::<u64>().ok().filter(|&n| n > 0)
}

pub(super) fn extract_task_promoted_rev(
    node: &Node,
    current_promoted_rev: Option<u64>,
) -> Option<u64> {
    if extract_task_status(node) != "done" {
        return None;
    }
    let within_head = |r: u64| current_promoted_rev.is_none_or(|cur| r <= cur);
    let explicit = node
        .body
        .get("dev_verified_cl")
        .and_then(parse_rev_value)
        .or_else(|| {
            node.body
                .get("dev_verified")
                .and_then(|d| d.get("build_cl"))
                .and_then(parse_rev_value)
        })
        .or_else(|| node.body.get("promoted_rev").and_then(parse_rev_value))
        .or_else(|| {
            node.tags.iter().find_map(|tag| {
                tag.strip_prefix("dev_verified:")?
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|&r| r > 0)
            })
        });
    if let Some(r) = explicit {
        return within_head(r).then_some(r);
    }
    for field in ["submitted_cl", "submitted_change"] {
        if let Some(r) = node.body.get(field).and_then(parse_rev_value) {
            if within_head(r) {
                return Some(r);
            }
        }
    }
    None
}

fn extract_task_status(node: &Node) -> String {
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix("status:").map(str::trim))
        .or_else(|| {
            node.body
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
        })
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_active_task_status(status: &str) -> bool {
    !matches!(
        status,
        "done"
            | "resolved"
            | "closed"
            | "archived"
            | "cancelled"
            | "canceled"
            | "superseded"
            | "wontfix"
            | "duplicate"
            | "failed"
            | "deleted"
    )
}

pub(super) fn extract_task_paths(body: &Value, tags: &[String]) -> Vec<String> {
    let mut exact = BTreeSet::new();
    for key in ["changed_paths", "changed_files"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    exact.insert(p.to_string());
                }
            }
        }
    }
    if !exact.is_empty() {
        return exact.into_iter().collect();
    }
    let mut scoped = BTreeSet::new();
    for key in ["file_scopes", "scopes", "paths"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    scoped.insert(p.to_string());
                }
            }
        }
    }
    for tag in tags {
        if let Some(p) = tag
            .strip_prefix("scope:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            scoped.insert(p.to_string());
        }
    }
    scoped.into_iter().collect()
}

pub(super) fn load_health_store_context(
    store: &dyn StoreBackend,
    current_promoted_rev: Option<u64>,
    bindings: Vec<(Node, FlywheelBinding)>,
    config: &crate::config::FlywheelConfig,
) -> HealthStoreContext {
    let binding_map: BTreeMap<String, FlywheelBinding> =
        bindings.into_iter().map(|(n, b)| (n.id, b)).collect();
    let mut tasks = BTreeMap::new();
    if let Ok(nodes) = store.node_query(NodeQuery {
        owner: None,
        tags: vec!["task".into()],
        limit: None,
        ..Default::default()
    }) {
        for n in nodes {
            if n.deleted {
                continue;
            }
            let status = extract_task_status(&n);
            let is_active = is_active_task_status(&status);
            let promoted_rev = if status == "done" {
                extract_task_promoted_rev(&n, current_promoted_rev)
            } else {
                None
            };
            let promoted_at_ms = n
                .body
                .get("promoted_at_ms")
                .and_then(Value::as_i64)
                .or_else(|| n.body.get("updated_at_ms").and_then(Value::as_i64))
                .unwrap_or(n.updated_at);
            let binding_id = n
                .body
                .get("binding_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if is_active || promoted_rev.is_some() || binding_id.is_some() {
                tasks.insert(
                    n.id.clone(),
                    PromotedTaskRecord {
                        task_id: n.id,
                        binding_id,
                        promoted_rev,
                        promoted_at_ms,
                        paths: extract_task_paths(&n.body, &n.tags),
                        is_active,
                    },
                );
            }
        }
    }
    let executor_is_local = config
        .executors
        .iter()
        .map(|e| {
            (
                e.id.trim().to_ascii_lowercase(),
                e.effective_kind()
                    .eq_ignore_ascii_case(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID),
            )
        })
        .collect();
    HealthStoreContext {
        current_promoted_rev,
        bindings: binding_map,
        tasks,
        executor_is_local,
    }
}

fn task_promoted_after_snapshot(
    task: &PromotedTaskRecord,
    snap_last_run_at_ms: Option<i64>,
    snap_last_promoted_rev: Option<u64>,
) -> bool {
    let Some(rev) = task.promoted_rev else {
        return false;
    };
    match snap_last_promoted_rev {
        Some(last_rev) => rev > last_rev,
        None => snap_last_run_at_ms.is_some_and(|last_ms| task.promoted_at_ms > last_ms),
    }
}

/// Returns `(fix_promoted_since_run, latest_fix_promoted_at_ms, latest_fix_promoted_rev, promoted_task_ids)`
/// for any `Accepted` triage binding belonging to `suite_id` whose linked fix task promoted after
/// the suite's last run.
pub(super) fn detect_fix_promoted_since_run(
    suite_id: &str,
    snap_last_run_at_ms: Option<i64>,
    snap_last_promoted_rev: Option<u64>,
    ctx: &HealthStoreContext,
) -> (bool, Option<i64>, Option<u64>, Vec<String>) {
    if snap_last_run_at_ms.is_none() {
        return (false, None, None, Vec::new());
    }
    let suite_source = format!("health:{suite_id}");
    let mut accepted_bids = BTreeSet::new();
    let mut linked_task_ids = BTreeSet::new();
    for (bid, b) in &ctx.bindings {
        if b.source_name == suite_source && matches!(b.triage_state, TriageState::Accepted { .. }) {
            accepted_bids.insert(bid.as_str());
            if let Some(ref tid) = b.execution_id {
                let trimmed = tid.trim();
                if !trimmed.is_empty() {
                    linked_task_ids.insert(trimmed.to_string());
                }
            }
        }
    }
    for task in ctx.tasks.values() {
        if let Some(ref bid) = task.binding_id {
            if accepted_bids.contains(bid.as_str()) {
                linked_task_ids.insert(task.task_id.clone());
            }
        }
    }
    let mut latest_ms: Option<i64> = None;
    let mut latest_rev: Option<u64> = None;
    let mut matched_tasks = Vec::new();
    for tid in linked_task_ids {
        if let Some(task) = ctx.tasks.get(&tid) {
            if task_promoted_after_snapshot(task, snap_last_run_at_ms, snap_last_promoted_rev) {
                latest_ms =
                    Some(latest_ms.map_or(task.promoted_at_ms, |m| m.max(task.promoted_at_ms)));
                if let Some(r) = task.promoted_rev {
                    latest_rev = Some(latest_rev.map_or(r, |prev| prev.max(r)));
                }
                matched_tasks.push(tid);
            }
        }
    }
    (
        !matched_tasks.is_empty(),
        latest_ms,
        latest_rev,
        matched_tasks,
    )
}

fn binding_disposition(
    binding: &FlywheelBinding,
    snap_last_run_at_ms: Option<i64>,
    snap_last_promoted_rev: Option<u64>,
    ctx: &HealthStoreContext,
    now_ms: i64,
) -> BindingDisposition {
    match &binding.triage_state {
        TriageState::Accepted { .. } => {
            let task_id = binding
                .execution_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    ctx.tasks
                        .values()
                        .find(|t| t.binding_id.as_deref() == Some(binding.binding_id.as_str()))
                        .map(|t| t.task_id.clone())
                });
            if let Some(ref tid) = task_id {
                if let Some(task) = ctx.tasks.get(tid) {
                    if task.is_active && !binding.execution_phase.is_terminal() {
                        return BindingDisposition::Fixing { task_id };
                    }
                    if task_promoted_after_snapshot(
                        task,
                        snap_last_run_at_ms,
                        snap_last_promoted_rev,
                    ) {
                        return BindingDisposition::Fixing { task_id };
                    }
                    return BindingDisposition::Unhandled;
                }
                // Off-Store external execution IDs do not have a local task node; missing
                // local-Store tasks and `execution_id == null` (`queued_for_intake`) must never
                // be reported as actively Fixing.
                if !binding.execution_phase.is_terminal()
                    && !ctx.is_local_executor(binding.executor_name.as_deref())
                {
                    return BindingDisposition::Fixing { task_id };
                }
            }
            BindingDisposition::Unhandled
        }
        TriageState::Deferred { until_ms, .. } => {
            if binding.execution_phase.is_terminal() {
                BindingDisposition::Unhandled
            } else if until_ms.is_none_or(|until| until > now_ms) {
                BindingDisposition::Snoozed
            } else {
                BindingDisposition::Unhandled
            }
        }
        TriageState::Rejected { .. } => BindingDisposition::Dismissed,
        TriageState::Pending { .. } => BindingDisposition::Unhandled,
    }
}

pub(super) struct SuiteSeverityProjection {
    pub has_ratchet: bool,
    pub ratchet_ok: bool,
    pub display_status: HealthDisplayStatus,
    pub display_subtext: Option<String>,
    pub counts: HealthSuiteCounts,
    pub linked_tasks: Vec<String>,
}

pub(super) fn format_display_subtext(toward_goal: usize, snoozed: usize) -> Option<String> {
    let mut parts = Vec::new();
    if toward_goal > 0 {
        parts.push(format!("{toward_goal} toward goal"));
    }
    if snoozed > 0 {
        parts.push(format!("{snoozed} snoozed"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(super) fn evaluate_suite_severity(
    gate: HealthGateMode,
    ratchet_file: Option<&str>,
    snap: Option<&FlywheelHealthSnapshot>,
    ctx: &HealthStoreContext,
    now_ms: i64,
) -> SuiteSeverityProjection {
    let Some(s) = snap else {
        return SuiteSeverityProjection {
            has_ratchet: suite_has_ratchet(ratchet_file, &[]),
            ratchet_ok: true,
            display_status: HealthDisplayStatus::NotRun,
            display_subtext: None,
            counts: HealthSuiteCounts::default(),
            linked_tasks: Vec::new(),
        };
    };

    let has_ratchet = suite_has_ratchet(ratchet_file, &s.metrics);
    let mut counts = HealthSuiteCounts::default();
    let mut toward_goal = 0usize;
    for m in &s.metrics {
        match classify_metric(m) {
            HealthMetricCheckState::OverLimit => counts.over_limit += 1,
            HealthMetricCheckState::WithinLimit => counts.within_limit += 1,
            HealthMetricCheckState::AboveGoal => counts.above_goal += 1,
            HealthMetricCheckState::AtGoal => counts.at_goal += 1,
            HealthMetricCheckState::Observed => {}
        }
        if metric_has_goal_gap(m) {
            toward_goal += 1;
        }
    }

    // Strict hard-limit `ratchet_ok`: false iff any hard `baseline` breached or a missing
    // ratchet-file metric failure was recorded on the snapshot.
    let has_missing_ratchet_metric = s
        .ratchet_failures
        .iter()
        .any(|f| f.contains("missing from HealthReport") || f.contains("regressed "));
    let ratchet_ok = counts.over_limit == 0 && !has_missing_ratchet_metric;

    // Build fallback lookup from violation fingerprint -> binding for bindings resolved outside
    // `v.binding_id`.
    let suite_source = format!("health:{}", s.suite_id);
    let mut fp_to_binding: BTreeMap<&str, &FlywheelBinding> = BTreeMap::new();
    let mut ratchet_binding: Option<&FlywheelBinding> = s
        .ratchet_binding_id
        .as_deref()
        .and_then(|bid| ctx.bindings.get(bid));
    for b in ctx.bindings.values() {
        if b.source_name != suite_source {
            continue;
        }
        if ratchet_binding.is_none()
            && b.metadata.get("rule_id").and_then(Value::as_str) == Some("RATCHET")
        {
            ratchet_binding = Some(b);
        }
        if let Some(arr) = b.metadata.get("fingerprints").and_then(Value::as_array) {
            for fp in arr.iter().filter_map(Value::as_str) {
                fp_to_binding.entry(fp).or_insert(b);
            }
        } else if let Some(fp) = b.metadata.get("fingerprint").and_then(Value::as_str) {
            fp_to_binding.entry(fp).or_insert(b);
        }
    }

    let mut linked_tasks = BTreeSet::new();
    let mut unhandled_infos = 0usize;
    let snap_run = Some(s.last_run_at_ms);
    for v in &s.open_violations {
        let bound = v
            .binding_id
            .as_deref()
            .and_then(|bid| ctx.bindings.get(bid))
            .or_else(|| fp_to_binding.get(v.fingerprint.as_str()).copied());
        let capped = infer_baseline_capped_in_suite(
            &v.gate_id,
            v.severity,
            v.baseline_capped,
            Some(&s.last_status),
            bound.is_some(),
            &s.metrics,
            ratchet_ok,
        );
        if capped {
            counts.baseline_capped += 1;
            continue;
        }
        let disp = bound.map_or(BindingDisposition::Unhandled, |b| {
            binding_disposition(b, snap_run, s.last_promoted_rev, ctx, now_ms)
        });
        match disp {
            BindingDisposition::Fixing { task_id } => {
                counts.fixing += 1;
                if let Some(tid) = task_id {
                    linked_tasks.insert(tid);
                }
            }
            BindingDisposition::Snoozed => counts.snoozed += 1,
            BindingDisposition::Dismissed => counts.dismissed += 1,
            BindingDisposition::Unhandled => match v.severity {
                HealthSeverity::Error => counts.unhandled_errors += 1,
                HealthSeverity::Warning => counts.unhandled_warnings += 1,
                HealthSeverity::Info => unhandled_infos += 1,
            },
        }
    }

    let mut ratchet_breach_unhandled = !ratchet_ok;
    if !ratchet_ok {
        if let Some(rb) = ratchet_binding {
            match binding_disposition(rb, snap_run, s.last_promoted_rev, ctx, now_ms) {
                BindingDisposition::Fixing { task_id } => {
                    ratchet_breach_unhandled = false;
                    counts.fixing += 1;
                    if let Some(tid) = task_id {
                        linked_tasks.insert(tid);
                    }
                }
                BindingDisposition::Snoozed => {
                    ratchet_breach_unhandled = false;
                    counts.snoozed += 1;
                }
                BindingDisposition::Dismissed => {
                    ratchet_breach_unhandled = false;
                    counts.dismissed += 1;
                }
                BindingDisposition::Unhandled => {}
            }
        }
    }

    let status_lc = s.last_status.trim().to_ascii_lowercase();
    let has_last_error = s
        .last_error
        .as_deref()
        .is_some_and(|e| !e.trim().is_empty());
    let is_exec_error = status_lc == "error" || has_last_error;
    let is_raw_fail = status_lc == "fail";
    let has_resolved_or_capped = counts.fixing > 0
        || counts.snoozed > 0
        || counts.dismissed > 0
        || counts.baseline_capped > 0;

    let display_status = match gate {
        HealthGateMode::Blocking => {
            if is_exec_error || is_raw_fail || !ratchet_ok || counts.unhandled_errors > 0 {
                HealthDisplayStatus::BlockingFail
            } else if counts.unhandled_warnings > 0 {
                HealthDisplayStatus::Advisory
            } else {
                HealthDisplayStatus::Passing
            }
        }
        HealthGateMode::Triage => {
            if is_exec_error {
                HealthDisplayStatus::RunError
            } else if ratchet_breach_unhandled
                || counts.unhandled_errors > 0
                || (is_raw_fail && !has_resolved_or_capped)
            {
                HealthDisplayStatus::NeedsTriage
            } else if counts.fixing > 0 {
                HealthDisplayStatus::Fixing
            } else if counts.unhandled_warnings > 0 {
                HealthDisplayStatus::Advisory
            } else {
                HealthDisplayStatus::Passing
            }
        }
        HealthGateMode::Advisory => {
            if is_exec_error {
                HealthDisplayStatus::RunError
            } else if ratchet_breach_unhandled
                || counts.unhandled_errors > 0
                || counts.unhandled_warnings > 0
                || unhandled_infos > 0
                || (is_raw_fail && !has_resolved_or_capped)
            {
                HealthDisplayStatus::Advisory
            } else {
                HealthDisplayStatus::Passing
            }
        }
    };

    let display_subtext = if display_status == HealthDisplayStatus::Passing {
        format_display_subtext(toward_goal, counts.snoozed)
    } else {
        None
    };

    SuiteSeverityProjection {
        has_ratchet,
        ratchet_ok,
        display_status,
        display_subtext,
        counts,
        linked_tasks: linked_tasks.into_iter().collect(),
    }
}

#[derive(Clone, Copy, Debug)]
struct CronMask {
    mins: u64,
    hours: u32,
    doms: u32,
    months: u16,
    dows: u8,
}

impl CronMask {
    fn parse(expr: &str) -> Option<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return None;
        }
        let mut mins = 0u64;
        for v in parse_cron_field(fields[0], 0, 59).ok()? {
            mins |= 1u64 << v;
        }
        let mut hours = 0u32;
        for v in parse_cron_field(fields[1], 0, 23).ok()? {
            hours |= 1u32 << v;
        }
        let mut doms = 0u32;
        for v in parse_cron_field(fields[2], 1, 31).ok()? {
            doms |= 1u32 << v;
        }
        let mut months = 0u16;
        for v in parse_cron_field(fields[3], 1, 12).ok()? {
            months |= 1u16 << v;
        }
        let mut dows = 0u8;
        for v in parse_cron_field(fields[4], 0, 7).ok()? {
            dows |= 1u8 << (if v == 7 { 0 } else { v });
        }
        if mins == 0 || hours == 0 || doms == 0 || months == 0 || dows == 0 {
            return None;
        }
        Some(Self {
            mins,
            hours,
            doms,
            months,
            dows,
        })
    }

    fn next_after_ms(&self, anchor_ms: i64) -> Option<i64> {
        let start_min = anchor_ms.div_euclid(MINUTE_MS).checked_add(1)?;
        let mut day = start_min.div_euclid(1_440);
        let max_day = day.saturating_add(MAX_CRON_LOOKAHEAD_DAYS);
        let mut first_day = true;
        while day <= max_day {
            let dt = Utc
                .timestamp_millis_opt(day.checked_mul(DAY_MS)?)
                .single()?;
            let month_ok = (self.months & (1u16 << dt.month())) != 0;
            let dom_ok = (self.doms & (1u32 << dt.day())) != 0;
            let dow = dt.weekday().num_days_from_sunday();
            let dow_ok = (self.dows & (1u8 << dow)) != 0;
            if month_ok && dom_ok && dow_ok {
                let min_of_day = if first_day {
                    start_min.rem_euclid(1_440) as u32
                } else {
                    0
                };
                let start_hour = min_of_day / 60;
                for hour in start_hour..24 {
                    if (self.hours & (1u32 << hour)) == 0 {
                        continue;
                    }
                    let m0 = if hour == start_hour {
                        min_of_day % 60
                    } else {
                        0
                    };
                    let shifted = self.mins >> m0;
                    if shifted != 0 {
                        let minute = m0 + shifted.trailing_zeros();
                        return Some(
                            day * DAY_MS
                                + i64::from(hour) * HOUR_MS
                                + i64::from(minute) * MINUTE_MS,
                        );
                    }
                }
            }
            first_day = false;
            day += 1;
        }
        None
    }
}

/// Returns the first UTC minute timestamp (`ms`) strictly after `anchor_ms` matching `expr`.
pub fn next_cron_fire_after_ms(expr: &str, anchor_ms: i64) -> Option<i64> {
    CronMask::parse(expr)?.next_after_ms(anchor_ms)
}

/// Computes the effective cadence interval (`ms`) of `expr` at `anchor_ms`, honoring multi-day
/// gaps (such as weekday-only schedules) without inflating regular periodic schedules.
pub fn cron_cadence_interval_ms(expr: &str, anchor_ms: i64) -> Option<i64> {
    let mask = CronMask::parse(expr)?;
    let t1 = mask.next_after_ms(anchor_ms)?;
    let t2 = mask.next_after_ms(t1)?;
    let steady = (t2 - t1).max(MINUTE_MS);
    let anchor_min_ms = anchor_ms.div_euclid(MINUTE_MS) * MINUTE_MS;
    let first_gap = (t1 - anchor_min_ms).max(MINUTE_MS);
    Some(steady.max(first_gap))
}

fn compile_globset(trigger_paths: &[String]) -> Option<GlobSet> {
    if trigger_paths.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    let mut added = false;
    for pat in trigger_paths {
        let trimmed = pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(g) = Glob::new(trimmed) {
            builder.add(g);
            added = true;
        }
    }
    if !added {
        return None;
    }
    builder.build().ok()
}

pub(super) fn globset_matches_path(gs: &GlobSet, raw_path: &str) -> bool {
    let norm = raw_path.trim().trim_start_matches("./");
    if norm.is_empty() {
        return false;
    }
    if gs.is_match(norm) {
        return true;
    }
    if let Some(dir) = norm.strip_suffix('/') {
        if !dir.is_empty() && gs.is_match(format!("{dir}/__match__")) {
            return true;
        }
    }
    false
}

/// Resolves `(last_relevant_rev, last_relevant_at_ms)` for a suite with `trigger_paths`, combining
/// persisted snapshot relevance metadata with promoted tasks in [`HealthStoreContext`].
pub(super) fn resolve_last_relevant_promotion(
    trigger_paths: &[String],
    snap: Option<&FlywheelHealthSnapshot>,
    ctx: &HealthStoreContext,
) -> (Option<u64>, Option<i64>) {
    let Some(gs) = compile_globset(trigger_paths) else {
        return (None, None);
    };
    let mut best_rev = snap.and_then(|s| s.last_relevant_rev).filter(|&r| r > 0);
    let mut best_at = snap.and_then(|s| s.last_relevant_at_ms);

    for task in ctx.tasks.values() {
        let Some(rev) = task.promoted_rev else {
            continue;
        };
        if ctx.current_promoted_rev.is_some_and(|cur| rev > cur) {
            continue;
        }
        if !task.paths.iter().any(|p| globset_matches_path(&gs, p)) {
            continue;
        }
        match best_rev {
            None => {
                best_rev = Some(rev);
                best_at = Some(task.promoted_at_ms);
            }
            Some(cur) if rev > cur => {
                best_rev = Some(rev);
                best_at = Some(task.promoted_at_ms);
            }
            Some(cur) if rev == cur => {
                best_at = Some(best_at.map_or(task.promoted_at_ms, |t| t.max(task.promoted_at_ms)));
            }
            Some(_) => {}
        }
    }
    (best_rev, best_at)
}

fn format_compact_duration(ms: i64) -> String {
    let clamped = ms.max(0);
    if clamped < MINUTE_MS {
        let secs = clamped / 1_000;
        return format!("{secs}s");
    }
    if clamped < HOUR_MS {
        let mins = clamped / MINUTE_MS;
        return format!("{mins}m");
    }
    if clamped < DAY_MS {
        let hrs = clamped / HOUR_MS;
        let rem_mins = (clamped % HOUR_MS) / MINUTE_MS;
        if hrs < 6 && rem_mins > 0 {
            // Keep clean `4h` when exact hours, `4h 30m` when fractional.
            return format!("{hrs}h {rem_mins}m");
        }
        return format!("{hrs}h");
    }
    let days = clamped / DAY_MS;
    format!("{days}d")
}

fn min_opt_ms(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Input parameters for [`evaluate_suite_freshness`].
pub struct SuiteFreshnessInput<'a> {
    pub configured: bool,
    pub enabled: bool,
    pub schedule_cron: Option<&'a str>,
    pub trigger_paths: &'a [String],
    pub last_run_at_ms: Option<i64>,
    pub last_promoted_rev: Option<u64>,
    pub current_promoted_rev: Option<u64>,
    pub last_relevant_rev: Option<u64>,
    pub last_relevant_at_ms: Option<i64>,
    pub fix_promoted_since_run: bool,
    pub fix_promoted_at_ms: Option<i64>,
    pub now_ms: i64,
}

/// Pure, deterministic schedule- and path-aware freshness evaluator (`specs/flywheel.md` §2.3).
pub fn evaluate_suite_freshness(inp: &SuiteFreshnessInput<'_>) -> HealthSuiteFreshness {
    if !inp.configured {
        return HealthSuiteFreshness {
            state: HealthFreshnessState::Retired,
            label: "Retired".to_string(),
            detail: "Suite is no longer configured; snapshot retained until archived.".to_string(),
            next_due_at_ms: None,
            last_relevant_rev: None,
            fix_promoted_since_run: false,
        };
    }
    if !inp.enabled {
        return HealthSuiteFreshness {
            state: HealthFreshnessState::Disabled,
            label: "Disabled".to_string(),
            detail: "Suite is disabled in configuration.".to_string(),
            next_due_at_ms: None,
            last_relevant_rev: None,
            fix_promoted_since_run: false,
        };
    }

    let cron = inp.schedule_cron.map(str::trim).filter(|s| !s.is_empty());
    let has_paths = inp.trigger_paths.iter().any(|p| !p.trim().is_empty());
    let last_relevant_rev = if has_paths {
        inp.last_relevant_rev.filter(|&r| r > 0)
    } else {
        None
    };

    let Some(last_run_ms) = inp.last_run_at_ms else {
        let next_due_at_ms = cron.and_then(|c| next_cron_fire_after_ms(c, inp.now_ms));
        return HealthSuiteFreshness {
            state: HealthFreshnessState::NeverRun,
            label: "Not run".to_string(),
            detail: "Suite has not executed yet.".to_string(),
            next_due_at_ms,
            last_relevant_rev,
            fix_promoted_since_run: false,
        };
    };

    let age_ms = (inp.now_ms - last_run_ms).max(0);
    let age_text = format_compact_duration(age_ms);
    let recheck_due = inp
        .fix_promoted_since_run
        .then(|| {
            inp.fix_promoted_at_ms
                .map(|t| t.saturating_add(POST_FIX_RECHECK_DEBOUNCE_MS))
        })
        .flatten();

    let cron_eval = cron.and_then(|expr| {
        let next = next_cron_fire_after_ms(expr, last_run_ms)?;
        let interval = cron_cadence_interval_ms(expr, last_run_ms)?;
        let budget = MIN_CRON_FRESHNESS_BUDGET_MS.max(interval.saturating_mul(3) / 2);
        Some((next, budget, age_ms > budget))
    });

    let behind_relevant = if has_paths {
        match (last_relevant_rev, inp.last_promoted_rev.filter(|&r| r > 0)) {
            (Some(rel), Some(last)) if rel > last => Some(rel),
            (Some(rel), None)
                if inp
                    .last_relevant_at_ms
                    .is_some_and(|rel_ms| rel_ms > last_run_ms) =>
            {
                Some(rel)
            }
            _ => None,
        }
    } else {
        None
    };

    let (path_overdue, path_grace_due) = match behind_relevant {
        Some(_) => {
            let anchor = inp.last_relevant_at_ms.unwrap_or(last_run_ms);
            let unchecked_ms = (inp.now_ms - anchor).max(0);
            (
                unchecked_ms > PATH_FRESHNESS_GRACE_MS,
                Some(anchor.saturating_add(PATH_FRESHNESS_GRACE_MS)),
            )
        }
        None => (false, None),
    };

    let cron_next = cron_eval.map(|(n, _, _)| n);
    let cron_overdue = cron_eval.is_some_and(|(_, _, overdue)| overdue);
    let next_due_at_ms = min_opt_ms(recheck_due, min_opt_ms(cron_next, path_grace_due));

    match (has_paths, cron.is_some()) {
        // Cron-only & runtime telemetry suites: immune to unrelated code promotions.
        (false, true) => {
            if cron_overdue {
                let budget_text = cron_eval
                    .map(|(_, b, _)| format_compact_duration(b))
                    .unwrap_or_else(|| "schedule".to_string());
                HealthSuiteFreshness {
                    state: HealthFreshnessState::Stale,
                    label: format!("Stale · {age_text} ago"),
                    detail: format!(
                        "Last run {age_text} ago (overdue past {budget_text} schedule window)."
                    ),
                    next_due_at_ms,
                    last_relevant_rev: None,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            } else {
                let label = if inp.fix_promoted_since_run {
                    "Fix landed · re-checking".to_string()
                } else if let Some(next) = cron_next {
                    if next > inp.now_ms {
                        let rem = format_compact_duration(next - inp.now_ms);
                        format!("{age_text} ago · next {rem}")
                    } else {
                        format!("{age_text} ago · due now")
                    }
                } else {
                    format!("{age_text} ago")
                };
                let detail = if inp.fix_promoted_since_run {
                    format!("Linked fix promoted; targeted re-check scheduled (last run {age_text} ago).")
                } else {
                    format!("On schedule; last run {age_text} ago.")
                };
                HealthSuiteFreshness {
                    state: HealthFreshnessState::ScheduledOk,
                    label,
                    detail,
                    next_due_at_ms,
                    last_relevant_rev: None,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            }
        }
        // Path-triggered suites: compare `last_promoted_rev` against `last_relevant_rev`.
        (true, false) => {
            if let (true, Some(rel)) = (path_overdue, behind_relevant) {
                HealthSuiteFreshness {
                    state: HealthFreshnessState::Stale,
                    label: format!("Stale · behind @{rel}"),
                    detail: format!(
                        "Matching path promoted at @{rel} over 5m ago (last run {age_text} ago)."
                    ),
                    next_due_at_ms,
                    last_relevant_rev,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            } else {
                let (label, detail) = format_current_path_copy(
                    inp.last_promoted_rev.filter(|&r| r > 0),
                    inp.current_promoted_rev.filter(|&r| r > 0),
                    behind_relevant,
                    inp.fix_promoted_since_run,
                    &age_text,
                );
                HealthSuiteFreshness {
                    state: HealthFreshnessState::Current,
                    label,
                    detail,
                    next_due_at_ms,
                    last_relevant_rev,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            }
        }
        // Hybrid suites: stale if either cron-overdue or path-overdue past 5m grace.
        (true, true) => {
            if path_overdue || cron_overdue {
                let (label, detail) = match (path_overdue, behind_relevant, cron_overdue) {
                    (true, Some(rel), true) => (
                        format!("Stale · behind @{rel}"),
                        format!(
                            "Matching path promoted at @{rel} over 5m ago and schedule overdue (last run {age_text} ago)."
                        ),
                    ),
                    (true, Some(rel), false) => (
                        format!("Stale · behind @{rel}"),
                        format!(
                            "Matching path promoted at @{rel} over 5m ago (last run {age_text} ago)."
                        ),
                    ),
                    _ => (
                        format!("Stale · {age_text} ago"),
                        format!("Schedule overdue (last run {age_text} ago)."),
                    ),
                };
                HealthSuiteFreshness {
                    state: HealthFreshnessState::Stale,
                    label,
                    detail,
                    next_due_at_ms,
                    last_relevant_rev,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            } else {
                let (label, detail) = format_current_path_copy(
                    inp.last_promoted_rev.filter(|&r| r > 0),
                    inp.current_promoted_rev.filter(|&r| r > 0),
                    behind_relevant,
                    inp.fix_promoted_since_run,
                    &age_text,
                );
                HealthSuiteFreshness {
                    state: HealthFreshnessState::Current,
                    label,
                    detail,
                    next_due_at_ms,
                    last_relevant_rev,
                    fix_promoted_since_run: inp.fix_promoted_since_run,
                }
            }
        }
        // Manual-only suites (neither `trigger_paths` nor `schedule_cron`).
        (false, false) => {
            let (label, detail) = if inp.fix_promoted_since_run {
                (
                    "Fix landed · re-checking".to_string(),
                    format!(
                        "Linked fix promoted; targeted re-check scheduled (last run {age_text} ago)."
                    ),
                )
            } else {
                (
                    format!("Current · {age_text} ago"),
                    format!("Manual suite; last run {age_text} ago."),
                )
            };
            HealthSuiteFreshness {
                state: HealthFreshnessState::Current,
                label,
                detail,
                next_due_at_ms,
                last_relevant_rev: None,
                fix_promoted_since_run: inp.fix_promoted_since_run,
            }
        }
    }
}

fn format_current_path_copy(
    last_rev: Option<u64>,
    cur_rev: Option<u64>,
    behind_relevant: Option<u64>,
    fix_promoted_since_run: bool,
    age_text: &str,
) -> (String, String) {
    if fix_promoted_since_run {
        return (
            "Fix landed · re-checking".to_string(),
            format!("Linked fix promoted; targeted re-check scheduled (last run {age_text} ago)."),
        );
    }
    if let Some(rel) = behind_relevant {
        return (
            format!("Current · @{rel} pending"),
            format!("Matching path promoted at @{rel}; within 5m post-promote grace window."),
        );
    }
    match (last_rev, cur_rev) {
        (Some(last), Some(cur)) if cur > last => (
            format!("Current · no matching changes since @{last}"),
            format!(
                "No watched paths changed between @{last} and @{cur} (last run {age_text} ago)."
            ),
        ),
        (Some(last), _) => (
            format!("Current · @{last}"),
            format!("Checked at @{last} ({age_text} ago)."),
        ),
        (None, _) => (
            format!("Current · {age_text} ago"),
            format!("No unchecked watched-path promotions (last run {age_text} ago)."),
        ),
    }
}

pub(super) fn project_configured_suite_freshness(
    suite: &HealthSuiteConfig,
    snap: Option<&FlywheelHealthSnapshot>,
    ctx: &HealthStoreContext,
    now_ms: i64,
) -> HealthSuiteFreshness {
    let (last_relevant_rev, last_relevant_at_ms) =
        resolve_last_relevant_promotion(&suite.trigger_paths, snap, ctx);
    let last_run_at_ms = snap.map(|s| s.last_run_at_ms);
    let last_promoted_rev = snap.and_then(|s| s.last_promoted_rev);
    let (fix_promoted_since_run, fix_promoted_at_ms, _, _) =
        detect_fix_promoted_since_run(&suite.id, last_run_at_ms, last_promoted_rev, ctx);
    evaluate_suite_freshness(&SuiteFreshnessInput {
        configured: true,
        enabled: suite.enabled,
        schedule_cron: suite.schedule_cron.as_deref(),
        trigger_paths: &suite.trigger_paths,
        last_run_at_ms,
        last_promoted_rev,
        current_promoted_rev: ctx.current_promoted_rev,
        last_relevant_rev,
        last_relevant_at_ms,
        fix_promoted_since_run,
        fix_promoted_at_ms,
        now_ms,
    })
}
