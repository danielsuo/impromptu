use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use impromptu_core::state::{CommitError, CommitOp, Node, Precondition, StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::config::FlywheelConfig;
use crate::landing_gate::{is_done_status, parse_pos_ts_ms};
use crate::promote_train::{
    build_submit_rebound_patch, check_fresh_submit_eligibility, check_touched_doc_hygiene,
    classify_batch_tier, classify_presubmit_scope, compute_merge_train_backoff_ms,
    extract_task_scopes, scopes_overlap, task_has_submitted_field, task_pending_cl_str,
    task_status, task_submitted_cl_num, truncate_cached_failure_error, BatchTier, BoxFuture,
    FreshSubmitEligibility, MergeTrainState, PreSubmitCheckScope, PromoteCmdError, PromoteTrain,
    SubmitOutcome, SubmitRunReport, EVENT_TRACE_PROMOTE_TRAIN,
};
use crate::ui_assets::{is_frontend_test_path, RepoChangedFile, DEFAULT_PLUGIN_ROOT_PREFIXES};

mod shell;
pub use shell::{
    resolve_protected_root_overrides, ProtectedRootOverrides, ShellIntegrationWorkspaceOps,
    ENV_OWNER_APPROVED_CORE, ENV_OWNER_APPROVED_IMP, PROTECTED_ROOT_APPROVALS_NODE_ID,
};

fn trim_non_empty(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn format_base_rev(rev: Option<u64>) -> String {
    rev.map_or_else(|| "unknown".to_string(), |r| r.to_string())
}

pub const EVENT_BATCH_ASSEMBLED: &str = "flywheel.batch.assembled";
pub const EVENT_BATCH_PEELED: &str = "flywheel.batch.peeled";
pub const EVENT_BATCH_VERIFIED: &str = "flywheel.batch.verified";
pub const EVENT_BATCH_FAST_PATH_SUBMITTED: &str = "flywheel.batch.fast_path_submitted";
pub const EVENT_BATCH_FAST_PATH_FALLBACK: &str = "flywheel.batch.fast_path_fallback";
pub const EVENT_BATCH_SUBMITTED: &str = "flywheel.batch.submitted";
pub const EVENT_BATCH_PROMOTED: &str = "flywheel.batch.promoted";
/// Maximum age (ms) for a worker's verified post-edit receipt to qualify for fast-path submit (45 min).
pub const FAST_PATH_RECEIPT_MAX_AGE_MS: i64 = 45 * 60 * 1000;
const FAST_PATH_MAX_CLOCK_SKEW_MS: i64 = 60 * 1000;
/// Minimum approved/ready wait duration (ms) before a `P3+` task qualifies for the single reserved
/// trailing anti-starvation batch slot (4 hours).
pub const AGED_LOW_PRIO_MIN_WAIT_MS: i64 = 4 * 60 * 60 * 1_000;
/// Minimum batch size cap required before reserving the trailing slot for an aged `P3+` task.
pub const AGED_LOW_PRIO_MIN_BATCH_CAP: usize = 3;
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a merge-train batch fails.
pub const ACTION_MERGE_TRAIN_FAILED: &str = "merge_train_failed";
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a merge-train batch aborts
/// without peeling because clean `base_rev` already fails the same verification gate.
pub const ACTION_MERGE_TRAIN_BASELINE_RED: &str = "merge_train_baseline_red";
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a multi-task merge-train batch
/// shrinks after a verification timeout, deferring trimmed tasks untouched.
pub const ACTION_MERGE_TRAIN_SHRUNK: &str = "merge_train_shrunk";
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a merge-train batch defers
/// transiently (e.g. `EX_TEMPFAIL` commit-index lag, moving `base_rev`, or exhausted verify phase
/// budget) without incrementing `consecutive_errors` or falsely peeling candidates.
pub const ACTION_MERGE_TRAIN_DEFERRED: &str = "merge_train_deferred";
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a merge-train stack verification
/// failure enters bisection or narrows `[lo, hi]`.
pub const ACTION_MERGE_TRAIN_BISECT_STEP: &str = "merge_train_bisect_step";
/// `action` field emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] when a post-boot stale `active_prep`
/// lease is reaped and reset (including when the host PID is still alive).
pub const ACTION_STALE_PREP_RECOVERED: &str = "stale_prep_recovered";
/// `reason` discriminator emitted on baseline-red [`EVENT_TRACE_PROMOTE_TRAIN`] payloads.
pub const REASON_BASELINE_RED: &str = "baseline_red";
/// `reason` discriminator emitted on timeout-shrink / phase-timeout [`EVENT_TRACE_PROMOTE_TRAIN`] payloads.
pub const REASON_VERIFY_TIMEOUT: &str = "verify_timeout";
/// `reason` discriminator emitted on transient `EX_TEMPFAIL` [`EVENT_TRACE_PROMOTE_TRAIN`] payloads.
pub const REASON_TEMPFAIL: &str = "tempfail";
/// `reason` discriminator emitted when an `active_prep` exceeds its max wall-clock or idle lease.
pub const REASON_PREP_LEASE_EXPIRED: &str = "prep_lease_expired";
/// `reason` discriminator emitted when an `active_prep` belongs to a dead non-self PID.
pub const REASON_PREP_OWNER_DEAD: &str = "prep_owner_dead";

const ACTION_BOOT_RESET_STALE_PREP: &str = "boot_reset_stale_prep";
const ACTION_STACK_WORKSPACE_RECOVERED: &str = "stack_workspace_recovered";
const ACTION_MERGE_TRAIN_WITHDRAWN_PRUNED: &str = "merge_train_withdrawn_pruned";
const CHECK_DOC_HYGIENE: &str = "doc_hygiene";
const CHECK_BLOCKING_HEALTH_GATES: &str = "blocking_health_gates";
const CHECK_VERIFY_JOIN: &str = "verify_join";

/// Maximum hold window (ms) to wait for a P0 candidate's first transient `TempFail` retry before
/// launching a strictly lower-priority batch without it.
const MAX_URGENT_RETRY_HOLD_MS: u64 = 60_000;
/// Short retry backoff cap (ms) for batch-level transient `EX_TEMPFAIL` deferrals (e.g. 1-2s
/// commit-index/replica lag on `integration_prepare`) so they retry promptly without stalling the
/// queue behind the 5-minute exponential hard-error cap.
const MAX_TEMPFAIL_DEFER_BACKOFF_MS: u64 = 5_000;
/// Multiplier over `effective_verify_timeout_secs()` bounding cumulative `verifying` + bisection
/// wall-clock duration for a single batch.
const VERIFY_PHASE_BUDGET_MULTIPLIER: u64 = 2;
/// Hard ceiling (s) on cumulative multi-step `verifying` + bisection wall-clock duration (unless a
/// single `verify_timeout_secs` is explicitly configured larger).
const MAX_VERIFY_PHASE_BUDGET_SECS: u64 = 1_800;
/// Small grace window letting `ShellIntegrationWorkspaceOps` reap its child PGID and report the
/// exact subcommand timeout label before the coordinator cancels a non-responsive `ops` future.
const OP_TIMEOUT_GRACE: Duration = Duration::from_millis(250);
/// Bounded grace window after cancelling an overdue `ops` future so `run_command_pgid` can finish
/// killing and reaping its child process group before any follow-up `prepare_workspace` runs.
const OP_REAP_GRACE: Duration = Duration::from_millis(500);
/// Maximum number of non-head P0 candidates probed solo when clean `base_rev` is red on a
/// multi-candidate batch.
const MAX_P0_SOLO_REPAIR_PROBES: usize = 4;
/// Maximum `BaselineAdvanced` re-verify cycles without shrinking the stack before deferring via
/// `PipelineError::TempFail` (avoiding false peels and global `consecutive_errors` backoff).
const MAX_BASELINE_ADVANCE_RETRIES: u8 = 2;
/// Marker appended after a single bounded transient/stale-base retry fails so callers preserve
/// full failure diagnostics without double-retrying across `shell` and coordinator layers.
pub(super) const TRANSIENT_RETRY_EXHAUSTED_NOTE: &str = "[transient retry 1/1 failed]";
/// Brief pause before retrying a single transient exec/lock error (e.g. `ETXTBSY`) in place.
pub(super) const TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(50);

#[derive(Clone)]
struct OpScope {
    deadline: Instant,
    cancel: CancellationToken,
}

tokio::task_local! {
    static OP_SCOPE: OpScope;
}

pub(super) fn clamp_to_op_deadline(default: Duration) -> Duration {
    OP_SCOPE
        .try_with(|s| default.min(s.deadline.saturating_duration_since(Instant::now())))
        .unwrap_or(default)
}

pub(super) fn current_op_cancel() -> Option<CancellationToken> {
    OP_SCOPE.try_with(|s| s.cancel.clone()).ok()
}

/// Maximum number of one-shot `per_verify` deadline-floor extensions per batch: one for the
/// clean-base probe (`probe_baseline_for_candidate`) and one for solo-P0 rescue
/// (`try_rescue_stacked_p0_repair`).
const MAX_VERIFY_PHASE_FLOOR_EXTENSIONS: u64 = 2;

pub(crate) fn verify_phase_budget(cfg: &FlywheelConfig) -> Duration {
    let per_verify = cfg.landing.effective_verify_timeout_secs();
    let scaled = per_verify.saturating_mul(VERIFY_PHASE_BUDGET_MULTIPLIER);
    Duration::from_secs(scaled.min(MAX_VERIFY_PHASE_BUDGET_SECS.max(per_verify)))
}

/// Shared upper bound for the `verifying` phase covering `verify_phase_budget` plus both bounded
/// one-shot `per_verify` deadline-floor extensions (clean-base probe and solo-P0 rescue).
pub(crate) fn verify_phase_upper_bound(cfg: &FlywheelConfig) -> Duration {
    let per_verify = cfg.landing.effective_verify_timeout_secs();
    let extensions = per_verify.saturating_mul(MAX_VERIFY_PHASE_FLOOR_EXTENSIONS);
    Duration::from_secs(
        verify_phase_budget(cfg)
            .as_secs()
            .saturating_add(extensions),
    )
}

pub(crate) fn active_prep_lease_ms(cfg: &FlywheelConfig, phase: &str) -> i64 {
    let submit_s = cfg.landing.submit_timeout_secs.max(1);
    let max_batch = cfg
        .landing
        .effective_max_batch_size()
        .unwrap_or(8)
        .clamp(2, 32) as u64;
    let secs = match phase {
        PHASE_VERIFYING => verify_phase_upper_bound(cfg)
            .as_secs()
            .saturating_add(submit_s),
        PHASE_SUBMITTING => submit_s.saturating_mul(max_batch),
        _ => submit_s
            .saturating_mul(2)
            .max(cfg.landing.effective_verify_timeout_secs()),
    };
    i64::try_from(secs.saturating_mul(1_000)).unwrap_or(i64::MAX)
}

pub(crate) fn submit_step_watchdog_budget(cfg: &FlywheelConfig) -> Duration {
    let submit_s = cfg.landing.submit_timeout_secs.max(1);
    let max_batch = cfg
        .landing
        .effective_max_batch_size()
        .unwrap_or(8)
        .clamp(2, 32) as u64;
    let extra = submit_s.saturating_mul(max_batch.saturating_add(3));
    Duration::from_secs(
        verify_phase_upper_bound(cfg)
            .as_secs()
            .saturating_add(extra),
    )
}

pub(crate) fn active_prep_idle_lease_ms(cfg: &FlywheelConfig) -> i64 {
    let submit_s = cfg.landing.submit_timeout_secs.max(1);
    let verify_s = cfg.landing.effective_verify_timeout_secs();
    i64::try_from(verify_s.saturating_add(submit_s).saturating_mul(1_000)).unwrap_or(i64::MAX)
}

fn compute_tempfail_defer_backoff_ms(retry_backoff_ms: u64) -> i64 {
    let capped = retry_backoff_ms.min(MAX_TEMPFAIL_DEFER_BACKOFF_MS);
    i64::try_from(capped).unwrap_or(MAX_TEMPFAIL_DEFER_BACKOFF_MS as i64)
}

pub(crate) fn is_prep_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        i32::try_from(pid)
            .ok()
            .is_some_and(crate::child::is_pid_alive)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Result of evaluating an [`ActivePrepState`] lease against wall-clock, idle, and owner-PID
/// liveness rules (shared by `MergeTrainCoordinator` stale-prep recovery and `PromoteTrain`
/// pre-cutover draining).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivePrepLeaseEval {
    pub lease_ms: i64,
    pub idle_lease_ms: i64,
    pub age_ms: i64,
    pub idle_ms: i64,
    pub lease_expired: bool,
    pub dead_owner: bool,
}

impl ActivePrepLeaseEval {
    pub(crate) const fn is_live(self) -> bool {
        !self.lease_expired && !self.dead_owner
    }

    pub(crate) const fn stale_reason(self) -> Option<&'static str> {
        if self.lease_expired {
            Some(REASON_PREP_LEASE_EXPIRED)
        } else if self.dead_owner {
            Some(REASON_PREP_OWNER_DEAD)
        } else {
            None
        }
    }
}

pub(crate) fn eval_active_prep_lease(
    active: &ActivePrepState,
    state_updated_at_ms: i64,
    now_ms: i64,
    cfg: &FlywheelConfig,
) -> ActivePrepLeaseEval {
    let lease_ms = active_prep_lease_ms(cfg, &active.phase);
    let idle_lease_ms = active_prep_idle_lease_ms(cfg);
    let age_ms = now_ms.saturating_sub(active.started_at_ms);
    let last_touch_ms = state_updated_at_ms.max(active.started_at_ms);
    let idle_ms = now_ms.saturating_sub(last_touch_ms);
    let lease_expired = age_ms >= lease_ms || idle_ms >= idle_lease_ms;
    let dead_owner =
        active.pid == 0 || (active.pid != std::process::id() && !is_prep_pid_alive(active.pid));
    ActivePrepLeaseEval {
        lease_ms,
        idle_lease_ms,
        age_ms,
        idle_ms,
        lease_expired,
        dead_owner,
    }
}

pub(crate) fn is_drainable_merge_train_phase(phase: &str) -> bool {
    matches!(phase, PHASE_REBASING | PHASE_SUBMITTING)
}

async fn run_with_op_deadline<T>(budget: Duration, fut: impl Future<Output = T>) -> Result<T, ()> {
    let deadline = Instant::now() + budget;
    let cancel = CancellationToken::new();
    let scope = OpScope {
        deadline,
        cancel: cancel.clone(),
    };
    let mut scoped = std::pin::pin!(OP_SCOPE.scope(scope, fut));
    match tokio::time::timeout(budget.saturating_add(OP_TIMEOUT_GRACE), scoped.as_mut()).await {
        Ok(val) => Ok(val),
        Err(_) => {
            cancel.cancel();
            let _ = tokio::time::timeout(OP_REAP_GRACE, scoped.as_mut()).await;
            Err(())
        }
    }
}

fn timeout_secs_label(d: Duration) -> u64 {
    d.as_secs().max(1)
}

const PHASE_ASSEMBLING: &str = "assembling";
const PHASE_VERIFYING: &str = "verifying";
const PHASE_REBASING: &str = "rebasing";
const PHASE_SUBMITTING: &str = "submitting";

/// In-memory handoff describing the Batch K promotion currently running on Lane 2 (`promote_lock`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePromoteBatch {
    pub batch_id: u64,
    pub target_rev: u64,
    pub started_at_ms: i64,
}

/// Durable preparation checkpoint written to `MergeTrainState.active_prep` so an unclean exit
/// during speculative Batch K+1 assembly/verification resets cleanly on next boot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePrepState {
    pub batch_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<u64>,
    pub phase: String,
    #[serde(default)]
    pub candidate_task_ids: Vec<String>,
    pub pid: u32,
    pub started_at_ms: i64,
}

/// Typed diagnostic recorded when clean `base_rev` already fails the same verification gate as
/// `stacked[0]`, aborting/deferring the batch instead of peeling healthy candidates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineRedDiagnostic {
    pub batch_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<u64>,
    pub failing_check: String,
    pub error: String,
    #[serde(default)]
    pub deferred_task_ids: Vec<String>,
    pub detected_at_ms: i64,
}

impl BaselineRedDiagnostic {
    pub fn summary(&self) -> String {
        format!(
            "{REASON_BASELINE_RED}: clean base_rev {} already fails `{}` ({} task(s) deferred without peeling): {}",
            format_base_rev(self.base_rev),
            self.failing_check,
            self.deferred_task_ids.len(),
            self.error
        )
    }
    pub fn is_deferred(&self, task: &Node) -> bool {
        task.updated_at <= self.detected_at_ms
            && self.deferred_task_ids.iter().any(|id| id == &task.id)
    }
}

/// Receipt returned after preparing/resetting the isolated integration workspace.
/// `base_rev` records the actual resolved revision (at least any requested floor, or latest
/// `@HEAD` when the adapter advances past it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationPrepReceipt {
    pub workspace_root: PathBuf,
    pub base_rev: Option<u64>,
}

/// Result of running per-candidate disjoint preparation before sequential stack assembly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidatePrepOutcome {
    Ready,
    Conflict {
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
    Fatal {
        error: String,
    },
}

/// Result of speculatively stacking one pending approved change onto the Batch K+1 integration tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StackCandidateOutcome {
    Merged {
        rev_id: String,
        changed_files: Vec<String>,
    },
    AlreadySubmitted {
        submitted_cl: u64,
        receipt: Value,
    },
    Conflict {
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
    Fatal {
        error: String,
    },
}

/// Result of running combined parallel pre-submit verification checks against the merged Batch K+1 tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyStackOutcome {
    Passed {
        checks: Vec<String>,
        duration_ms: u64,
    },
    Failed {
        failing_check: String,
        error: String,
    },
    TempFail {
        error: String,
        /// `true` when the transient failure came from a wall-clock verification timeout (so
        /// multi-task stacks shrink instead of backing off the entire batch).
        timed_out: bool,
    },
}

/// Result of checking whether external `@HEAD` advanced past `base_rev` and rebasing Batch K+1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadRebaseOutcome {
    FastForward {
        head_rev: u64,
    },
    RebasedCleanNoOverlap {
        head_rev: u64,
        external_files: Vec<String>,
    },
    RebasedNeedsReverify {
        head_rev: u64,
        external_files: Vec<String>,
    },
    Conflict {
        head_rev: u64,
        conflicting_task_ids: Vec<String>,
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
}

/// Trait abstracting speculative integration-workspace assembly, parallel verification, and
/// `@HEAD` incremental rebasing for `MergeTrainCoordinator`.
pub trait IntegrationWorkspaceOps: Send + Sync {
    /// Resets and prepares the isolated integration workspace to latest `@HEAD`.
    /// `base_rev` is an optional minimum revision floor (never a ceiling/pin that rewinds behind
    /// newer submitted `@HEAD` revisions); `None` requests latest `@HEAD` without exporting a floor.
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>>;

    /// Typed variant of [`Self::reset_and_prepare`] preserving transient `PromoteCmdError::TempFail`
    /// (e.g. `EX_TEMPFAIL` exit 75 commit-index/replica lag or bounded subprocess timeout) so
    /// [`MergeTrainCoordinator`] retries promptly without escalating `consecutive_errors`.
    fn reset_and_prepare_checked<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
        Box::pin(async move {
            self.reset_and_prepare(base_rev, cfg)
                .await
                .map_err(PromoteCmdError::Fatal)
        })
    }

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>>;

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>>;

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>>;

    /// Runs a single named verification gate (matching a `failing_check` label previously returned
    /// by [`Self::verify_merged_stack`]) against the prepared workspace, used during binary-search
    /// culprit isolation and clean-`base_rev` probing without re-running unrelated gates.
    /// Defaults to [`Self::verify_merged_stack`].
    fn verify_stack_check<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        check: &'a str,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        let _ = check;
        self.verify_merged_stack(prep, stacked, scope, touched_files, cfg)
    }

    /// Runs all active verification gates against the prepared workspace except a single named
    /// check label (`skip_check`) that already passed on the exact same untouched workspace (e.g.
    /// a live `last_passed_prefix` reused in place after a tail bisection peel).
    /// Defaults to [`Self::verify_merged_stack`] for backward compatibility with custom impls.
    fn verify_merged_stack_except<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        skip_check: &'a str,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        let _ = skip_check;
        self.verify_merged_stack(prep, stacked, scope, touched_files, cfg)
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        stacked: &'a [&'a Node],
        touched_files: &'a [String],
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>>;

    /// Returns the exact repo-relative paths modified across `(from_rev, to_rev]`, or `None` when
    /// range diffing is unavailable (fast-path callers fail closed on `None`).
    fn diff_rev_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
        let _ = (prep, cfg);
        Box::pin(async move {
            if to_rev <= from_rev {
                Ok(Some(Vec::new()))
            } else {
                Ok(None)
            }
        })
    }
}

struct VerifyFailureCtx {
    failing_check: String,
    reason: String,
    base_rev: Option<u64>,
    touched_files: Vec<String>,
    scope: PreSubmitCheckScope,
}

struct BisectStepTrace<'a> {
    stage: &'static str,
    failing_check: &'a str,
    base_rev: Option<u64>,
    lo: usize,
    hi: usize,
    mid: Option<usize>,
    candidates: &'a [StackedCandidate],
    prefix: &'a [StackedCandidate],
    error: Option<&'a str>,
}

const BISECT_TRIGGER_MARKER: &str = "; triggered by ";
const MAX_BISECT_TIMEOUT_PREFIX_BYTES: usize = 768;

fn attach_bisect_failure_parts(error: &str, failing_check: &str, failure_reason: &str) -> String {
    let trimmed_err = error.trim();
    if trimmed_err.contains(BISECT_TRIGGER_MARKER) {
        return truncate_cached_failure_error(trimmed_err);
    }
    let reason = trim_non_empty(failure_reason);
    let check = trim_non_empty(failing_check);
    if reason.is_some_and(|r| trimmed_err.contains(r)) {
        return truncate_cached_failure_error(trimmed_err);
    }
    let summary = match (check, reason) {
        (Some(c), Some(r)) if !r.contains(c) && !trimmed_err.contains(&format!("`{c}`")) => {
            format!("`{c}`: {r}")
        }
        (_, Some(r)) => r.to_string(),
        (Some(c), None) if !trimmed_err.contains(&format!("`{c}`")) => format!("`{c}`"),
        _ => return error.to_string(),
    };
    if trimmed_err.is_empty() {
        return truncate_cached_failure_error(&summary);
    }
    let prefix = if trimmed_err.len() <= MAX_BISECT_TIMEOUT_PREFIX_BYTES {
        trimmed_err
    } else {
        let mut end = MAX_BISECT_TIMEOUT_PREFIX_BYTES;
        while end > 0 && !trimmed_err.is_char_boundary(end) {
            end -= 1;
        }
        &trimmed_err[..end]
    };
    truncate_cached_failure_error(&format!("{prefix}{BISECT_TRIGGER_MARKER}{summary}"))
}

fn attach_bisect_failure_context(error: &str, failure: Option<&VerifyFailureCtx>) -> String {
    match failure {
        Some(f) => attach_bisect_failure_parts(error, &f.failing_check, &f.reason),
        None => error.to_string(),
    }
}

enum BatchFailure<'a> {
    Error(&'a str),
    BaselineRed(&'a BaselineRedDiagnostic),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PipelineError {
    TempFail(String),
    Fatal(String),
}

impl From<String> for PipelineError {
    fn from(s: String) -> Self {
        Self::Fatal(s)
    }
}

impl From<PromoteCmdError> for PipelineError {
    fn from(err: PromoteCmdError) -> Self {
        match err {
            PromoteCmdError::TempFail(s) => Self::TempFail(s),
            PromoteCmdError::Fatal(s) => Self::Fatal(s),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepLeaseStatus {
    Ready,
    ActiveLeaseHeld,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VerifyCheckFilter<'a> {
    All,
    Only(&'a str),
    Except(&'a str),
}

impl<'a> VerifyCheckFilter<'a> {
    pub(super) fn includes(self, label: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(target) => target == label,
            Self::Except(skip) => skip != label,
        }
    }

    fn timeout_target(self) -> &'a str {
        match self {
            Self::Only(target) => target,
            Self::All | Self::Except(_) => "pre-submit verification",
        }
    }
}

#[derive(Clone, Debug)]
struct VerifiedBisectPrefix {
    prep: IntegrationPrepReceipt,
    stacked: Vec<StackedCandidate>,
    passed_check: String,
}

fn verified_prefix_matches(
    verified: &VerifiedBisectPrefix,
    expected_prefix: &[StackedCandidate],
    min_base_rev: Option<u64>,
) -> bool {
    if expected_prefix.is_empty()
        || verified.prep.base_rev < min_base_rev
        || verified.stacked.len() != expected_prefix.len()
    {
        return false;
    }
    verified
        .stacked
        .iter()
        .zip(expected_prefix.iter())
        .all(|(actual, expected)| {
            actual.task.id == expected.task.id
                && task_pending_cl_str(&actual.task) == task_pending_cl_str(&expected.task)
        })
}

#[derive(Clone, Debug)]
enum BisectOutcome {
    Isolated {
        culprit_idx: usize,
        reason: String,
        /// Live, untouched workspace prefix that passed `passed_check` immediately before
        /// isolation; `None` after any later failed `mid`, workspace reset, baseline probe, or
        /// `recheck_on_base`.
        verified_prefix: Option<VerifiedBisectPrefix>,
    },
    BaselineRed {
        base_rev: Option<u64>,
        failing_check: String,
        error: String,
    },
    /// Clean `base_rev` advanced past the failing revision and the candidate no longer fails the
    /// gate on that newer revision; reuse any already-stacked `verified` prefix `(prefix,
    /// next_idx)` in place (or rebuild onto `base_rev`) and re-verify under a bounded retry cap.
    BaselineAdvanced {
        base_rev: Option<u64>,
        verified: Option<(VerifiedBisectPrefix, usize)>,
    },
    /// A multi-task bisection prefix timed out; shrink the batch to `stacked[..keep_len]` and
    /// defer the trimmed tail cleanly without marking it as a failure.
    PrefixTimedOut {
        keep_len: usize,
        error: String,
        /// Narrowed `(lo, hi)` bracket in `stacked` when the verify phase budget is also exhausted.
        bracket: Option<(usize, usize)>,
    },
    /// Cumulative `verifying` phase wall-clock budget expired mid-bisection.
    PhaseTimedOut {
        error: String,
        /// Narrowed `(lo, hi)` bracket in `stacked` (`0 < lo < stacked.len()` cools `stacked[lo..=hi]`).
        bracket: Option<(usize, usize)>,
    },
    /// Newly ready P0 repair candidate(s) arrived mid-bisection; switch to the rebuilt P0-only
    /// stack and re-verify once instead of continuing remaining prefix probes.
    Preempted {
        prep: IntegrationPrepReceipt,
        stacked: Vec<StackedCandidate>,
    },
    TempFail {
        error: String,
    },
}

struct StackAttempt {
    outcome: StackCandidateOutcome,
    workspace_dirty: bool,
}

fn is_stack_outcome_dirty(
    outcome: &StackCandidateOutcome,
    rollback: shell::StackRollbackState,
) -> bool {
    match outcome {
        StackCandidateOutcome::Merged { .. } | StackCandidateOutcome::AlreadySubmitted { .. } => {
            false
        }
        StackCandidateOutcome::Conflict { .. } => {
            rollback == shell::StackRollbackState::PotentiallyDirty
        }
        StackCandidateOutcome::TempFail { .. } | StackCandidateOutcome::Fatal { .. } => {
            rollback != shell::StackRollbackState::CleanRollback
        }
    }
}

#[derive(Clone, Debug)]
struct StackedCandidate {
    task: Node,
    changed_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareBase {
    /// Request latest `@HEAD` (`None`), enforcing `min_rev` strictly as a lower bound.
    Head { min_rev: Option<u64> },
    /// Request an already-resolved floor revision directly (e.g. rebuild or bisection).
    AtLeast(Option<u64>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerifyFloorSlot {
    CleanBaseProbe,
    SoloP0Rescue,
}

struct BatchRunCtx<'a> {
    batch_id: u64,
    min_base_rev: Option<u64>,
    prep_start_ms: i64,
    active_promote: Option<ActivePromoteBatch>,
    phase: &'static str,
    workspace_prepared: bool,
    prior_baseline_red: Option<BaselineRedDiagnostic>,
    baseline_recovery: bool,
    stack_verified: bool,
    baseline_confirmed_green: bool,
    shrunk_for_timeout: bool,
    verify_deadline: Option<Instant>,
    verify_budget: Duration,
    clean_base_probe_floor_used: bool,
    solo_p0_rescue_floor_used: bool,
    report: SubmitRunReport,
    peeled_conflicts: usize,
    isolated_commit_err: Option<String>,
    exact_stack_files: std::sync::Mutex<BTreeMap<String, Vec<String>>>,
    retried_stack_tasks: BTreeSet<String>,
    transient_verify_retried: bool,
    mid_verify_p0_preempted: bool,
    cfg: &'a FlywheelConfig,
}

impl<'a> BatchRunCtx<'a> {
    fn new(
        batch_id: u64,
        min_base_rev: Option<u64>,
        prep_start_ms: i64,
        active_promote: Option<ActivePromoteBatch>,
        prior_baseline_red: Option<BaselineRedDiagnostic>,
        baseline_recovery: bool,
        cfg: &'a FlywheelConfig,
    ) -> Self {
        Self {
            batch_id,
            min_base_rev,
            prep_start_ms,
            active_promote,
            phase: PHASE_ASSEMBLING,
            workspace_prepared: false,
            prior_baseline_red,
            baseline_recovery,
            stack_verified: false,
            baseline_confirmed_green: false,
            shrunk_for_timeout: false,
            verify_deadline: None,
            verify_budget: verify_phase_budget(cfg),
            clean_base_probe_floor_used: false,
            solo_p0_rescue_floor_used: false,
            report: SubmitRunReport::default(),
            peeled_conflicts: 0,
            isolated_commit_err: None,
            exact_stack_files: std::sync::Mutex::new(BTreeMap::new()),
            retried_stack_tasks: BTreeSet::new(),
            transient_verify_retried: false,
            mid_verify_p0_preempted: false,
            cfg,
        }
    }

    fn arm_verify_deadline(&mut self) {
        self.verify_budget = verify_phase_budget(self.cfg);
        self.verify_deadline
            .get_or_insert_with(|| Instant::now() + self.verify_budget);
    }

    fn active_verify_deadline(&self) -> Option<Instant> {
        (self.phase == PHASE_VERIFYING)
            .then_some(self.verify_deadline)
            .flatten()
    }

    fn verify_phase_exhausted(&self) -> bool {
        self.verify_deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    /// Extends an armed, non-exhausted `verify_deadline` to at least `now + min_remaining` without
    /// ever shrinking it. Returns `true` only when the deadline actually advances.
    fn ensure_min_verify_remaining(&mut self, min_remaining: Duration) -> bool {
        let Some(dl) = self.verify_deadline else {
            return false;
        };
        let now = Instant::now();
        if now >= dl {
            return false;
        }
        let target = now.checked_add(min_remaining).unwrap_or(dl);
        if target <= dl {
            return false;
        }
        self.verify_deadline = Some(target);
        true
    }

    /// Grants at most one `per_verify` deadline floor per batch for `slot` when `verify_deadline`
    /// is armed, not yet exhausted, and has strictly less than `per_verify` remaining. Leaving the
    /// flag unconsumed when `remaining >= per_verify` or already exhausted preserves the one-shot
    /// floor for an actual tail-budget squeeze without shrinking a larger remaining budget.
    fn ensure_min_verify_remaining_once(&mut self, slot: VerifyFloorSlot) -> bool {
        let already_used = match slot {
            VerifyFloorSlot::CleanBaseProbe => self.clean_base_probe_floor_used,
            VerifyFloorSlot::SoloP0Rescue => self.solo_p0_rescue_floor_used,
        };
        if already_used {
            return false;
        }
        let per_verify = Duration::from_secs(self.cfg.landing.effective_verify_timeout_secs());
        if !self.ensure_min_verify_remaining(per_verify) {
            return false;
        }
        match slot {
            VerifyFloorSlot::CleanBaseProbe => self.clean_base_probe_floor_used = true,
            VerifyFloorSlot::SoloP0Rescue => self.solo_p0_rescue_floor_used = true,
        }
        true
    }

    fn remaining_op_budget(&self, default: Duration) -> Option<Duration> {
        match self.active_verify_deadline() {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                (!rem.is_zero()).then(|| default.min(rem))
            }
            None => Some(default),
        }
    }

    fn verify_budget_exhausted_msg(&self) -> String {
        format!(
            "pre-submit verification phase exceeded {}s wall-clock budget",
            timeout_secs_label(self.verify_budget)
        )
    }

    fn should_preserve_baseline_red(&self) -> bool {
        self.prior_baseline_red.is_some()
            && !self.stack_verified
            && !self.baseline_confirmed_green
            && self.report.submitted.is_empty()
    }
}

/// Speculative Batch K+1 merge-train coordinator owned by Lane 1 (`submit_lock`).
///
/// While Lane 2 promotes Batch K, Lane 1:
/// 1. Prepares disjoint candidates concurrently.
/// 2. Speculatively stacks candidates onto latest `@HEAD` (at least `tip(Batch K)`) in an isolated
///    integration workspace, immediately peeling merge conflicts without halting the rest of the
///    batch.
/// 3. Runs `pre_submit_verify_cmds` concurrently across separate OS processes and isolates any
///    failing batch via binary search culprit peeling.
/// 4. Preempts for newly arrived higher-priority (`P0`) tasks before submit, checks `@HEAD` once
///    for incremental rebase (fast-forwarding or skipping re-verify when external diffs are
///    disjoint), and submits back-to-back via `SubmitRunner`.
pub struct MergeTrainCoordinator<'a> {
    train: &'a PromoteTrain,
    ops: Arc<dyn IntegrationWorkspaceOps>,
}

impl<'a> MergeTrainCoordinator<'a> {
    pub fn new(train: &'a PromoteTrain, ops: Arc<dyn IntegrationWorkspaceOps>) -> Self {
        Self { train, ops }
    }

    pub async fn run_submit_once(&self, cfg: &FlywheelConfig) -> Result<SubmitRunReport, String> {
        if self.train.is_binary_cutover_pending() {
            return Ok(SubmitRunReport::default());
        }
        // Recover leftover `active_prep` from a prior boot or an expired / dead-owner lease
        // (including when the host daemon PID is still alive after a wedged phase).
        if self.recover_stale_prep_if_needed(cfg).await? == PrepLeaseStatus::ActiveLeaseHeld {
            return Ok(SubmitRunReport::default());
        }

        let now_ms = self.store().now_ms();
        let mut mt_state = self.train.effective_merge_train_state()?;
        if mt_state.paused {
            return Ok(SubmitRunReport::default());
        }
        let kicked_since_err = mt_state.kick_requested_at_ms.is_some_and(|kick_ms| {
            mt_state
                .last_error_at_ms
                .is_none_or(|err_ms| kick_ms > err_ms)
        });
        if kicked_since_err && mt_state.backoff_until_ms.is_some() {
            mt_state.backoff_until_ms = None;
        }
        let in_backoff = mt_state
            .backoff_until_ms
            .is_some_and(|until| now_ms < until);
        if in_backoff && mt_state.baseline_red.is_none() {
            return Ok(SubmitRunReport::default());
        }

        let active_promote_snap = self.train.active_promote_snapshot();
        let (state, _) = self.train.load_state()?;
        let approved_tasks = self.train.load_approved_flywheel_tasks_pub(cfg)?;
        let pending_promote_max = approved_tasks
            .iter()
            .filter_map(task_submitted_cl_num)
            .max();
        // Known submitted revisions are strictly a lower bound, never a pin: external commits (or
        // a newer submitted batch awaiting promotion) may have advanced `@HEAD` past Lane 2's
        // active or last promoted revision.
        let min_base_rev = [
            active_promote_snap.as_ref().map(|ap| ap.target_rev),
            pending_promote_max,
            Some(state.last_promoted_rev),
        ]
        .into_iter()
        .flatten()
        .filter(|&rev| rev > 0)
        .max();

        let baseline_superseded = mt_state.baseline_red.as_ref().is_some_and(|diag| {
            matches!((diag.base_rev, min_base_rev), (Some(red), Some(floor)) if floor > red)
        });
        let prior_baseline_red = (!baseline_superseded)
            .then(|| mt_state.baseline_red.clone())
            .flatten();

        let ready_candidates = self.filter_ready_candidates(&approved_tasks, now_ms);
        if ready_candidates.is_empty() {
            return Ok(SubmitRunReport::default());
        }

        // Prevent retry-cooldown priority inversion: when a non-failing P0 candidate (e.g. a
        // baseline-repair change) is within its first short `TempFail` retry window, hold strictly
        // lower-priority batch starts briefly so the P0 enters first instead of being starved
        // behind a multi-minute P1/P2 batch (never holds past a second consecutive `TempFail`).
        if self.should_hold_for_imminent_p0(
            &approved_tasks,
            &ready_candidates,
            prior_baseline_red.as_ref(),
            now_ms,
            cfg,
        ) {
            return Ok(SubmitRunReport::default());
        }

    let (initial_candidates, baseline_recovery) = match prior_baseline_red.as_ref() {
            Some(diag) => {
                let capped: Vec<Node> = match cfg.landing.effective_max_batch_size() {
                    Some(limit) => {
                        let mut picked: Vec<Node> = ready_candidates
                            .iter()
                            .filter(|t| t.updated_at > diag.detected_at_ms)
                            .take(limit)
                            .cloned()
                            .collect();
                        for cand in &ready_candidates {
                            if picked.len() >= limit {
                                break;
                            }
                            if !picked.iter().any(|p| p.id == cand.id) {
                                picked.push(cand.clone());
                            }
                        }
                        picked
                    }
                    None => ready_candidates,
                };
                let has_fresh = capped.iter().any(|t| !diag.is_deferred(t));
                if !has_fresh && in_backoff {
                    return Ok(SubmitRunReport::default());
                }
                (capped, false)
            }
            None => {
                let capped = select_fast_path_or_batch(
                    ready_candidates,
                    cfg.landing.effective_max_batch_size(),
                    now_ms,
                    cfg,
                );
                (capped, false)
            }
        };
        let remaining_ready_after_pick = approved_tasks
            .iter()
            .filter(|t| {
                self.is_submit_eligible(t, now_ms)
                    && t.body
                        .get("submit_next_retry_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        <= now_ms
                    && !initial_candidates.iter().any(|picked| picked.id == t.id)
            })
            .count();

        let prep_start_ms = self.store().now_ms();
        let batch_id = self.train.alloc_next_batch_seq();
        let candidate_task_ids: Vec<String> =
            initial_candidates.iter().map(|t| t.id.clone()).collect();
        let mut bctx = BatchRunCtx::new(
            batch_id,
            min_base_rev,
            prep_start_ms,
            active_promote_snap,
            prior_baseline_red,
            baseline_recovery,
            cfg,
        );

        if let Err(err) = self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: min_base_rev,
            phase: bctx.phase.to_string(),
            candidate_task_ids: candidate_task_ids.clone(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        })) {
            self.record_failure(
                batch_id,
                bctx.phase,
                &candidate_task_ids,
                BatchFailure::Error(&err),
                cfg,
            );
            return Err(err);
        }

        let result = self.run_pipeline_inner(&mut bctx, initial_candidates).await;

        match result {
            Ok(()) => {
                if let Some(ref diag) = bctx.report.baseline_red {
                    self.record_failure(
                        batch_id,
                        bctx.phase,
                        &candidate_task_ids,
                        BatchFailure::BaselineRed(diag),
                        cfg,
                    );
                    return Ok(bctx.report);
                }
                let preserve_red = bctx.should_preserve_baseline_red();
                if let Some(ref iso_err) = bctx.isolated_commit_err {
                    // Isolated candidates already carry per-candidate bounded cooldown, so
                    // clear `active_prep` and persist the diagnostic error without setting a
                    // global `backoff_until_ms` that would block newly arriving healthy P0 tasks
                    // (while keeping any active `baseline_red` deferral intact if unhealed).
                    if preserve_red {
                        self.finish_preserving_baseline_red();
                    } else {
                        self.finish_with_isolated_warning(iso_err, bctx.phase);
                    }
                    let made_progress = !bctx.report.submitted.is_empty()
                        || !bctx.report.conflicts.is_empty()
                        || !bctx.report.tempfails.is_empty();
                    if !made_progress {
                        return Err(iso_err.clone());
                    }
                    return Ok(bctx.report);
                }
                if preserve_red {
                    self.finish_preserving_baseline_red();
                } else {
                    self.finish_clean(bctx.workspace_prepared);
                }
                if remaining_ready_after_pick > 0 && !bctx.report.submitted.is_empty() {
                    self.train.wake_submit_lane();
                }
                Ok(bctx.report)
            }
            Err(PipelineError::TempFail(err)) => {
                self.record_tempfail_deferral(&mut bctx, &candidate_task_ids, &err);
                Ok(bctx.report)
            }
            Err(PipelineError::Fatal(err)) => {
                self.record_failure(
                    batch_id,
                    bctx.phase,
                    &candidate_task_ids,
                    BatchFailure::Error(&err),
                    cfg,
                );
                Err(err)
            }
        }
    }

    fn store(&self) -> &dyn StoreBackend {
        self.train.store_ref()
    }

    async fn recover_stale_prep_if_needed(
        &self,
        cfg: &FlywheelConfig,
    ) -> Result<PrepLeaseStatus, String> {
        let boot_recovered = self.train.is_boot_recovered();
        let (mut state, ver) = self.train.load_merge_train_state()?;
        if !boot_recovered {
            // Seed the shared batch counter before awaiting workspace reset so a concurrent
            // Lane 2 promotion never allocates `batch_id = 1` or reuses a prior batch ID.
            self.train.sync_batch_seq_from_store();
            let boot_floor = state
                .next_batch_seq
                .max(state.active_prep.as_ref().map_or(0, |p| p.batch_id))
                .max(self.train.current_batch_seq());
            self.train.sync_batch_seq_floor(boot_floor);
            if let Some(stale) = state.active_prep.take() {
                let budget = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
                let _ = self.call_reset_and_prepare(None, cfg, budget).await;
                state.next_batch_seq = boot_floor.max(self.train.current_batch_seq());
                state.updated_at_ms = self.store().now_ms();
                let _ = self.train.save_merge_train_state(&state, ver);
                let _ = self.train.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("batch:{}", stale.batch_id),
                    json!({
                        "action": ACTION_BOOT_RESET_STALE_PREP,
                        "batch_id": stale.batch_id,
                        "stale_phase": stale.phase,
                        "candidate_task_ids": stale.candidate_task_ids,
                    }),
                );
            }
            self.train.mark_boot_recovered(boot_floor);
            return Ok(PrepLeaseStatus::Ready);
        }

        let Some(active) = state.active_prep.as_ref() else {
            return Ok(PrepLeaseStatus::Ready);
        };
        let now_ms = self.store().now_ms();
        let eval = eval_active_prep_lease(active, state.updated_at_ms, now_ms, cfg);
        let Some(reason) = eval.stale_reason() else {
            return Ok(PrepLeaseStatus::ActiveLeaseHeld);
        };

        let stale = state.active_prep.take().expect("active_prep checked Some");
        let budget = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
        let _ = self.call_reset_and_prepare(None, cfg, budget).await;
        let recovered_at_ms = self.store().now_ms();
        let floor_seq = state
            .next_batch_seq
            .max(stale.batch_id)
            .max(self.train.current_batch_seq());
        state.next_batch_seq = floor_seq;
        state.updated_at_ms = recovered_at_ms;
        self.train.save_merge_train_state(&state, ver)?;
        self.train.sync_batch_seq_floor(floor_seq);
        let _ = self.train.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("batch:{}", stale.batch_id),
            json!({
                "action": ACTION_STALE_PREP_RECOVERED,
                "reason": reason,
                "batch_id": stale.batch_id,
                "stale_phase": stale.phase,
                "stale_pid": stale.pid,
                "age_ms": eval.age_ms,
                "idle_ms": eval.idle_ms,
                "lease_ms": eval.lease_ms,
                "idle_lease_ms": eval.idle_lease_ms,
                "candidate_task_ids": stale.candidate_task_ids,
            }),
        );
        Ok(PrepLeaseStatus::Ready)
    }

    async fn call_reset_and_prepare(
        &self,
        base_rev: Option<u64>,
        cfg: &FlywheelConfig,
        budget: Duration,
    ) -> Result<IntegrationPrepReceipt, PromoteCmdError> {
        match run_with_op_deadline(budget, self.ops.reset_and_prepare_checked(base_rev, cfg)).await
        {
            Ok(res) => res,
            Err(()) => Err(PromoteCmdError::TempFail(format!(
                "integration_prepare timed out after {}s",
                timeout_secs_label(budget)
            ))),
        }
    }

    async fn call_try_stack(
        &self,
        bctx: &BatchRunCtx<'_>,
        task: &Node,
        prep: &IntegrationPrepReceipt,
    ) -> Result<StackAttempt, PipelineError> {
        let default = Duration::from_secs(bctx.cfg.landing.submit_timeout_secs.max(1));
        let Some(budget) = bctx.remaining_op_budget(default) else {
            return Ok(StackAttempt {
                outcome: StackCandidateOutcome::TempFail {
                    error: bctx.verify_budget_exhausted_msg(),
                },
                workspace_dirty: false,
            });
        };
        let (res, meta) = shell::capture_stack_call_meta(run_with_op_deadline(
            budget,
            self.ops.try_stack_candidate(task, prep, bctx.cfg),
        ))
        .await;
        {
            let mut map = bctx
                .exact_stack_files
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match &res {
                Ok(Ok(StackCandidateOutcome::Merged { changed_files, .. }))
                    if meta.exact_files && !changed_files.is_empty() =>
                {
                    map.insert(task.id.clone(), changed_files.clone());
                }
                _ => {
                    map.remove(&task.id);
                }
            }
        }
        match res {
            Ok(Ok(outcome)) => {
                let workspace_dirty = is_stack_outcome_dirty(&outcome, meta.rollback);
                Ok(StackAttempt {
                    outcome,
                    workspace_dirty,
                })
            }
            Ok(Err(err)) => Err(PipelineError::Fatal(err)),
            Err(()) => Ok(StackAttempt {
                outcome: StackCandidateOutcome::TempFail {
                    error: format!(
                        "integration_stack timed out after {}s",
                        timeout_secs_label(budget)
                    ),
                },
                workspace_dirty: true,
            }),
        }
    }

    async fn call_verify_stack(
        &self,
        bctx: &BatchRunCtx<'_>,
        prep: &IntegrationPrepReceipt,
        stacked: &[&Node],
        scope: &PreSubmitCheckScope,
        touched_files: &[String],
        filter: VerifyCheckFilter<'_>,
    ) -> Result<VerifyStackOutcome, PipelineError> {
        let default = Duration::from_secs(bctx.cfg.landing.effective_verify_timeout_secs());
        let Some(budget) = bctx.remaining_op_budget(default) else {
            return Ok(VerifyStackOutcome::TempFail {
                error: bctx.verify_budget_exhausted_msg(),
                timed_out: true,
            });
        };
        let overrides = {
            let exact_files = bctx
                .exact_stack_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            resolve_protected_root_overrides(
                self.store(),
                stacked,
                &exact_files,
                touched_files,
                &bctx.cfg.scope_repos,
            )
        };
        let fut = shell::with_protected_root_overrides(overrides, async {
            match filter {
                VerifyCheckFilter::All => {
                    self.ops
                        .verify_merged_stack(prep, stacked, scope, touched_files, bctx.cfg)
                        .await
                }
                VerifyCheckFilter::Only(check) => {
                    self.ops
                        .verify_stack_check(prep, stacked, scope, touched_files, check, bctx.cfg)
                        .await
                }
                VerifyCheckFilter::Except(skip_check) => {
                    self.ops
                        .verify_merged_stack_except(
                            prep,
                            stacked,
                            scope,
                            touched_files,
                            skip_check,
                            bctx.cfg,
                        )
                        .await
                }
            }
        });
        match run_with_op_deadline(budget, fut).await {
            Ok(res) => res.map_err(PipelineError::Fatal),
            Err(()) => {
                let target = filter.timeout_target();
                Ok(VerifyStackOutcome::TempFail {
                    error: format!("{target} timed out after {}s", timeout_secs_label(budget)),
                    timed_out: true,
                })
            }
        }
    }

    async fn call_check_head_and_rebase(
        &self,
        base_rev: Option<u64>,
        stacked: &[&Node],
        touched_files: &[String],
        prep: &IntegrationPrepReceipt,
        cfg: &FlywheelConfig,
    ) -> Result<HeadRebaseOutcome, PipelineError> {
        let budget = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
        match run_with_op_deadline(
            budget,
            self.ops
                .check_head_and_rebase(base_rev, stacked, touched_files, prep, cfg),
        )
        .await
        {
            Ok(res) => res.map_err(PipelineError::Fatal),
            Err(()) => Ok(HeadRebaseOutcome::TempFail {
                error: format!(
                    "integration_rebase timed out after {}s",
                    timeout_secs_label(budget)
                ),
            }),
        }
    }

    fn update_merge_train_state(
        &self,
        mutate: impl FnOnce(&mut MergeTrainState, i64),
    ) -> Result<(), String> {
        let (mut state, ver) = self.train.load_merge_train_state()?;
        let now_ms = self.store().now_ms();
        mutate(&mut state, now_ms);
        state.next_batch_seq = self.train.current_batch_seq();
        state.updated_at_ms = now_ms;
        self.train.save_merge_train_state(&state, ver)?;
        Ok(())
    }

    fn set_active_prep(&self, prep: Option<ActivePrepState>) -> Result<(), String> {
        self.update_merge_train_state(|state, _| state.active_prep = prep)
    }

    fn finish_clean(&self, clear_error: bool) {
        let _ = self.update_merge_train_state(|state, _| {
            state.active_prep = None;
            if clear_error {
                state.clear_error();
            }
        });
    }

    fn finish_preserving_baseline_red(&self) {
        let _ = self.update_merge_train_state(|state, _| {
            state.active_prep = None;
        });
    }

    fn finish_with_isolated_warning(&self, error: &str, phase: &str) {
        let _ = self.update_merge_train_state(|state, now_ms| {
            state.active_prep = None;
            state.last_error = Some(truncate_cached_failure_error(error));
            state.last_error_phase = Some(phase.to_string());
            state.last_error_at_ms = Some(now_ms);
            state.consecutive_errors = 0;
            state.backoff_until_ms = None;
            state.baseline_red = None;
        });
    }

    fn record_tempfail_deferral(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        fallback_candidates: &[String],
        err: &str,
    ) {
        let now_ms = self.store().now_ms();
        let bounded = truncate_cached_failure_error(
            trim_non_empty(err).unwrap_or("transient merge-train deferral"),
        );
        let preserve_red = bctx.should_preserve_baseline_red();
        let (mut state, ver) = match self.train.load_merge_train_state() {
            Ok((s, v)) => (s, Some(v)),
            Err(load_err) => {
                eprintln!(
                    "[flywheel.merge_train] failed loading state to record deferral: {load_err}"
                );
                (MergeTrainState::default(), None)
            }
        };
        let candidate_task_ids = state
            .active_prep
            .take()
            .map(|p| p.candidate_task_ids)
            .unwrap_or_else(|| fallback_candidates.to_vec());
        for id in &candidate_task_ids {
            let already_accounted = bctx.report.submitted.iter().any(|(s, _)| s == id)
                || bctx.report.conflicts.iter().any(|s| s == id)
                || bctx.report.tempfails.iter().any(|s| s == id)
                || bctx.report.failed.iter().any(|s| s == id)
                || bctx.report.deferred.iter().any(|s| s == id);
            if !already_accounted {
                bctx.report.deferred.push(id.clone());
            }
        }
        // Transient `EX_TEMPFAIL` (e.g. commit-index/replica lag) and moving-`base_rev` deferrals
        // never increment `consecutive_errors` or stall behind the 5m hard-error backoff cap.
        let delay_ms = compute_tempfail_defer_backoff_ms(bctx.cfg.landing.retry_backoff_ms);
        let backoff_until = (delay_ms > 0).then(|| now_ms.saturating_add(delay_ms));
        state.last_error = Some(bounded.clone());
        state.last_error_phase = Some(bctx.phase.to_string());
        state.last_error_at_ms = Some(now_ms);
        state.backoff_until_ms = if preserve_red {
            state
                .backoff_until_ms
                .into_iter()
                .chain(backoff_until)
                .max()
        } else {
            backoff_until
        };
        if let Some(ref diag) = bctx.report.baseline_red {
            state.baseline_red = Some(diag.clone());
        } else if !preserve_red {
            state.baseline_red = None;
        }
        state.next_batch_seq = self.train.current_batch_seq();
        state.updated_at_ms = now_ms;
        let consecutive = state.consecutive_errors;
        if let Some(ver) = ver {
            if let Err(save_err) = self.train.save_merge_train_state(&state, ver) {
                eprintln!("[flywheel.merge_train] failed saving deferral state: {save_err}");
            }
        }
        let _ = self.emit_batch_event(
            EVENT_TRACE_PROMOTE_TRAIN,
            bctx.batch_id,
            json!({
                "action": ACTION_MERGE_TRAIN_DEFERRED,
                "reason": REASON_TEMPFAIL,
                "batch_id": bctx.batch_id,
                "phase": bctx.phase,
                "error": bounded,
                "deferred_at_ms": now_ms,
                "consecutive_errors": consecutive,
                "backoff_ms": delay_ms,
                "backoff_until_ms": state.backoff_until_ms,
                "candidate_task_ids": candidate_task_ids,
            }),
        );
    }

    fn record_failure(
        &self,
        batch_id: u64,
        phase: &str,
        fallback_candidates: &[String],
        failure: BatchFailure<'_>,
        cfg: &FlywheelConfig,
    ) {
        let (now_ms, raw_error) = match failure {
            BatchFailure::Error(err) => (
                self.store().now_ms(),
                std::borrow::Cow::Borrowed(
                    trim_non_empty(err).unwrap_or("unknown merge-train error"),
                ),
            ),
            BatchFailure::BaselineRed(diag) => {
                (diag.detected_at_ms, std::borrow::Cow::Owned(diag.summary()))
            }
        };
        let bounded = truncate_cached_failure_error(&raw_error);
        let (mut state, ver) = match self.train.load_merge_train_state() {
            Ok((s, v)) => (s, Some(v)),
            Err(load_err) => {
                eprintln!("[flywheel.merge_train] failed loading state to record error: {load_err}");
                (MergeTrainState::default(), None)
            }
        };
        let active_candidates = state.active_prep.take().map(|p| p.candidate_task_ids);
        let (action, candidate_task_ids, baseline_red) = match failure {
            BatchFailure::Error(_) => (
                ACTION_MERGE_TRAIN_FAILED,
                active_candidates.unwrap_or_else(|| fallback_candidates.to_vec()),
                None,
            ),
            BatchFailure::BaselineRed(diag) => (
                ACTION_MERGE_TRAIN_BASELINE_RED,
                diag.deferred_task_ids.clone(),
                Some(diag),
            ),
        };
        let consecutive = state.consecutive_errors.saturating_add(1);
        let delay_ms = compute_merge_train_backoff_ms(cfg.landing.retry_backoff_ms, consecutive);
        let backoff_until = (delay_ms > 0).then(|| now_ms.saturating_add(delay_ms));
        state.last_error = Some(bounded.clone());
        state.last_error_phase = Some(phase.to_string());
        state.last_error_at_ms = Some(now_ms);
        state.consecutive_errors = consecutive;
        state.backoff_until_ms = backoff_until;
        state.baseline_red = baseline_red.cloned();
        state.next_batch_seq = self.train.current_batch_seq();
        state.updated_at_ms = now_ms;
        if let Some(ver) = ver {
            if let Err(save_err) = self.train.save_merge_train_state(&state, ver) {
                eprintln!("[flywheel.merge_train] failed saving error state: {save_err}");
            }
        }
        let mut payload = json!({
            "action": action,
            "batch_id": batch_id,
            "phase": phase,
            "error": bounded,
            "failed_at_ms": now_ms,
            "consecutive_errors": consecutive,
            "backoff_ms": delay_ms,
            "backoff_until_ms": backoff_until,
            "candidate_task_ids": candidate_task_ids,
        });
        if let (Some(diag), Some(obj)) = (baseline_red, payload.as_object_mut()) {
            obj.insert("reason".into(), json!(REASON_BASELINE_RED));
            obj.insert("base_rev".into(), json!(diag.base_rev));
            obj.insert("failing_check".into(), json!(diag.failing_check));
            obj.insert("deferred_task_ids".into(), json!(diag.deferred_task_ids));
        }
        let _ = self.emit_batch_event(EVENT_TRACE_PROMOTE_TRAIN, batch_id, payload);
    }

    fn isolate_candidate_commit(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        task_id: &str,
        stage: &str,
        res: Result<(), String>,
    ) {
        if let Err(err) = res {
            let now_ms = self.store().now_ms();
            self.train.record_candidate_cooldown(task_id, now_ms, bctx.cfg);
            if !bctx.report.failed.iter().any(|id| id == task_id) {
                bctx.report.failed.push(task_id.to_string());
            }
            let bounded = truncate_cached_failure_error(&err);
            let _ = self.train.emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                task_id,
                json!({
                    "action": "candidate_commit_isolated",
                    "batch_id": bctx.batch_id,
                    "task_id": task_id,
                    "stage": stage,
                    "error": bounded,
                }),
            );
            if bctx.isolated_commit_err.is_none() {
                bctx.isolated_commit_err = Some(format!(
                    "candidate '{task_id}' {stage} commit failed: {bounded}"
                ));
            }
        } else {
            self.train.clear_candidate_cooldown(task_id);
        }
    }

    fn peel_isolated(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        task: &Node,
        conflict_files: &[String],
        error: &str,
        stage: &str,
    ) {
        let res = self.peel_candidate(
            bctx.batch_id,
            task,
            conflict_files,
            error,
            &mut bctx.report,
            &mut bctx.peeled_conflicts,
        );
        self.isolate_candidate_commit(bctx, &task.id, stage, res);
    }

    fn apply_outcome_isolated(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        task: &Node,
        outcome: SubmitOutcome,
        stage: &str,
    ) {
        let res = self
            .train
            .apply_submit_outcome(task, outcome, bctx.cfg, &mut bctx.report);
        self.isolate_candidate_commit(bctx, &task.id, stage, res);
    }

    fn is_submit_eligible(&self, t: &Node, now_ms: i64) -> bool {
        task_status(t).as_deref() == Some("approved")
            && !task_has_submitted_field(t)
            && !crate::landing_gate::is_exempt_from_landing_gate(&t.tags, &t.body)
            && task_pending_cl_str(t).is_some()
            && !self.train.is_candidate_cooled_down(&t.id, now_ms)
            && !crate::ui_lane::is_ui_express_submit_candidate(&self.train.current_config(), t)
    }

    fn filter_ready_candidates(&self, approved: &[Node], now_ms: i64) -> Vec<Node> {
        approved
            .iter()
            .filter(|t| {
                if !self.is_submit_eligible(t, now_ms) {
                    return false;
                }
                let next_retry = t
                    .body
                    .get("submit_next_retry_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                next_retry <= now_ms
            })
            .cloned()
            .collect()
    }

    fn load_ready_candidates(
        &self,
        cfg: &FlywheelConfig,
        now_ms: i64,
    ) -> Result<Vec<Node>, String> {
        let tasks = self.train.load_approved_flywheel_tasks_pub(cfg)?;
        let ready = self.filter_ready_candidates(&tasks, now_ms);
        Ok(select_scope_disjoint_batch(
            ready,
            cfg.landing.effective_max_batch_size(),
        ))
    }

    fn should_hold_for_imminent_p0(
        &self,
        approved: &[Node],
        ready: &[Node],
        prior_baseline_red: Option<&BaselineRedDiagnostic>,
        now_ms: i64,
        cfg: &FlywheelConfig,
    ) -> bool {
        let min_ready_prio = ready.iter().map(task_priority).min().unwrap_or(2);
        if min_ready_prio <= 0 {
            return false;
        }
        let hold_cap_ms =
            i64::try_from(cfg.landing.retry_backoff_ms.min(MAX_URGENT_RETRY_HOLD_MS)).unwrap_or(0);
        if hold_cap_ms <= 0 {
            return false;
        }
        approved.iter().any(|t| {
            if task_priority(t) > 0 || !self.is_submit_eligible(t, now_ms) {
                return false;
            }
            if prior_baseline_red.is_some_and(|diag| diag.is_deferred(t)) {
                return false;
            }
            let consecutive_fatal = t
                .body
                .get("submit_consecutive_failures")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if consecutive_fatal > 0 || self.train.tempfail_streak(&t.id) > 1 {
                return false;
            }
            let next_retry = t
                .body
                .get("submit_next_retry_at_ms")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let remaining = next_retry.saturating_sub(now_ms);
            remaining > 0 && remaining <= hold_cap_ms
        })
    }

    async fn run_pipeline_inner(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        initial_candidates: Vec<Node>,
    ) -> Result<(), PipelineError> {
        let batch_id = bctx.batch_id;
        let prep_start_ms = bctx.prep_start_ms;
        let cfg = bctx.cfg;

        // 1. Disjoint parallel candidate pre-checks (`pre_submit_guard_cmd`).
        let ready_after_prep = self
            .prepare_candidates_disjoint(bctx, initial_candidates)
            .await?;
        if ready_after_prep.is_empty() {
            return Ok(());
        }

        // 2. Speculatively stack candidates onto latest `@HEAD` (at least `min_base_rev`) in the
        //    integration workspace, refreshing `active_prep.base_rev` immediately once resolved
        //    and peeling conflicts without halting healthy siblings.
        let min_base_rev = bctx.min_base_rev;
        let (mut prep_receipt, mut stacked) = self
            .assemble_speculative_stack(
                bctx,
                PrepareBase::Head {
                    min_rev: min_base_rev,
                },
                ready_after_prep,
                true,
            )
            .await?;
        bctx.workspace_prepared = true;
        if stacked.is_empty() {
            return Ok(());
        }

        self.refresh_active_promote(&mut bctx.active_promote);
        let prep_ms = (self.store().now_ms() - prep_start_ms).max(0) as u64;
        self.emit_batch_event(
            EVENT_BATCH_ASSEMBLED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "base_rev": prep_receipt.base_rev,
                "candidates": stacked.len(),
                "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                "peeled_conflicts": bctx.peeled_conflicts,
                "prep_ms": prep_ms,
                "overlap_ms": compute_overlap_ms(
                    prep_start_ms,
                    bctx.active_promote.as_ref(),
                    self.train.active_promote_snapshot().is_some(),
                    self.train.last_promote_ended_at_ms(),
                    self.store().now_ms(),
                ),
            }),
        )?;

        // 3. Fast-path disjoint direct submit evaluation OR combined parallel pre-submit
        //    verification + binary search culprit peeling.
        bctx.phase = PHASE_VERIFYING;
        bctx.arm_verify_deadline();
        let verify_start_ms = self.store().now_ms();
        let _ = self.update_merge_train_state(|state, _| {
            state.active_prep = Some(ActivePrepState {
                batch_id,
                base_rev: prep_receipt.base_rev,
                phase: bctx.phase.to_string(),
                candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
                pid: std::process::id(),
                started_at_ms: prep_start_ms,
            });
            // Clear prior pre-assembly errors immediately once a batch assembles cleanly, while
            // keeping later-phase error counts intact until the full batch finishes cleanly.
            if state.baseline_red.is_none()
                && state.last_error_phase.as_deref() == Some(PHASE_ASSEMBLING)
            {
                state.clear_error();
            }
        });
        let mut fast_path_used = false;
        let fast_path_eval = self
            .evaluate_fast_path(bctx, &prep_receipt, &stacked)
            .await;
        match fast_path_eval {
            FastPathEval::Eligible { min_base_rev, head_rev } => {
                fast_path_used = true;
                bctx.stack_verified = true;
                let _ = min_base_rev;
                let _ = head_rev;
            }
            FastPathEval::Fallback { reason, has_receipt } => {
                if has_receipt {
                    let _ = self.emit_batch_event(
                        EVENT_BATCH_FAST_PATH_FALLBACK,
                        batch_id,
                        json!({
                            "batch_id": batch_id,
                            "base_rev": prep_receipt.base_rev,
                            "reason": reason,
                            "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                        }),
                    );
                }
                self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                    .await?;
            }
        }
        if stacked.is_empty() {
            return Ok(());
        }

        // 4. Higher-priority preemption check: if a new P0 (or strictly higher-priority) task
        //    became approved while Batch K+1 was assembling/verifying, prepend it and re-verify
        //    so it lands ahead of lower-priority work.
        if let Some((new_prep, new_stacked)) = self
            .maybe_preempt_for_higher_priority(bctx, prep_receipt.base_rev, &stacked)
            .await?
        {
            prep_receipt = new_prep;
            stacked = new_stacked;
            if stacked.is_empty() {
                return Ok(());
            }
            fast_path_used = false;
            match self
                .evaluate_fast_path(bctx, &prep_receipt, &stacked)
                .await
            {
                FastPathEval::Eligible { .. } => {
                    fast_path_used = true;
                    bctx.stack_verified = true;
                }
                FastPathEval::Fallback { .. } => {
                    self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                        .await?;
                }
            }
            if stacked.is_empty() {
                return Ok(());
            }
        }

        // 5. Instant `@HEAD` check & incremental rebase.
        bctx.phase = PHASE_REBASING;
        let _ = self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: prep_receipt.base_rev,
            phase: bctx.phase.to_string(),
            candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        }));
        let mut head_rebased = false;
        let touched_before_rebase = collect_touched_files(&stacked);
        let stacked_refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
        let mut rebase_outcome = self
            .call_check_head_and_rebase(
                prep_receipt.base_rev,
                &stacked_refs,
                &touched_before_rebase,
                &prep_receipt,
                cfg,
            )
            .await?;
        drop(stacked_refs);
        if let HeadRebaseOutcome::Conflict {
            head_rev,
            ref conflicting_task_ids,
            ref error,
            ..
        } = rebase_outcome
        {
            if is_retryable_transient_error(error) {
                if is_stale_base_error(error) {
                    let min_rev = Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                    for id in conflicting_task_ids {
                        bctx.retried_stack_tasks.insert(id.clone());
                    }
                    let nodes: Vec<Node> = stacked.iter().map(|s| s.task.clone()).collect();
                    let rebuilt = self
                        .assemble_speculative_stack(
                            bctx,
                            PrepareBase::Head { min_rev },
                            nodes,
                            false,
                        )
                        .await?;
                    prep_receipt = rebuilt.0;
                    stacked = rebuilt.1;
                    head_rebased = true;
                    if stacked.is_empty() {
                        return Ok(());
                    }
                    bctx.phase = PHASE_VERIFYING;
                    self.refresh_verifying_prep(bctx, prep_receipt.base_rev, &stacked);
                    self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                        .await?;
                    if stacked.is_empty() {
                        return Ok(());
                    }
                    bctx.phase = PHASE_REBASING;
                    let _ = self.set_active_prep(Some(ActivePrepState {
                        batch_id,
                        base_rev: prep_receipt.base_rev,
                        phase: bctx.phase.to_string(),
                        candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
                        pid: std::process::id(),
                        started_at_ms: prep_start_ms,
                    }));
                }
                let retry_touched = collect_touched_files(&stacked);
                let retry_refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
                rebase_outcome = self
                    .call_check_head_and_rebase(
                        prep_receipt.base_rev,
                        &retry_refs,
                        &retry_touched,
                        &prep_receipt,
                        cfg,
                    )
                    .await?;
                if let HeadRebaseOutcome::Conflict { ref mut error, .. } = rebase_outcome {
                    *error = annotate_transient_retry_exhausted(std::mem::take(error));
                }
            }
        }
        let pre_rebase_base_rev = prep_receipt.base_rev;
        match rebase_outcome {
            HeadRebaseOutcome::FastForward { head_rev } => {
                if head_rev > 0 && prep_receipt.base_rev.is_none_or(|b| head_rev > b) {
                    prep_receipt.base_rev = Some(head_rev);
                }
            }
            HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev,
                external_files,
            } => {
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
                if fast_path_used {
                    let head_advanced = pre_rebase_base_rev.is_some_and(|b| head_rev > b);
                    let boundary_hit = external_files
                        .iter()
                        .any(|p| is_fast_path_shared_boundary_path(p, &cfg.scope_repos));
                    let missing_ext_list = head_advanced && external_files.is_empty();
                    let (same_crate_hit, shared_ui_budget_hit) =
                        if !boundary_hit && !missing_ext_list && !external_files.is_empty() {
                            let stacked_rels: Vec<String> = collect_touched_files(&stacked)
                                .iter()
                                .map(|p| normalize_fast_path_rel(p, &cfg.scope_repos))
                                .collect();
                            let stacked_crates: BTreeSet<&str> = stacked_rels
                                .iter()
                                .map(|rel| {
                                    fast_path_crate_bucket(rel, &cfg.promotion.plugin_roots)
                                })
                                .collect();
                            let stacked_has_plugin_ui = stacked_rels.iter().any(|rel| {
                                is_fast_path_plugin_ui_path(rel, &cfg.promotion.plugin_roots)
                            });
                            let norm_rebase_ext: Vec<String> = external_files
                                .iter()
                                .filter_map(|p| trim_non_empty(p))
                                .map(|p| normalize_fast_path_rel(p, &cfg.scope_repos))
                                .collect();
                            let same_crate = norm_rebase_ext.iter().any(|rel| {
                                stacked_crates.contains(fast_path_crate_bucket(
                                    rel,
                                    &cfg.promotion.plugin_roots,
                                ))
                            });
                            let shared_ui = !same_crate
                                && stacked_has_plugin_ui
                                && norm_rebase_ext.iter().any(|rel| {
                                    is_fast_path_plugin_ui_path(rel, &cfg.promotion.plugin_roots)
                                });
                            (same_crate, shared_ui)
                        } else {
                            (false, false)
                        };
                    if boundary_hit || missing_ext_list || same_crate_hit || shared_ui_budget_hit {
                        fast_path_used = false;
                        let reason = if boundary_hit {
                            "rebase_head_shared_boundary"
                        } else if missing_ext_list {
                            "rebase_missing_external_files"
                        } else if same_crate_hit {
                            "rebase_head_same_crate"
                        } else {
                            "rebase_head_shared_ui_budget"
                        };
                        let _ = self.emit_batch_event(
                            EVENT_BATCH_FAST_PATH_FALLBACK,
                            batch_id,
                            json!({
                                "batch_id": batch_id,
                                "base_rev": prep_receipt.base_rev,
                                "reason": reason,
                                "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                            }),
                        );
                        bctx.phase = PHASE_VERIFYING;
                        self.refresh_verifying_prep(bctx, prep_receipt.base_rev, &stacked);
                        self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                            .await?;
                    }
                }
            }
            HeadRebaseOutcome::RebasedNeedsReverify { head_rev, .. } => {
                fast_path_used = false;
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
                bctx.phase = PHASE_VERIFYING;
                self.refresh_verifying_prep(bctx, prep_receipt.base_rev, &stacked);
                self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                    .await?;
            }
            HeadRebaseOutcome::Conflict {
                head_rev,
                conflicting_task_ids,
                conflict_files,
                error,
            } => {
                fast_path_used = false;
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
                if !conflicting_task_ids.is_empty() {
                    let peel_ids: BTreeSet<String> = conflicting_task_ids.into_iter().collect();
                    let mut kept = Vec::with_capacity(stacked.len());
                    let reason = format!("@HEAD rebase conflict: {error}");
                    for item in stacked {
                        if peel_ids.contains(&item.task.id) {
                            self.peel_isolated(
                                bctx,
                                &item.task,
                                &conflict_files,
                                &reason,
                                "rebase_peel",
                            );
                        } else {
                            kept.push(item);
                        }
                    }
                    stacked = kept;
                }
                if !stacked.is_empty() {
                    let rebuilt = self
                        .rebuild_stack(bctx, prep_receipt.base_rev, &stacked)
                        .await?;
                    prep_receipt = rebuilt.0;
                    stacked = rebuilt.1;
                    if !stacked.is_empty() {
                        bctx.phase = PHASE_VERIFYING;
                        self.refresh_verifying_prep(bctx, prep_receipt.base_rev, &stacked);
                        self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                            .await?;
                    }
                }
            }
            HeadRebaseOutcome::TempFail { error } => {
                self.defer_stacked_tempfail(bctx, &mut stacked, &error, "rebase_tempfail");
                return Ok(());
            }
        }
        if stacked.is_empty() {
            return Ok(());
        }

        self.refresh_active_promote(&mut bctx.active_promote);
        let verify_ms = (self.store().now_ms() - verify_start_ms).max(0) as u64;
        if fast_path_used {
            self.emit_batch_event(
                EVENT_BATCH_FAST_PATH_SUBMITTED,
                batch_id,
                json!({
                    "batch_id": batch_id,
                    "base_rev": prep_receipt.base_rev,
                    "candidates": stacked.len(),
                    "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                    "head_rebased": head_rebased,
                }),
            )?;
        }
        self.emit_batch_event(
            EVENT_BATCH_VERIFIED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "base_rev": prep_receipt.base_rev,
                "candidates": stacked.len(),
                "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                "peeled_conflicts": bctx.peeled_conflicts,
                "prep_ms": prep_ms,
                "verify_ms": verify_ms,
                "head_rebased": head_rebased,
                "fast_path": fast_path_used,
                "overlap_ms": compute_overlap_ms(
                    prep_start_ms,
                    bctx.active_promote.as_ref(),
                    self.train.active_promote_snapshot().is_some(),
                    self.train.last_promote_ended_at_ms(),
                    self.store().now_ms(),
                ),
            }),
        )?;

        // 6. Safe pre-submit pause checkpoint: if an operator paused the submit lane while this
        //    batch was assembling/verifying, halt cleanly before launching any submit command.
        if self.train.is_submit_paused().unwrap_or(true) {
            return Ok(());
        }

        // 7. Submit green batch back-to-back via `SubmitRunner` (concurrent across disjoint scopes,
        //    serializing overlapping scopes in stack order).
        bctx.phase = PHASE_SUBMITTING;
        let _ = self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: prep_receipt.base_rev,
            phase: bctx.phase.to_string(),
            candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        }));
        let submit_start_ms = self.store().now_ms();
        let submitted_cls = self.submit_green_batch(bctx, stacked).await?;

        self.refresh_active_promote(&mut bctx.active_promote);
        let submit_ms = (self.store().now_ms() - submit_start_ms).max(0) as u64;
        let overlap_ms = compute_overlap_ms(
            prep_start_ms,
            bctx.active_promote.as_ref(),
            self.train.active_promote_snapshot().is_some(),
            self.train.last_promote_ended_at_ms(),
            self.store().now_ms(),
        );
        let max_cl = submitted_cls.iter().copied().max();
        if !submitted_cls.is_empty() {
            self.emit_batch_event(
                EVENT_BATCH_SUBMITTED,
                batch_id,
                json!({
                    "batch_id": batch_id,
                    "candidates": submitted_cls.len(),
                    "submitted_cls": submitted_cls,
                    "rev": max_cl,
                    "peeled_conflicts": bctx.peeled_conflicts,
                    "prep_ms": prep_ms,
                    "verify_ms": verify_ms,
                    "submit_ms": submit_ms,
                    "overlap_ms": overlap_ms,
                }),
            )?;
            self.train.wake_promote_lane();
        }

        Ok(())
    }

    fn refresh_active_promote(&self, snap: &mut Option<ActivePromoteBatch>) {
        if snap.is_none() {
            *snap = self.train.active_promote_snapshot();
        }
    }

    async fn prepare_candidates_disjoint(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        candidates: Vec<Node>,
    ) -> Result<Vec<Node>, String> {
        let cfg = bctx.cfg;
        let max_conc = cfg.landing.max_concurrent_submits.clamp(1, 32) as usize;
        let sem = Arc::new(Semaphore::new(max_conc));
        let mut active_scopes: Vec<(String, Vec<String>)> = Vec::new();
        let mut remaining = candidates;
        let mut ready_by_id: BTreeMap<String, Node> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for n in &remaining {
            order.push(n.id.clone());
        }
        let mut join_set: JoinSet<(Node, Result<CandidatePrepOutcome, String>)> = JoinSet::new();
        let mut first_err: Option<String> = None;

        loop {
            let mut idx = 0;
            while idx < remaining.len() && active_scopes.len() < max_conc {
                let candidate_scopes = extract_task_scopes(&remaining[idx]);
                let overlaps = active_scopes
                    .iter()
                    .any(|(_, active)| scopes_overlap(&candidate_scopes, active));
                if overlaps {
                    idx += 1;
                    continue;
                }
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    break;
                };
                let task = remaining.remove(idx);
                active_scopes.push((task.id.clone(), candidate_scopes));
                let ops = Arc::clone(&self.ops);
                let cfg_c = cfg.clone();
                let default_budget = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
                let op_budget = bctx.remaining_op_budget(default_budget);
                let exhausted_msg = op_budget
                    .is_none()
                    .then(|| bctx.verify_budget_exhausted_msg());
                join_set.spawn(async move {
                    let _permit = permit;
                    let res = match op_budget {
                        Some(budget) => {
                            let started = Instant::now();
                            let mut first = match run_with_op_deadline(
                                budget,
                                ops.prepare_candidate_disjoint(&task, &cfg_c),
                            )
                            .await
                            {
                                Ok(r) => r,
                                Err(()) => Ok(CandidatePrepOutcome::TempFail {
                                    error: format!(
                                        "pre_submit_guard timed out after {}s",
                                        timeout_secs_label(budget)
                                    ),
                                }),
                            };
                            let should_retry = match &first {
                                Ok(
                                    CandidatePrepOutcome::Conflict { error, .. }
                                    | CandidatePrepOutcome::Fatal { error },
                                ) => is_retryable_transient_error(error),
                                _ => false,
                            };
                            if should_retry {
                                let rem = budget.saturating_sub(started.elapsed());
                                if !rem.is_zero() {
                                    first = match run_with_op_deadline(
                                        rem,
                                        ops.prepare_candidate_disjoint(&task, &cfg_c),
                                    )
                                    .await
                                    {
                                        Ok(Ok(CandidatePrepOutcome::Conflict {
                                            conflict_files,
                                            error,
                                        })) => Ok(CandidatePrepOutcome::Conflict {
                                            conflict_files,
                                            error: annotate_transient_retry_exhausted(error),
                                        }),
                                        Ok(Ok(CandidatePrepOutcome::Fatal { error })) => {
                                            Ok(CandidatePrepOutcome::Fatal {
                                                error: annotate_transient_retry_exhausted(error),
                                            })
                                        }
                                        Ok(r) => r,
                                        Err(()) => Ok(CandidatePrepOutcome::TempFail {
                                            error: format!(
                                                "pre_submit_guard timed out after {}s",
                                                timeout_secs_label(budget)
                                            ),
                                        }),
                                    };
                                }
                            }
                            first
                        }
                        None => Ok(CandidatePrepOutcome::TempFail {
                            error: exhausted_msg.unwrap_or_default(),
                        }),
                    };
                    (task, res)
                });
            }

            let Some(res) = join_set.join_next().await else {
                break;
            };
            let (task, outcome_res) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(format!("merge_train prep worker panicked: {err}"));
                    }
                    remaining.clear();
                    continue;
                }
            };
            active_scopes.retain(|(id, _)| id != &task.id);
            match outcome_res {
                Ok(CandidatePrepOutcome::Ready) => {
                    ready_by_id.insert(task.id.clone(), task);
                }
                Ok(CandidatePrepOutcome::Conflict {
                    conflict_files,
                    error,
                }) => {
                    self.peel_isolated(bctx, &task, &conflict_files, &error, "prep_peel");
                }
                Ok(CandidatePrepOutcome::TempFail { error }) => {
                    self.apply_outcome_isolated(
                        bctx,
                        &task,
                        SubmitOutcome::TempFail { error },
                        "prep_tempfail",
                    );
                }
                Ok(CandidatePrepOutcome::Fatal { error }) => {
                    self.apply_outcome_isolated(
                        bctx,
                        &task,
                        SubmitOutcome::Fatal { error },
                        "prep_fatal",
                    );
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(order
            .into_iter()
            .filter_map(|id| ready_by_id.remove(&id))
            .collect())
    }

    /// Prepares the integration workspace while enforcing any known minimum revision strictly as a
    /// lower bound. Preserves transient `PromoteCmdError::TempFail` (e.g. `EX_TEMPFAIL` exit 75
    /// commit-index/replica lag or bounded timeout) so the batch defers promptly without burning
    /// `consecutive_errors`. If an `@HEAD` prepare succeeds with a revision behind the floor,
    /// retries once with `Some(floor)` and fails closed if the workspace still lags.
    async fn prepare_workspace(
        &self,
        bctx: &BatchRunCtx<'_>,
        target: PrepareBase,
    ) -> Result<IntegrationPrepReceipt, PipelineError> {
        bctx.exact_stack_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let cfg = bctx.cfg;
        let default = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
        let Some(budget) = bctx.remaining_op_budget(default) else {
            return Err(PipelineError::TempFail(bctx.verify_budget_exhausted_msg()));
        };
        let (requested, min_rev) = match target {
            PrepareBase::Head { min_rev } => (None, min_rev),
            PrepareBase::AtLeast(rev) => (rev, rev),
        };
        let mut receipt = self.call_reset_and_prepare(requested, cfg, budget).await?;
        let Some(floor) = min_rev.filter(|&r| r > 0) else {
            return Ok(receipt);
        };
        match receipt.base_rev {
            Some(rev) if rev < floor => {
                if requested != Some(floor) {
                    let Some(retry_budget) = bctx.remaining_op_budget(default) else {
                        return Err(PipelineError::TempFail(bctx.verify_budget_exhausted_msg()));
                    };
                    receipt = self
                        .call_reset_and_prepare(Some(floor), cfg, retry_budget)
                        .await?;
                }
                match receipt.base_rev {
                    Some(r) if r >= floor => Ok(receipt),
                    Some(r) => Err(PipelineError::Fatal(format!(
                        "integration workspace base_rev {r} lags required minimum revision {floor}"
                    ))),
                    None => Err(PipelineError::Fatal(format!(
                        "integration workspace did not report base_rev after retrying floor {floor} (previous {rev})"
                    ))),
                }
            }
            Some(_) => Ok(receipt),
            None => {
                receipt.base_rev = Some(floor);
                Ok(receipt)
            }
        }
    }

    async fn assemble_speculative_stack(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        base: PrepareBase,
        candidates: Vec<Node>,
        publish_base_rev: bool,
    ) -> Result<(IntegrationPrepReceipt, Vec<StackedCandidate>), PipelineError> {
        bctx.exact_stack_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let mut prep_receipt = self.prepare_workspace(bctx, base).await?;
        if publish_base_rev {
            let _ = self.set_active_prep(Some(ActivePrepState {
                batch_id: bctx.batch_id,
                base_rev: prep_receipt.base_rev,
                phase: bctx.phase.to_string(),
                candidate_task_ids: candidates.iter().map(|t| t.id.clone()).collect(),
                pid: std::process::id(),
                started_at_ms: bctx.prep_start_ms,
            }));
        }
        let mut stacked = Vec::with_capacity(candidates.len());
        self.stack_candidates_onto(bctx, &mut prep_receipt, &mut stacked, candidates)
            .await?;
        Ok((prep_receipt, stacked))
    }

    async fn stack_candidates_onto(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep_receipt: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        candidates: Vec<Node>,
    ) -> Result<(), PipelineError> {
        let mut iter = candidates.into_iter();
        while let Some(cand) = iter.next() {
            let cand_id = cand.id.clone();
            let mut attempt = self.call_try_stack(bctx, &cand, prep_receipt).await?;
            let retry_stale = match &attempt.outcome {
                StackCandidateOutcome::Conflict { error, .. }
                | StackCandidateOutcome::Fatal { error }
                    if is_retryable_transient_error(error) =>
                {
                    Some(is_stale_base_error(error))
                }
                _ => None,
            };
            if let Some(stale) = retry_stale {
                if !bctx.verify_phase_exhausted()
                    && bctx.retried_stack_tasks.insert(cand_id.clone())
                {
                    if stale || attempt.workspace_dirty {
                        let target = if stale {
                            PrepareBase::Head {
                                min_rev: prep_receipt.base_rev,
                            }
                        } else {
                            PrepareBase::AtLeast(prep_receipt.base_rev)
                        };
                        if let Err(err) = self
                            .recover_dirty_workspace(bctx, prep_receipt, stacked, &cand_id, target)
                            .await
                        {
                            self.defer_stacked_tempfail(
                                bctx,
                                stacked,
                                &err,
                                "stack_recovery_tempfail",
                            );
                            self.apply_outcome_isolated(
                                bctx,
                                &cand,
                                SubmitOutcome::TempFail { error: err.clone() },
                                "stack_recovery_tempfail",
                            );
                            for rem in iter {
                                self.apply_outcome_isolated(
                                    bctx,
                                    &rem,
                                    SubmitOutcome::TempFail { error: err.clone() },
                                    "stack_recovery_tempfail",
                                );
                            }
                            break;
                        }
                    }
                    attempt = self.call_try_stack(bctx, &cand, prep_receipt).await?;
                    match &mut attempt.outcome {
                        StackCandidateOutcome::Conflict { error, .. }
                        | StackCandidateOutcome::Fatal { error } => {
                            *error = annotate_transient_retry_exhausted(std::mem::take(error));
                        }
                        _ => {}
                    }
                }
            }
            match attempt.outcome {
                StackCandidateOutcome::Merged { changed_files, .. } => {
                    let files = if changed_files.is_empty() {
                        extract_task_scopes(&cand)
                    } else {
                        changed_files
                    };
                    stacked.push(StackedCandidate {
                        task: cand,
                        changed_files: files,
                    });
                }
                StackCandidateOutcome::AlreadySubmitted {
                    submitted_cl,
                    receipt,
                } => {
                    self.apply_outcome_isolated(
                        bctx,
                        &cand,
                        SubmitOutcome::Submitted {
                            submitted_cl,
                            receipt,
                        },
                        "already_submitted",
                    );
                }
                StackCandidateOutcome::Conflict {
                    conflict_files,
                    error,
                } => {
                    self.peel_isolated(bctx, &cand, &conflict_files, &error, "stack_peel");
                }
                StackCandidateOutcome::TempFail { error } => {
                    self.apply_outcome_isolated(
                        bctx,
                        &cand,
                        SubmitOutcome::TempFail { error },
                        "stack_tempfail",
                    );
                }
                StackCandidateOutcome::Fatal { error } => {
                    self.apply_outcome_isolated(
                        bctx,
                        &cand,
                        SubmitOutcome::Fatal { error },
                        "stack_fatal",
                    );
                }
            }
            if attempt.workspace_dirty {
                if stacked.is_empty() && iter.len() == 0 {
                    break;
                }
                let target = PrepareBase::AtLeast(prep_receipt.base_rev);
                match self
                    .recover_dirty_workspace(bctx, prep_receipt, stacked, &cand_id, target)
                    .await
                {
                    Ok(()) => {}
                    Err(err) => {
                        self.defer_stacked_tempfail(
                            bctx,
                            stacked,
                            &err,
                            "stack_recovery_tempfail",
                        );
                        for rem in iter {
                            self.apply_outcome_isolated(
                                bctx,
                                &rem,
                                SubmitOutcome::TempFail { error: err.clone() },
                                "stack_recovery_tempfail",
                            );
                        }
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Resets a potentially poisoned integration workspace after a dirty `integration_stack`
    /// failure and iteratively re-stacks only the already-`stacked` prefix (never recursing).
    /// Updates `prep_receipt` with any newer `base_rev`. On prepare failure, budget exhaustion, or
    /// any prefix re-stack failure, restores all unsubmitted prefix items into `stacked` and
    /// returns `Err(reason)` so the caller defers affected candidates cleanly as `TempFail`
    /// without verifying a dirty tree.
    async fn recover_dirty_workspace(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep_receipt: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        failed_task_id: &str,
        target: PrepareBase,
    ) -> Result<(), String> {
        bctx.exact_stack_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let new_prep = match self.prepare_workspace(bctx, target).await {
            Ok(prep) => prep,
            Err(PipelineError::TempFail(e) | PipelineError::Fatal(e)) => {
                let msg = format!(
                    "integration workspace recovery after `{failed_task_id}` failed during prepare: {e}"
                );
                let _ = self.emit_batch_event(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    bctx.batch_id,
                    json!({
                        "action": ACTION_STACK_WORKSPACE_RECOVERED,
                        "batch_id": bctx.batch_id,
                        "failed_task_id": failed_task_id,
                        "recovered": false,
                        "error": truncate_cached_failure_error(&msg),
                    }),
                );
                return Err(msg);
            }
        };
        *prep_receipt = new_prep;

        let prior_prefix = std::mem::take(stacked);
        let mut rebuilt = Vec::with_capacity(prior_prefix.len());
        let mut prefix_iter = prior_prefix.into_iter();
        while let Some(item) = prefix_iter.next() {
            let attempt = match self.call_try_stack(bctx, &item.task, prep_receipt).await {
                Ok(a) => a,
                Err(PipelineError::TempFail(e) | PipelineError::Fatal(e)) => {
                    rebuilt.push(item);
                    rebuilt.extend(prefix_iter);
                    *stacked = rebuilt;
                    let msg = format!(
                        "integration workspace recovery after `{failed_task_id}` failed re-stacking prefix: {e}"
                    );
                    let _ = self.emit_batch_event(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        bctx.batch_id,
                        json!({
                            "action": ACTION_STACK_WORKSPACE_RECOVERED,
                            "batch_id": bctx.batch_id,
                            "failed_task_id": failed_task_id,
                            "base_rev": prep_receipt.base_rev,
                            "recovered": false,
                            "error": truncate_cached_failure_error(&msg),
                        }),
                    );
                    return Err(msg);
                }
            };
            match attempt.outcome {
                StackCandidateOutcome::Merged { changed_files, .. } => {
                    let files = if changed_files.is_empty() {
                        item.changed_files
                    } else {
                        changed_files
                    };
                    rebuilt.push(StackedCandidate {
                        task: item.task,
                        changed_files: files,
                    });
                }
                StackCandidateOutcome::AlreadySubmitted {
                    submitted_cl,
                    receipt,
                } => {
                    self.apply_outcome_isolated(
                        bctx,
                        &item.task,
                        SubmitOutcome::Submitted {
                            submitted_cl,
                            receipt,
                        },
                        "already_submitted",
                    );
                }
                StackCandidateOutcome::Conflict { error, .. }
                | StackCandidateOutcome::TempFail { error }
                | StackCandidateOutcome::Fatal { error } => {
                    let item_id = item.task.id.clone();
                    rebuilt.push(item);
                    rebuilt.extend(prefix_iter);
                    *stacked = rebuilt;
                    let msg = format!(
                        "integration workspace recovery after `{failed_task_id}` could not re-stack `{item_id}`: {error}"
                    );
                    let _ = self.emit_batch_event(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        bctx.batch_id,
                        json!({
                            "action": ACTION_STACK_WORKSPACE_RECOVERED,
                            "batch_id": bctx.batch_id,
                            "failed_task_id": failed_task_id,
                            "base_rev": prep_receipt.base_rev,
                            "recovered": false,
                            "error": truncate_cached_failure_error(&msg),
                        }),
                    );
                    return Err(msg);
                }
            }
        }
        *stacked = rebuilt;
        let _ = self.emit_batch_event(
            EVENT_TRACE_PROMOTE_TRAIN,
            bctx.batch_id,
            json!({
                "action": ACTION_STACK_WORKSPACE_RECOVERED,
                "batch_id": bctx.batch_id,
                "failed_task_id": failed_task_id,
                "base_rev": prep_receipt.base_rev,
                "rebuilt_prefix_len": stacked.len(),
                "recovered": true,
            }),
        );
        Ok(())
    }

    async fn rebuild_stack(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        base_rev: Option<u64>,
        items: &[StackedCandidate],
    ) -> Result<(IntegrationPrepReceipt, Vec<StackedCandidate>), PipelineError> {
        let nodes: Vec<Node> = items.iter().map(|s| s.task.clone()).collect();
        self.assemble_speculative_stack(bctx, PrepareBase::AtLeast(base_rev), nodes, false)
            .await
    }

    fn defer_stacked_tempfail(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        stacked: &mut Vec<StackedCandidate>,
        error: &str,
        stage: &str,
    ) {
        for item in stacked.drain(..) {
            self.apply_outcome_isolated(
                bctx,
                &item.task,
                SubmitOutcome::TempFail {
                    error: error.to_string(),
                },
                stage,
            );
        }
    }

    /// Aborts an exhausted `verifying` phase without wedging the train, peeling any innocent task,
    /// or incrementing `consecutive_errors`: when bisection narrowed a failing bracket
    /// `bracket = Some((lo, hi))` with `0 < lo < stacked.len()`, puts strictly
    /// `stacked[lo..=hi.min(len - 1).max(lo)]` on bounded per-candidate `TempFail` cooldown and
    /// leaves already-passed `stacked[..lo]` plus trailing `stacked[hi_clamped + 1..]` untouched
    /// in `status:approved` (`report.deferred`). Otherwise (non-bisect timeout, `lo == 0`, or
    /// defensive `lo >= len`), cools strictly `stacked[0]` and defers `stacked[1..]`.
    fn defer_on_verify_phase_exhausted(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        stacked: &mut Vec<StackedCandidate>,
        error: &str,
        bracket: Option<(usize, usize)>,
    ) {
        if stacked.is_empty() {
            return;
        }
        let len = stacked.len();
        let (cool_lo, cool_hi) = match bracket {
            Some((lo, hi)) if lo > 0 && lo < len => (lo, hi.min(len - 1).max(lo)),
            _ => (0, 0),
        };
        let fallback = bctx.verify_budget_exhausted_msg();
        let raw = trim_non_empty(error).unwrap_or(&fallback);
        let bounded = truncate_cached_failure_error(raw);
        let mut tempfail_ids = Vec::with_capacity(cool_hi - cool_lo + 1);
        let mut deferred_ids = Vec::with_capacity(len.saturating_sub(cool_hi - cool_lo + 1));
        for (idx, item) in stacked.drain(..).enumerate() {
            if idx >= cool_lo && idx <= cool_hi {
                let id = item.task.id.clone();
                self.apply_outcome_isolated(
                    bctx,
                    &item.task,
                    SubmitOutcome::TempFail {
                        error: bounded.clone(),
                    },
                    "verify_phase_timeout",
                );
                tempfail_ids.push(id);
            } else {
                let id = item.task.id;
                if !bctx.report.deferred.iter().any(|existing| existing == &id) {
                    bctx.report.deferred.push(id.clone());
                }
                deferred_ids.push(id);
            }
        }
        let head_id = tempfail_ids
            .first()
            .cloned()
            .expect("cooldown bracket is non-empty when stacked is non-empty");
        let _ = self.emit_batch_event(
            EVENT_TRACE_PROMOTE_TRAIN,
            bctx.batch_id,
            json!({
                "action": ACTION_MERGE_TRAIN_DEFERRED,
                "reason": REASON_VERIFY_TIMEOUT,
                "batch_id": bctx.batch_id,
                "phase": bctx.phase,
                "error": bounded,
                "budget_secs": timeout_secs_label(bctx.verify_budget),
                "tempfail_task_id": head_id,
                "tempfail_task_ids": tempfail_ids,
                "deferred_task_ids": deferred_ids,
            }),
        );
    }

    fn refresh_verifying_prep(
        &self,
        bctx: &BatchRunCtx<'_>,
        base_rev: Option<u64>,
        stacked: &[StackedCandidate],
    ) {
        let _ = self.set_active_prep(Some(ActivePrepState {
            batch_id: bctx.batch_id,
            base_rev,
            phase: bctx.phase.to_string(),
            candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: bctx.prep_start_ms,
        }));
    }

    async fn shrink_stack_after_verify_timeout(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        keep_len: usize,
        error: &str,
    ) -> Result<(), PipelineError> {
        let active_red = bctx
            .prior_baseline_red
            .as_ref()
            .filter(|d| d.base_rev == prep.base_rev);
        // Drop deferred or lower-priority tasks untouched in `status:approved` (zero penalty/
        // cooldown). Under an active `baseline_red` mixing already-deferred tasks with fresh
        // (`!is_deferred`) candidates (such as a newly approved P0/P1 baseline repair behind older
        // deferred tasks), shed the already-deferred tasks first so the fresh candidate is never
        // discarded into a repeat timeout/BaselineRed livelock.
        let deferred_task_ids = partition_timeout_shrink(stacked, keep_len, active_red);
        for id in &deferred_task_ids {
            if !bctx.report.deferred.iter().any(|existing| existing == id) {
                bctx.report.deferred.push(id.clone());
            }
        }
        let kept_task_ids: Vec<String> = stacked.iter().map(|s| s.task.id.clone()).collect();
        bctx.shrunk_for_timeout = true;
        let bounded = truncate_cached_failure_error(
            trim_non_empty(error).unwrap_or("pre-submit verification timed out"),
        );
        let _ = self.emit_batch_event(
            EVENT_TRACE_PROMOTE_TRAIN,
            bctx.batch_id,
            json!({
                "action": ACTION_MERGE_TRAIN_SHRUNK,
                "reason": REASON_VERIFY_TIMEOUT,
                "batch_id": bctx.batch_id,
                "phase": bctx.phase,
                "base_rev": prep.base_rev,
                "kept_task_ids": kept_task_ids,
                "deferred_task_ids": deferred_task_ids,
                "error": bounded,
            }),
        );
        match self.rebuild_stack(bctx, prep.base_rev, stacked).await {
            Ok((rebuilt_prep, rebuilt_stacked)) => {
                *prep = rebuilt_prep;
                *stacked = rebuilt_stacked;
            }
            Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                self.defer_on_verify_phase_exhausted(bctx, stacked, &e, None);
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        if !stacked.is_empty() {
            self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
        }
        Ok(())
    }

    /// If one or more newly ready, non-deferred P0 candidates became available while a stack
    /// failed verification (or mid-bisection), rebuilds a P0-only stack placing newly ready P0s
    /// first followed by scope-disjoint existing stacked P0s (capped at
    /// `effective_max_batch_size()`). Sheds lower-priority and overlapping/overflow existing P0
    /// candidates untouched in `status:approved` without cooldown or peeling, and consumes
    /// `bctx.mid_verify_p0_preempted` only when a preemption rebuild is actually attempted
    /// (`<= 1` per batch). Leaves `stacked` untouched if all new P0s fail prep or stacking.
    async fn try_preempt_failed_verify_with_p0(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        base_rev: Option<u64>,
        stacked: &[StackedCandidate],
    ) -> Result<Option<(IntegrationPrepReceipt, Vec<StackedCandidate>)>, PipelineError> {
        if bctx.mid_verify_p0_preempted || bctx.verify_phase_exhausted() {
            return Ok(None);
        }
        let now_ms = self.store().now_ms();
        let current_ids: BTreeSet<&str> = stacked.iter().map(|s| s.task.id.as_str()).collect();
        let deferred_ids: BTreeSet<&str> =
            bctx.report.deferred.iter().map(String::as_str).collect();
        let approved = self.train.load_approved_flywheel_tasks_pub(bctx.cfg)?;
        let max_batch = bctx.cfg.landing.effective_max_batch_size();
        // Filter eligible newly ready P0s before capping so a full batch of existing stacked P0s
        // cannot hide a newly approved co-needed P0 repair.
        let new_p0_candidates: Vec<Node> = self
            .filter_ready_candidates(&approved, now_ms)
            .into_iter()
            .filter(|t| {
                task_priority(t) <= 0
                    && !current_ids.contains(t.id.as_str())
                    && !deferred_ids.contains(t.id.as_str())
                    && !bctx
                        .prior_baseline_red
                        .as_ref()
                        .is_some_and(|d| d.is_deferred(t))
            })
            .collect();
        let p0_ready = select_scope_disjoint_batch(new_p0_candidates, max_batch);
        if p0_ready.is_empty() {
            return Ok(None);
        }
        bctx.mid_verify_p0_preempted = true;
        let prepared_new = self.prepare_candidates_disjoint(bctx, p0_ready).await?;
        if prepared_new.is_empty() {
            return Ok(None);
        }
        let (mut new_prep, mut new_stacked) = match self
            .assemble_speculative_stack(
                bctx,
                PrepareBase::Head { min_rev: base_rev },
                prepared_new,
                false,
            )
            .await
        {
            Ok(pair) => pair,
            Err(PipelineError::TempFail(_)) if bctx.verify_phase_exhausted() => return Ok(None),
            Err(e) => return Err(e),
        };
        if new_stacked.is_empty() {
            return Ok(None);
        }
        let mut kept_scopes: Vec<Vec<String>> = new_stacked
            .iter()
            .map(candidate_effective_scopes)
            .collect();
        let mut existing_p0s: Vec<Node> = Vec::new();
        for item in stacked {
            if max_batch.is_some_and(|cap| new_stacked.len() + existing_p0s.len() >= cap) {
                break;
            }
            if task_priority(&item.task) > 0 {
                continue;
            }
            let item_scopes = candidate_effective_scopes(item);
            if kept_scopes
                .iter()
                .any(|existing| scopes_overlap(&item_scopes, existing))
            {
                continue;
            }
            kept_scopes.push(item_scopes);
            existing_p0s.push(item.task.clone());
        }
        if !existing_p0s.is_empty() {
            match self
                .stack_candidates_onto(bctx, &mut new_prep, &mut new_stacked, existing_p0s)
                .await
            {
                Ok(()) => {}
                Err(PipelineError::TempFail(_)) if bctx.verify_phase_exhausted() => {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
            if new_stacked.is_empty() {
                return Ok(None);
            }
        }
        bctx.baseline_recovery = true;
        Ok(Some((new_prep, new_stacked)))
    }

    /// When a multi-task stack hits `BaselineRed` on `failing_check`, checks whether any non-head
    /// P0 (or fresh `!is_deferred` under an active `baseline_red`) candidate in `stacked[1..]`
    /// heals `failing_check` solo on clean `base_rev`.
    async fn try_rescue_stacked_p0_repair(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        base_rev: Option<u64>,
        stacked: &[StackedCandidate],
        failing_check: &str,
    ) -> Result<Option<(IntegrationPrepReceipt, StackedCandidate)>, PipelineError> {
        if stacked.len() <= 1 || bctx.verify_phase_exhausted() {
            return Ok(None);
        }
        let active_red = bctx
            .prior_baseline_red
            .as_ref()
            .filter(|d| d.base_rev == base_rev);
        let mut rescue_tail: Vec<&StackedCandidate> = stacked[1..]
            .iter()
            .filter(|s| task_priority(&s.task) <= 0)
            .collect();
        if let Some(diag) = active_red {
            rescue_tail.extend(
                stacked[1..]
                    .iter()
                    .filter(|s| task_priority(&s.task) > 0 && !diag.is_deferred(&s.task)),
            );
        }
        if rescue_tail.is_empty() {
            return Ok(None);
        }
        bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::SoloP0Rescue);
        self.refresh_verifying_prep(bctx, base_rev, stacked);
        for cand in rescue_tail.into_iter().take(MAX_P0_SOLO_REPAIR_PROBES) {
            if bctx.verify_phase_exhausted() {
                return Ok(None);
            }
            let solo_prep = match self
                .prepare_workspace(bctx, PrepareBase::AtLeast(base_rev))
                .await
            {
                Ok(p) => p,
                Err(_) => return Ok(None),
            };
            let solo = match self
                .call_try_stack(bctx, &cand.task, &solo_prep)
                .await?
                .outcome
            {
                StackCandidateOutcome::Merged { changed_files, .. } => StackedCandidate {
                    task: cand.task.clone(),
                    changed_files: if changed_files.is_empty() {
                        cand.changed_files.clone()
                    } else {
                        changed_files
                    },
                },
                _ => continue,
            };
            let touched = collect_touched_files(std::slice::from_ref(&solo));
            let scope = classify_presubmit_scope(&touched);
            let refs = [&solo.task];
            if let Ok(VerifyStackOutcome::Passed { .. }) = self
                .call_verify_stack(
                    bctx,
                    &solo_prep,
                    &refs,
                    &scope,
                    &touched,
                    VerifyCheckFilter::Only(failing_check),
                )
                .await
            {
                return Ok(Some((solo_prep, solo)));
            }
        }
        Ok(None)
    }

    fn merge_deferred_task_ids(
        &self,
        prior: Option<&BaselineRedDiagnostic>,
        base_rev: Option<u64>,
        current_ids: Vec<String>,
        cfg: &FlywheelConfig,
    ) -> Vec<String> {
        let Some(prev) = prior.filter(|d| d.base_rev == base_rev) else {
            return current_ids;
        };
        let now_ms = self.store().now_ms();
        let still_eligible: Option<BTreeSet<String>> = self
            .train
            .load_approved_flywheel_tasks_pub(cfg)
            .ok()
            .map(|tasks| {
                tasks
                    .into_iter()
                    .filter(|t| self.is_submit_eligible(t, now_ms))
                    .map(|t| t.id)
                    .collect()
            });
        let mut merged = Vec::with_capacity(prev.deferred_task_ids.len() + current_ids.len());
        let mut seen = BTreeSet::new();
        for id in &prev.deferred_task_ids {
            if still_eligible.as_ref().is_none_or(|set| set.contains(id))
                && seen.insert(id.clone())
            {
                merged.push(id.clone());
            }
        }
        for id in current_ids {
            if seen.insert(id.clone()) {
                merged.push(id);
            }
        }
        merged
    }

    fn build_baseline_red_diagnostic(
        &self,
        bctx: &BatchRunCtx<'_>,
        base_rev: Option<u64>,
        failing_check: String,
        error: &str,
        mut current_ids: Vec<String>,
        exclude_task_id: Option<&str>,
    ) -> BaselineRedDiagnostic {
        if bctx
            .prior_baseline_red
            .as_ref()
            .filter(|d| d.base_rev == base_rev)
            .is_none()
        {
            for id in &bctx.report.deferred {
                if exclude_task_id != Some(id.as_str())
                    && !current_ids.iter().any(|existing| existing == id)
                {
                    current_ids.push(id.clone());
                }
            }
        }
        let mut deferred_task_ids = self.merge_deferred_task_ids(
            bctx.prior_baseline_red.as_ref(),
            base_rev,
            current_ids,
            bctx.cfg,
        );
        if let Some(excluded) = exclude_task_id {
            deferred_task_ids.retain(|id| id != excluded);
        }
        let bounded = truncate_cached_failure_error(
            trim_non_empty(error).unwrap_or("baseline verification failed"),
        );
        BaselineRedDiagnostic {
            batch_id: bctx.batch_id,
            base_rev,
            failing_check,
            error: bounded,
            deferred_task_ids,
            detected_at_ms: self.store().now_ms(),
        }
    }

    async fn verify_and_peel(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
    ) -> Result<(), PipelineError> {
        let mut rescued_baseline_red: Option<BaselineRedDiagnostic> = None;
        let res = self
            .verify_and_peel_inner(bctx, prep, stacked, &mut rescued_baseline_red)
            .await;
        if let Some(diag) = rescued_baseline_red {
            if !bctx.stack_verified && bctx.report.baseline_red.is_none() {
                bctx.report.baseline_red = Some(diag);
            }
        }
        res
    }

    async fn verify_and_peel_inner(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        rescued_baseline_red: &mut Option<BaselineRedDiagnostic>,
    ) -> Result<(), PipelineError> {
        let cfg = bctx.cfg;
        bctx.stack_verified = false;
        let mut baseline_advance_retries: u8 = 0;
        let mut rescued_p0_solo = false;
        let mut pending_skip_check: Option<String> = None;
        let mut just_retried_transient = false;
        while !stacked.is_empty() {
            let skip_check = pending_skip_check.take();
            let was_transient_retry = std::mem::take(&mut just_retried_transient);
            if bctx.verify_phase_exhausted() {
                let msg = bctx.verify_budget_exhausted_msg();
                self.defer_on_verify_phase_exhausted(bctx, stacked, &msg, None);
                return Ok(());
            }
            let touched = collect_touched_files(stacked);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
            let filter = skip_check
                .as_deref()
                .map_or(VerifyCheckFilter::All, VerifyCheckFilter::Except);
            match self
                .call_verify_stack(bctx, prep, &refs, &scope, &touched, filter)
                .await?
            {
                VerifyStackOutcome::Passed { .. } => {
                    bctx.stack_verified = true;
                    return Ok(());
                }
                VerifyStackOutcome::TempFail { error, timed_out } => {
                    if timed_out && bctx.verify_phase_exhausted() {
                        self.defer_on_verify_phase_exhausted(bctx, stacked, &error, None);
                        return Ok(());
                    }
                    if timed_out && stacked.len() > 1 {
                        let mid = stacked.len() / 2;
                        self.shrink_stack_after_verify_timeout(bctx, prep, stacked, mid, &error)
                            .await?;
                        continue;
                    }
                    self.defer_stacked_tempfail(bctx, stacked, &error, "verify_tempfail");
                    return Ok(());
                }
                VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                } => {
                    if !bctx.transient_verify_retried
                        && !bctx.verify_phase_exhausted()
                        && is_retryable_transient_error(&error)
                    {
                        bctx.transient_verify_retried = true;
                        just_retried_transient = true;
                        if is_stale_base_error(&error) {
                            let nodes: Vec<Node> = stacked.iter().map(|s| s.task.clone()).collect();
                            match self
                                .assemble_speculative_stack(
                                    bctx,
                                    PrepareBase::Head {
                                        min_rev: prep.base_rev,
                                    },
                                    nodes,
                                    false,
                                )
                                .await
                            {
                                Ok((rebuilt_prep, rebuilt_stacked)) => {
                                    *prep = rebuilt_prep;
                                    *stacked = rebuilt_stacked;
                                }
                                Err(PipelineError::TempFail(e))
                                    if bctx.verify_phase_exhausted() =>
                                {
                                    self.defer_on_verify_phase_exhausted(bctx, stacked, &e, None);
                                    return Ok(());
                                }
                                Err(e) => return Err(e),
                            }
                            if !stacked.is_empty() {
                                self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                            }
                        } else {
                            pending_skip_check = skip_check;
                        }
                        continue;
                    }
                    let error = if was_transient_retry {
                        annotate_transient_retry_exhausted(error)
                    } else {
                        error
                    };
                    if !rescued_p0_solo {
                        if let Some((new_prep, new_stacked)) = self
                            .try_preempt_failed_verify_with_p0(bctx, prep.base_rev, stacked)
                            .await?
                        {
                            baseline_advance_retries = 0;
                            *prep = new_prep;
                            *stacked = new_stacked;
                            self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                            continue;
                        }
                    }
                    // Prune candidates withdrawn or mutated out of submit eligibility before
                    // spending bisection steps (or peeling/penalizing already-requeued tasks).
                    let mut kept_items: Vec<StackedCandidate> = Vec::with_capacity(stacked.len());
                    let mut pruned_ids: Vec<String> = Vec::new();
                    let mut pruned_reasons: Vec<Value> = Vec::new();
                    for item in stacked.iter() {
                        match check_fresh_submit_eligibility(self.store(), &item.task) {
                            Ok(FreshSubmitEligibility::Eligible(latest)) => {
                                kept_items.push(StackedCandidate {
                                    task: latest,
                                    changed_files: item.changed_files.clone(),
                                });
                            }
                            Ok(FreshSubmitEligibility::Ineligible(reason)) => {
                                pruned_ids.push(item.task.id.clone());
                                pruned_reasons.push(json!({
                                    "task_id": item.task.id,
                                    "reason": reason,
                                }));
                            }
                            Err(err) => {
                                return Err(PipelineError::TempFail(format!(
                                    "fresh eligibility check failed for '{}': {err}",
                                    item.task.id
                                )));
                            }
                        }
                    }
                    if !pruned_ids.is_empty() {
                        let kept_ids: Vec<String> =
                            kept_items.iter().map(|s| s.task.id.clone()).collect();
                        let _ = self.emit_batch_event(
                            EVENT_TRACE_PROMOTE_TRAIN,
                            bctx.batch_id,
                            json!({
                                "action": ACTION_MERGE_TRAIN_WITHDRAWN_PRUNED,
                                "batch_id": bctx.batch_id,
                                "phase": bctx.phase,
                                "base_rev": prep.base_rev,
                                "pruned_task_ids": pruned_ids,
                                "pruned": pruned_reasons,
                                "kept_task_ids": kept_ids,
                            }),
                        );
                        if kept_items.is_empty() {
                            stacked.clear();
                            return Ok(());
                        }
                        *stacked = kept_items;
                        if bctx.verify_phase_exhausted() {
                            let msg = bctx.verify_budget_exhausted_msg();
                            self.defer_on_verify_phase_exhausted(bctx, stacked, &msg, None);
                            return Ok(());
                        }
                        baseline_advance_retries = 0;
                        match self.rebuild_stack(bctx, prep.base_rev, stacked).await {
                            Ok((rebuilt_prep, rebuilt_stacked)) => {
                                *prep = rebuilt_prep;
                                *stacked = rebuilt_stacked;
                            }
                            Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                                self.defer_on_verify_phase_exhausted(bctx, stacked, &e, None);
                                return Ok(());
                            }
                            Err(e) => return Err(e),
                        }
                        if !stacked.is_empty() {
                            self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                        }
                        continue;
                    }
                    *stacked = kept_items;
                    let single = stacked.len() == 1;
                    let initial = VerifyFailureCtx {
                        reason: format!(
                            "pre-submit verification `{failing_check}` failed: {error}"
                        ),
                        failing_check,
                        base_rev: prep.base_rev,
                        touched_files: touched,
                        scope,
                    };
                    let fallback_check = initial.failing_check.clone();
                    let fallback_reason = initial.reason.clone();
                    // Binary-search culprit isolation on prefixes `stacked[..=mid]`, probing clean
                    // `base_rev` before peeling index `0` (including single-task batches).
                    let bisect_outcome = match self
                        .binary_isolate_culprit(bctx, prep, stacked, initial, cfg)
                        .await
                    {
                        Ok(o) => o,
                        Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                            BisectOutcome::PhaseTimedOut {
                                error: attach_bisect_failure_parts(
                                    &e,
                                    &fallback_check,
                                    &fallback_reason,
                                ),
                                bracket: None,
                            }
                        }
                        Err(e) => return Err(e),
                    };
                    let (culprit_idx, culprit_msg, verified_prefix) = match bisect_outcome {
                        BisectOutcome::Isolated {
                            culprit_idx,
                            reason,
                            verified_prefix,
                        } => (culprit_idx, reason, verified_prefix),
                        BisectOutcome::BaselineRed {
                            base_rev,
                            failing_check,
                            error,
                        } => {
                            if !rescued_p0_solo {
                                if let Some((solo_prep, solo)) = self
                                    .try_rescue_stacked_p0_repair(
                                        bctx,
                                        base_rev,
                                        stacked,
                                        &failing_check,
                                    )
                                    .await?
                                {
                                    let pre_rescue_ids: Vec<String> = stacked
                                        .iter()
                                        .filter(|item| item.task.id != solo.task.id)
                                        .map(|item| item.task.id.clone())
                                        .collect();
                                    *rescued_baseline_red = Some(
                                        self.build_baseline_red_diagnostic(
                                            bctx,
                                            base_rev,
                                            failing_check.clone(),
                                            &error,
                                            pre_rescue_ids,
                                            Some(solo.task.id.as_str()),
                                        ),
                                    );
                                    rescued_p0_solo = true;
                                    bctx.baseline_recovery = true;
                                    pending_skip_check = Some(failing_check);
                                    *prep = solo_prep;
                                    *stacked = vec![solo];
                                    self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                                    continue;
                                }
                            }
                            let mut current_ids: Vec<String> =
                                stacked.drain(..).map(|item| item.task.id).collect();
                            if let Some(stashed) = rescued_baseline_red.take() {
                                if stashed.base_rev == base_rev {
                                    for id in stashed.deferred_task_ids {
                                        if !current_ids.iter().any(|existing| existing == &id) {
                                            current_ids.push(id);
                                        }
                                    }
                                }
                            }
                            bctx.report.baseline_red = Some(self.build_baseline_red_diagnostic(
                                bctx,
                                base_rev,
                                failing_check,
                                &error,
                                current_ids,
                                None,
                            ));
                            return Ok(());
                        }
                        BisectOutcome::BaselineAdvanced { base_rev, verified } => {
                            if baseline_advance_retries >= MAX_BASELINE_ADVANCE_RETRIES {
                                return Err(PipelineError::TempFail(format!(
                                    "base_rev kept advancing while verifying `{}` (latest {}); deferring without peeling",
                                    stacked[0].task.id,
                                    format_base_rev(base_rev)
                                )));
                            }
                            if bctx.verify_phase_exhausted() {
                                let msg = bctx.verify_budget_exhausted_msg();
                                self.defer_on_verify_phase_exhausted(bctx, stacked, &msg, None);
                                return Ok(());
                            }
                            baseline_advance_retries += 1;
                            let prev_len = stacked.len();
                            if let Some((v, next_idx)) = verified {
                                let mut vprep = v.prep;
                                let mut vprefix = v.stacked;
                                let tail: Vec<Node> = stacked[next_idx..]
                                    .iter()
                                    .map(|s| s.task.clone())
                                    .collect();
                                if tail.is_empty() {
                                    pending_skip_check = Some(v.passed_check);
                                } else {
                                    self.stack_candidates_onto(
                                        bctx,
                                        &mut vprep,
                                        &mut vprefix,
                                        tail,
                                    )
                                    .await?;
                                }
                                *prep = vprep;
                                *stacked = vprefix;
                            } else {
                                match self.rebuild_stack(bctx, base_rev, stacked).await {
                                    Ok((rebuilt_prep, rebuilt_stacked)) => {
                                        *prep = rebuilt_prep;
                                        *stacked = rebuilt_stacked;
                                    }
                                    Err(PipelineError::TempFail(e))
                                        if bctx.verify_phase_exhausted() =>
                                    {
                                        self.defer_on_verify_phase_exhausted(
                                            bctx, stacked, &e, None,
                                        );
                                        return Ok(());
                                    }
                                    Err(e) => return Err(e),
                                }
                            }
                            if stacked.len() < prev_len {
                                baseline_advance_retries = 0;
                            }
                            if !stacked.is_empty() {
                                self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                            }
                            continue;
                        }
                        BisectOutcome::PrefixTimedOut {
                            keep_len,
                            error,
                            bracket,
                        } => {
                            if bctx.verify_phase_exhausted() {
                                self.defer_on_verify_phase_exhausted(
                                    bctx, stacked, &error, bracket,
                                );
                                return Ok(());
                            }
                            self.shrink_stack_after_verify_timeout(
                                bctx, prep, stacked, keep_len, &error,
                            )
                            .await?;
                            continue;
                        }
                        BisectOutcome::PhaseTimedOut { error, bracket } => {
                            self.defer_on_verify_phase_exhausted(bctx, stacked, &error, bracket);
                            return Ok(());
                        }
                        BisectOutcome::Preempted {
                            prep: new_prep,
                            stacked: new_stacked,
                        } => {
                            baseline_advance_retries = 0;
                            *prep = new_prep;
                            *stacked = new_stacked;
                            self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                            continue;
                        }
                        BisectOutcome::TempFail { error } => {
                            self.defer_stacked_tempfail(bctx, stacked, &error, "bisect_tempfail");
                            return Ok(());
                        }
                    };
                    let culprit = stacked.remove(culprit_idx);
                    let stage = if single { "verify_peel" } else { "bisect_peel" };
                    self.peel_isolated(
                        bctx,
                        &culprit.task,
                        &culprit.changed_files,
                        &culprit_msg,
                        stage,
                    );
                    if stacked.is_empty() {
                        return Ok(());
                    }
                    baseline_advance_retries = 0;
                    if bctx.verify_phase_exhausted() {
                        let msg = bctx.verify_budget_exhausted_msg();
                        self.defer_on_verify_phase_exhausted(bctx, stacked, &msg, None);
                        return Ok(());
                    }
                    if let Some(verified) = verified_prefix.filter(|v| {
                        verified_prefix_matches(v, &stacked[..culprit_idx], prep.base_rev)
                    }) {
                        let mut vprep = verified.prep;
                        let mut vstacked = verified.stacked;
                        let tail: Vec<Node> = stacked[culprit_idx..]
                            .iter()
                            .map(|s| s.task.clone())
                            .collect();
                        if tail.is_empty() {
                            *prep = vprep;
                            *stacked = vstacked;
                            pending_skip_check = Some(verified.passed_check);
                        } else {
                            match self
                                .stack_candidates_onto(bctx, &mut vprep, &mut vstacked, tail)
                                .await
                            {
                                Ok(()) => {
                                    *prep = vprep;
                                    *stacked = vstacked;
                                }
                                Err(PipelineError::TempFail(e))
                                    if bctx.verify_phase_exhausted() =>
                                {
                                    self.defer_on_verify_phase_exhausted(bctx, stacked, &e, None);
                                    return Ok(());
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    } else {
                        match self.rebuild_stack(bctx, prep.base_rev, stacked).await {
                            Ok((rebuilt_prep, rebuilt_stacked)) => {
                                *prep = rebuilt_prep;
                                *stacked = rebuilt_stacked;
                            }
                            Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                                self.defer_on_verify_phase_exhausted(bctx, stacked, &e, None);
                                return Ok(());
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    if !stacked.is_empty() {
                        self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_bisect_step_trace(&self, bctx: &BatchRunCtx<'_>, step: BisectStepTrace<'_>) {
        let candidate_task_ids: Vec<&str> =
            step.candidates.iter().map(|s| s.task.id.as_str()).collect();
        let prefix_task_ids: Vec<&str> = step.prefix.iter().map(|s| s.task.id.as_str()).collect();
        let mut payload = json!({
            "action": ACTION_MERGE_TRAIN_BISECT_STEP,
            "batch_id": bctx.batch_id,
            "phase": bctx.phase,
            "stage": step.stage,
            "failing_check": step.failing_check,
            "base_rev": step.base_rev,
            "lo": step.lo,
            "hi": step.hi,
            "candidate_task_ids": candidate_task_ids,
            "prefix_task_ids": prefix_task_ids,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(mid) = step.mid {
                obj.insert("mid".to_string(), json!(mid));
            }
            if let Some(err) = step.error.and_then(trim_non_empty) {
                obj.insert(
                    "error".to_string(),
                    json!(truncate_cached_failure_error(err)),
                );
            }
        }
        let _ = self.emit_batch_event(EVENT_TRACE_PROMOTE_TRAIN, bctx.batch_id, payload);
    }

    async fn binary_isolate_culprit(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &IntegrationPrepReceipt,
        stacked: &[StackedCandidate],
        initial: VerifyFailureCtx,
        cfg: &FlywheelConfig,
    ) -> Result<BisectOutcome, PipelineError> {
        let mut lo: usize = 0;
        let mut hi: usize = stacked.len() - 1;
        let target_check = initial.failing_check.clone();
        let mut culprit_msg = initial.reason.clone();
        self.emit_bisect_step_trace(
            bctx,
            BisectStepTrace {
                stage: "enter",
                failing_check: &initial.failing_check,
                base_rev: initial.base_rev,
                lo,
                hi,
                mid: None,
                candidates: stacked,
                prefix: stacked,
                error: Some(&initial.reason),
            },
        );
        let mut verify_failure = Some(initial);
        let mut bisect_floor = prep.base_rev;
        let mut latest_passed_base_rev: Option<u64> = None;
        let mut last_passed_prefix: Option<(IntegrationPrepReceipt, Vec<StackedCandidate>)> = None;
        let mut force_head_reset = false;
        let mut bisect_steps: usize = 0;

        while lo < hi {
            if bctx.verify_phase_exhausted() {
                return Ok(BisectOutcome::PhaseTimedOut {
                    error: attach_bisect_failure_context(
                        &bctx.verify_budget_exhausted_msg(),
                        verify_failure.as_ref(),
                    ),
                    bracket: Some((lo, hi)),
                });
            }
            if bisect_steps > 0 && !bctx.mid_verify_p0_preempted {
                match self
                    .try_preempt_failed_verify_with_p0(bctx, bisect_floor, stacked)
                    .await
                {
                    Ok(Some((new_prep, new_stacked))) => {
                        return Ok(BisectOutcome::Preempted {
                            prep: new_prep,
                            stacked: new_stacked,
                        });
                    }
                    Ok(None) => {}
                    Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                        return Ok(BisectOutcome::PhaseTimedOut {
                            error: attach_bisect_failure_context(&error, verify_failure.as_ref()),
                            bracket: Some((lo, hi)),
                        });
                    }
                    Err(e) => return Err(e),
                }
                if bctx.mid_verify_p0_preempted {
                    last_passed_prefix = None;
                }
            }
            let mid = lo + (hi - lo) / 2;
            let prefix = &stacked[..=mid];
            if target_check == CHECK_DOC_HYGIENE {
                let prefix_touched = collect_touched_files(prefix);
                if !classify_presubmit_scope(&prefix_touched).needs_doc_hygiene_check {
                    last_passed_prefix = None;
                    lo = mid + 1;
                    continue;
                }
            }
            bisect_steps += 1;
            let reusable = last_passed_prefix.take().filter(|(p, kept)| {
                lo > 0
                    && kept.len() == lo
                    && p.base_rev >= bisect_floor
                    && kept.iter().zip(&stacked[..lo]).all(|(a, b)| {
                        a.task.id == b.task.id
                            && task_pending_cl_str(&a.task) == task_pending_cl_str(&b.task)
                    })
            });
            let (sub_prep, mut sub_kept, start_idx) = if let Some((p, kept)) = reusable {
                (p, kept, lo)
            } else {
                let target = if std::mem::take(&mut force_head_reset) {
                    PrepareBase::Head {
                        min_rev: bisect_floor,
                    }
                } else {
                    PrepareBase::AtLeast(bisect_floor)
                };
                let p = match self.prepare_workspace(bctx, target).await {
                    Ok(p) => p,
                    Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                        return Ok(BisectOutcome::PhaseTimedOut {
                            error: attach_bisect_failure_context(&error, verify_failure.as_ref()),
                            bracket: Some((lo, hi)),
                        });
                    }
                    Err(e) => return Err(e),
                };
                bisect_floor = bisect_floor.max(p.base_rev);
                self.refresh_verifying_prep(bctx, p.base_rev.or(prep.base_rev), stacked);
                (p, Vec::with_capacity(prefix.len()), 0)
            };
            let mut stack_failed = false;
            for (i, item) in prefix.iter().enumerate().skip(start_idx) {
                let outcome = match self.call_try_stack(bctx, &item.task, &sub_prep).await {
                    Ok(attempt) => attempt.outcome,
                    Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                        return Ok(BisectOutcome::PhaseTimedOut {
                            error: attach_bisect_failure_context(&error, verify_failure.as_ref()),
                            bracket: Some((lo, hi)),
                        });
                    }
                    Err(e) => return Err(e),
                };
                match outcome {
                    StackCandidateOutcome::Merged { changed_files, .. } => {
                        let files = if changed_files.is_empty() {
                            item.changed_files.clone()
                        } else {
                            changed_files
                        };
                        sub_kept.push(StackedCandidate {
                            task: item.task.clone(),
                            changed_files: files,
                        });
                    }
                    StackCandidateOutcome::Conflict { error, .. }
                    | StackCandidateOutcome::Fatal { error } => {
                        culprit_msg = format!("stack build failed during bisection: {error}");
                        verify_failure = None;
                        hi = i;
                        stack_failed = true;
                        sub_kept.clear();
                        break;
                    }
                    StackCandidateOutcome::AlreadySubmitted { .. } => {}
                    StackCandidateOutcome::TempFail { error } => {
                        let error = attach_bisect_failure_context(&error, verify_failure.as_ref());
                        if bctx.verify_phase_exhausted() {
                            return Ok(BisectOutcome::PhaseTimedOut {
                                error,
                                bracket: Some((lo, hi)),
                            });
                        }
                        return Ok(BisectOutcome::TempFail { error });
                    }
                }
            }
            if stack_failed {
                continue;
            }
            if sub_kept.is_empty() {
                // Every candidate in `prefix` was already submitted onto `@HEAD`.
                latest_passed_base_rev = latest_passed_base_rev.max(sub_prep.base_rev);
                lo = mid + 1;
                continue;
            }
            let touched = collect_touched_files(&sub_kept);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = sub_kept.iter().map(|s| &s.task).collect();
            let mut verify_res = match self
                .call_verify_stack(
                    bctx,
                    &sub_prep,
                    &refs,
                    &scope,
                    &touched,
                    VerifyCheckFilter::Only(&target_check),
                )
                .await
            {
                Ok(res) => res,
                Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                    return Ok(BisectOutcome::PhaseTimedOut {
                        error: attach_bisect_failure_context(&error, verify_failure.as_ref()),
                        bracket: Some((lo, hi)),
                    });
                }
                Err(e) => return Err(e),
            };
            if let VerifyStackOutcome::Failed { ref error, .. } = verify_res {
                if !bctx.transient_verify_retried
                    && !bctx.verify_phase_exhausted()
                    && is_retryable_transient_error(error)
                {
                    bctx.transient_verify_retried = true;
                    if is_stale_base_error(error) {
                        force_head_reset = true;
                        continue;
                    }
                    verify_res = match self
                        .call_verify_stack(
                            bctx,
                            &sub_prep,
                            &refs,
                            &scope,
                            &touched,
                            VerifyCheckFilter::Only(&target_check),
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                            return Ok(BisectOutcome::PhaseTimedOut {
                                error: attach_bisect_failure_context(
                                    &error,
                                    verify_failure.as_ref(),
                                ),
                                bracket: Some((lo, hi)),
                            });
                        }
                        Err(e) => return Err(e),
                    };
                    if let VerifyStackOutcome::Failed { ref mut error, .. } = verify_res {
                        *error = annotate_transient_retry_exhausted(std::mem::take(error));
                    }
                }
            }
            match verify_res {
                VerifyStackOutcome::Passed { .. } => {
                    latest_passed_base_rev = latest_passed_base_rev.max(sub_prep.base_rev);
                    lo = mid + 1;
                    self.emit_bisect_step_trace(
                        bctx,
                        BisectStepTrace {
                            stage: "narrow_pass",
                            failing_check: &target_check,
                            base_rev: sub_prep.base_rev,
                            lo,
                            hi,
                            mid: Some(mid),
                            candidates: stacked,
                            prefix: &sub_kept,
                            error: None,
                        },
                    );
                    last_passed_prefix = Some((sub_prep, sub_kept));
                }
                VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                } => {
                    culprit_msg =
                        format!("isolated by batch bisection (`{failing_check}`): {error}");
                    hi = mid;
                    self.emit_bisect_step_trace(
                        bctx,
                        BisectStepTrace {
                            stage: "narrow_fail",
                            failing_check: &failing_check,
                            base_rev: sub_prep.base_rev,
                            lo,
                            hi,
                            mid: Some(mid),
                            candidates: stacked,
                            prefix: &sub_kept,
                            error: Some(&culprit_msg),
                        },
                    );
                    verify_failure = Some(VerifyFailureCtx {
                        failing_check,
                        reason: culprit_msg.clone(),
                        base_rev: sub_prep.base_rev,
                        touched_files: touched,
                        scope,
                    });
                }
                VerifyStackOutcome::TempFail { error, timed_out } => {
                    let error = attach_bisect_failure_context(&error, verify_failure.as_ref());
                    if timed_out && bctx.verify_phase_exhausted() {
                        return Ok(BisectOutcome::PhaseTimedOut {
                            error,
                            bracket: Some((lo, hi)),
                        });
                    }
                    if timed_out && sub_kept.len() > 1 {
                        let keep_len = lo.max(prefix.len() / 2);
                        return Ok(BisectOutcome::PrefixTimedOut {
                            keep_len,
                            error,
                            bracket: Some((lo, hi)),
                        });
                    }
                    return Ok(BisectOutcome::TempFail { error });
                }
            }
        }
        if lo == 0 {
            if bisect_steps > 0 && !bctx.mid_verify_p0_preempted {
                if let Some((new_prep, new_stacked)) = self
                    .try_preempt_failed_verify_with_p0(bctx, bisect_floor, stacked)
                    .await?
                {
                    return Ok(BisectOutcome::Preempted {
                        prep: new_prep,
                        stacked: new_stacked,
                    });
                }
            }
            if let Some(failure) = verify_failure {
                return self
                    .probe_baseline_for_candidate(bctx, stacked, 0, failure)
                    .await;
            }
        } else if let Some(failure) = verify_failure {
            // If `stacked[..lo]` passed under a narrower `BatchTier` or UI-budget scope than the
            // failing stack (e.g. `[ui_only, code]` or `[docs_only, ui_only|code]`), probe clean
            // `base_rev` under `failure`'s tier before re-checking or blaming `stacked[lo]`.
            // Same-tier stacks run zero extra clean-baseline probes.
            if failure.failing_check != CHECK_DOC_HYGIENE
                && prefix_tier_differs_from_failure(prep, &stacked[..lo], &failure, cfg)
            {
                return self
                    .probe_baseline_for_candidate(bctx, stacked, lo, failure)
                    .await;
            }
            // If `stacked[..lo]` passed on a newer `base_rev` than `failure.base_rev`, extend that
            // workspace with `stacked[lo]` so genuine culprits peel without livelocking on `@HEAD`.
            if matches!(
                (failure.base_rev, latest_passed_base_rev),
                (Some(fail_rev), Some(pass_rev)) if pass_rev > fail_rev
            ) {
                let Some((p, pfx)) =
                    last_passed_prefix.filter(|(p, _)| p.base_rev == latest_passed_base_rev)
                else {
                    return Ok(BisectOutcome::BaselineAdvanced {
                        base_rev: latest_passed_base_rev,
                        verified: None,
                    });
                };
                return self
                    .recheck_on_base(bctx, &p, pfx, &stacked[lo..=lo], lo, failure)
                    .await;
            }
        }
        let verified_prefix = (lo > 0)
            .then_some(last_passed_prefix)
            .flatten()
            .map(|(sub_prep, sub_kept)| VerifiedBisectPrefix {
                prep: sub_prep,
                stacked: sub_kept,
                passed_check: target_check,
            });
        Ok(BisectOutcome::Isolated {
            culprit_idx: lo,
            reason: culprit_msg,
            verified_prefix,
        })
    }

    async fn probe_baseline_for_candidate(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        stacked: &[StackedCandidate],
        culprit_idx: usize,
        failure: VerifyFailureCtx,
    ) -> Result<BisectOutcome, PipelineError> {
        if bctx.verify_phase_exhausted() {
            return Ok(BisectOutcome::PhaseTimedOut {
                error: attach_bisect_failure_context(
                    &bctx.verify_budget_exhausted_msg(),
                    Some(&failure),
                ),
                bracket: Some((culprit_idx, culprit_idx)),
            });
        }
        bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::CleanBaseProbe);
        let candidate = &stacked[culprit_idx];
        let base_prep = match self
            .prepare_workspace(bctx, PrepareBase::AtLeast(failure.base_rev))
            .await
        {
            Ok(p) => p,
            Err(err) => {
                let wrap = |msg: String| {
                    format!(
                        "failed preparing clean base_rev {} to verify `{}` before peeling `{}`: {msg}",
                        format_base_rev(failure.base_rev),
                        failure.failing_check,
                        candidate.task.id
                    )
                };
                return match err {
                    PipelineError::TempFail(msg) if bctx.verify_phase_exhausted() => {
                        Ok(BisectOutcome::PhaseTimedOut {
                            error: attach_bisect_failure_context(&wrap(msg), Some(&failure)),
                            bracket: Some((culprit_idx, culprit_idx)),
                        })
                    }
                    PipelineError::TempFail(msg) => Err(PipelineError::TempFail(wrap(msg))),
                    PipelineError::Fatal(msg) => Err(PipelineError::Fatal(wrap(msg))),
                };
            }
        };
        self.refresh_verifying_prep(bctx, base_prep.base_rev.or(failure.base_rev), stacked);
        let base_rev_label = format_base_rev(base_prep.base_rev);
        let outcome = match self
            .call_verify_stack(
                bctx,
                &base_prep,
                &[],
                &failure.scope,
                &failure.touched_files,
                VerifyCheckFilter::Only(&failure.failing_check),
            )
            .await
        {
            Ok(res) => res,
            Err(PipelineError::TempFail(msg)) if bctx.verify_phase_exhausted() => {
                return Ok(BisectOutcome::PhaseTimedOut {
                    error: attach_bisect_failure_context(&msg, Some(&failure)),
                    bracket: Some((culprit_idx, culprit_idx)),
                });
            }
            Err(PipelineError::TempFail(msg)) => return Err(PipelineError::TempFail(msg)),
            Err(PipelineError::Fatal(msg)) => {
                return Err(PipelineError::Fatal(format!(
                    "failed verifying `{}` on clean base_rev {base_rev_label} before peeling `{}`: {msg}",
                    failure.failing_check, candidate.task.id
                )));
            }
        };
        match outcome {
            VerifyStackOutcome::Failed {
                failing_check,
                error,
            } if failing_check == failure.failing_check => Ok(BisectOutcome::BaselineRed {
                base_rev: base_prep.base_rev,
                failing_check,
                error,
            }),
            VerifyStackOutcome::Failed {
                failing_check,
                error,
            } => Err(PipelineError::Fatal(format!(
                "clean base_rev {base_rev_label} failed `{failing_check}` while probing `{}` before peeling `{}`; aborting without peeling: {error}",
                failure.failing_check, candidate.task.id
            ))),
            VerifyStackOutcome::TempFail { error, timed_out }
                if timed_out && bctx.verify_phase_exhausted() =>
            {
                let msg = format!(
                    "clean base_rev {base_rev_label} check `{}` timed out: {error}",
                    failure.failing_check
                );
                Ok(BisectOutcome::PhaseTimedOut {
                    error: attach_bisect_failure_context(&msg, Some(&failure)),
                    bracket: Some((culprit_idx, culprit_idx)),
                })
            }
            VerifyStackOutcome::TempFail { error, .. } => {
                let msg = format!(
                    "clean base_rev {base_rev_label} check `{}` transiently failed: {error}",
                    failure.failing_check
                );
                Ok(BisectOutcome::TempFail {
                    error: attach_bisect_failure_context(&msg, Some(&failure)),
                })
            }
            VerifyStackOutcome::Passed { .. } => {
                if bctx
                    .prior_baseline_red
                    .as_ref()
                    .is_some_and(|d| d.failing_check == failure.failing_check)
                {
                    bctx.baseline_confirmed_green = true;
                }
                let advanced = matches!(
                    (failure.base_rev, base_prep.base_rev),
                    (Some(prev), Some(curr)) if curr > prev
                );
                if !advanced {
                    return Ok(BisectOutcome::Isolated {
                        culprit_idx,
                        reason: failure.reason,
                        verified_prefix: None,
                    });
                }
                let sub = &stacked[..=culprit_idx];
                self.recheck_on_base(bctx, &base_prep, Vec::new(), sub, culprit_idx, failure)
                    .await
            }
        }
    }

    async fn recheck_on_base(
        &self,
        bctx: &BatchRunCtx<'_>,
        base_prep: &IntegrationPrepReceipt,
        mut prefix: Vec<StackedCandidate>,
        to_stack: &[StackedCandidate],
        culprit_idx: usize,
        failure: VerifyFailureCtx,
    ) -> Result<BisectOutcome, PipelineError> {
        if bctx.verify_phase_exhausted() {
            return Ok(BisectOutcome::PhaseTimedOut {
                error: attach_bisect_failure_context(
                    &bctx.verify_budget_exhausted_msg(),
                    Some(&failure),
                ),
                bracket: Some((culprit_idx, culprit_idx)),
            });
        }
        for (i, item) in to_stack.iter().enumerate() {
            let is_target = i + 1 == to_stack.len();
            let outcome = match self.call_try_stack(bctx, &item.task, base_prep).await {
                Ok(attempt) => attempt.outcome,
                Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                    return Ok(BisectOutcome::PhaseTimedOut {
                        error: attach_bisect_failure_context(&error, Some(&failure)),
                        bracket: Some((culprit_idx, culprit_idx)),
                    });
                }
                Err(e) => return Err(e),
            };
            match outcome {
                StackCandidateOutcome::Merged { changed_files, .. } => {
                    let files = if changed_files.is_empty() {
                        item.changed_files.clone()
                    } else {
                        changed_files
                    };
                    prefix.push(StackedCandidate {
                        task: item.task.clone(),
                        changed_files: files,
                    });
                }
                StackCandidateOutcome::AlreadySubmitted { .. } if !is_target => {}
                StackCandidateOutcome::AlreadySubmitted { .. } => {
                    return Ok(BisectOutcome::BaselineAdvanced {
                        base_rev: base_prep.base_rev,
                        verified: None,
                    });
                }
                StackCandidateOutcome::Conflict { error, .. }
                | StackCandidateOutcome::Fatal { error } => {
                    return Ok(if is_target {
                        BisectOutcome::Isolated {
                            culprit_idx,
                            reason: format!("stack build failed during bisection: {error}"),
                            verified_prefix: None,
                        }
                    } else {
                        BisectOutcome::BaselineAdvanced {
                            base_rev: base_prep.base_rev,
                            verified: None,
                        }
                    });
                }
                StackCandidateOutcome::TempFail { error } => {
                    let error = attach_bisect_failure_context(&error, Some(&failure));
                    if bctx.verify_phase_exhausted() {
                        return Ok(BisectOutcome::PhaseTimedOut {
                            error,
                            bracket: Some((culprit_idx, culprit_idx)),
                        });
                    }
                    return Ok(BisectOutcome::TempFail { error });
                }
            }
        }
        let target_id = to_stack.last().map_or("", |c| c.task.id.as_str());
        let touched = collect_touched_files(&prefix);
        let scope = classify_presubmit_scope(&touched);
        let refs: Vec<&Node> = prefix.iter().map(|s| &s.task).collect();
        let rev_label = format_base_rev(base_prep.base_rev);
        let verify_res = match self
            .call_verify_stack(
                bctx,
                base_prep,
                &refs,
                &scope,
                &touched,
                VerifyCheckFilter::Only(&failure.failing_check),
            )
            .await
        {
            Ok(res) => res,
            Err(PipelineError::TempFail(error)) if bctx.verify_phase_exhausted() => {
                return Ok(BisectOutcome::PhaseTimedOut {
                    error: attach_bisect_failure_context(&error, Some(&failure)),
                    bracket: Some((culprit_idx, culprit_idx)),
                });
            }
            Err(e) => return Err(e),
        };
        match verify_res {
            VerifyStackOutcome::Passed { .. } => Ok(BisectOutcome::BaselineAdvanced {
                base_rev: base_prep.base_rev,
                // Reuse in place only when no prefix item was skipped as AlreadySubmitted;
                // otherwise rebuild so `stack_candidates_onto` records its Submitted receipt.
                verified: (prefix.len() == culprit_idx + 1).then(|| {
                    (
                        VerifiedBisectPrefix {
                            prep: base_prep.clone(),
                            stacked: prefix,
                            passed_check: failure.failing_check.clone(),
                        },
                        culprit_idx + 1,
                    )
                }),
            }),
            VerifyStackOutcome::Failed {
                failing_check,
                error,
            } if failing_check == failure.failing_check => Ok(BisectOutcome::Isolated {
                culprit_idx,
                reason: format!(
                    "pre-submit verification `{failing_check}` failed on base_rev {rev_label}: {error}"
                ),
                verified_prefix: None,
            }),
            VerifyStackOutcome::Failed {
                failing_check,
                error,
            } => Err(PipelineError::Fatal(format!(
                "re-checking `{target_id}` on advanced base_rev {rev_label} failed `{failing_check}` while probing `{}`; aborting without peeling: {error}",
                failure.failing_check
            ))),
            VerifyStackOutcome::TempFail { error, timed_out }
                if timed_out && bctx.verify_phase_exhausted() =>
            {
                Ok(BisectOutcome::PhaseTimedOut {
                    error: attach_bisect_failure_context(&error, Some(&failure)),
                    bracket: Some((culprit_idx, culprit_idx)),
                })
            }
            VerifyStackOutcome::TempFail { error, timed_out } if timed_out && prefix.len() > 1 => {
                Ok(BisectOutcome::PrefixTimedOut {
                    keep_len: culprit_idx,
                    error: attach_bisect_failure_context(&error, Some(&failure)),
                    bracket: Some((culprit_idx, culprit_idx)),
                })
            }
            VerifyStackOutcome::TempFail { error, .. } => Ok(BisectOutcome::TempFail {
                error: attach_bisect_failure_context(&error, Some(&failure)),
            }),
        }
    }

    async fn maybe_preempt_for_higher_priority(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        base_rev: Option<u64>,
        current: &[StackedCandidate],
    ) -> Result<Option<(IntegrationPrepReceipt, Vec<StackedCandidate>)>, PipelineError> {
        if bctx.verify_phase_exhausted() {
            return Ok(None);
        }
        let now_ms = self.store().now_ms();
        let current_ids: BTreeSet<&str> = current.iter().map(|s| s.task.id.as_str()).collect();
        let min_existing_prio = current
            .iter()
            .map(|s| task_priority(&s.task))
            .min()
            .unwrap_or(2);
        let latest = self.load_ready_candidates(bctx.cfg, now_ms)?;
        let mut urgent: Vec<Node> = latest
            .into_iter()
            .filter(|t| {
                !current_ids.contains(t.id.as_str())
                    && task_priority(t) < min_existing_prio
                    && !bctx.prior_baseline_red.as_ref().is_some_and(|d| d.is_deferred(t))
            })
            .collect();
        if urgent.is_empty() {
            return Ok(None);
        }
        // When P0 tasks preempt a P2+ batch, prepend only the P0 tier so intermediate P1 tasks do
        // not bloat the urgent P0 batch into a verification timeout (P1s drain on the next tick).
        if let Some(top_prio) = urgent.iter().map(task_priority).min() {
            if top_prio <= 0 {
                urgent.retain(|t| task_priority(t) == top_prio);
            }
        }
        if bctx.baseline_recovery {
            urgent.truncate(1);
        }

        let urgent_prepared = self.prepare_candidates_disjoint(bctx, urgent).await?;
        if urgent_prepared.is_empty() {
            return Ok(None);
        }

        let mut combined = urgent_prepared;
        if !bctx.shrunk_for_timeout && !bctx.baseline_recovery {
            combined.extend(current.iter().map(|s| s.task.clone()));
        }
        if let Some(limit) = bctx.cfg.landing.effective_max_batch_size() {
            combined.truncate(limit);
        }
        bctx.report
            .deferred
            .retain(|id| !combined.iter().any(|t| &t.id == id));
        let rebuilt = self
            .assemble_speculative_stack(
                bctx,
                PrepareBase::Head { min_rev: base_rev },
                combined,
                true,
            )
            .await?;
        Ok(Some(rebuilt))
    }

    async fn submit_green_batch(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        candidates: Vec<StackedCandidate>,
    ) -> Result<Vec<u64>, String> {
        let cfg = bctx.cfg;
        let max_conc = cfg.landing.max_concurrent_submits.clamp(1, 32) as usize;
        let sem = Arc::new(Semaphore::new(max_conc));
        let mut active_scopes: Vec<(String, Vec<String>)> = Vec::new();
        let mut remaining = candidates;
        let mut join_set: JoinSet<(Node, SubmitOutcome)> = JoinSet::new();
        let mut submitted_cls = Vec::new();
        let mut first_err: Option<String> = None;

        loop {
            // Safe mid-submit pause checkpoint: stop scheduling unstarted candidates in `remaining`
            // while letting every already-in-flight `SubmitRunner` task finish its atomic commit
            // and record `submitted_cl` on its task node without losing receipts.
            if !remaining.is_empty() && self.train.is_submit_paused().unwrap_or(true) {
                remaining.clear();
            }
            let mut idx = 0;
            while idx < remaining.len() && active_scopes.len() < max_conc {
                let candidate_scopes = candidate_effective_scopes(&remaining[idx]);
                let overlaps = active_scopes
                    .iter()
                    .any(|(_, active)| scopes_overlap(&candidate_scopes, active));
                if overlaps {
                    idx += 1;
                    continue;
                }
                let latest = match check_fresh_submit_eligibility(self.store(), &remaining[idx].task)
                {
                    Ok(FreshSubmitEligibility::Eligible(latest)) => latest,
                    Ok(FreshSubmitEligibility::Ineligible(_)) | Err(_) => {
                        remaining.remove(idx);
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    break;
                };
                remaining.remove(idx);
                active_scopes.push((latest.id.clone(), candidate_scopes));
                let runner = self.train.submit_runner_arc();
                let cfg_c = cfg.clone();
                join_set.spawn(async move {
                    let _permit = permit;
                    let outcome = runner.run_submit(&latest, &cfg_c).await;
                    (latest, outcome)
                });
            }

            let Some(res) = join_set.join_next().await else {
                break;
            };
            let (task, outcome) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(format!("submit worker panicked: {err}"));
                    }
                    remaining.clear();
                    continue;
                }
            };
            active_scopes.retain(|(id, _)| id != &task.id);
            if let SubmitOutcome::Submitted { submitted_cl, .. } = &outcome {
                submitted_cls.push(*submitted_cl);
            }
            self.apply_outcome_isolated(bctx, &task, outcome, "submit_outcome");
            if !remaining.is_empty() || !active_scopes.is_empty() {
                let pending_ids: Vec<String> = active_scopes
                    .iter()
                    .map(|(id, _)| id.clone())
                    .chain(remaining.iter().map(|s| s.task.id.clone()))
                    .collect();
                let _ = self.set_active_prep(Some(ActivePrepState {
                    batch_id: bctx.batch_id,
                    base_rev: bctx.min_base_rev,
                    phase: bctx.phase.to_string(),
                    candidate_task_ids: pending_ids,
                    pid: std::process::id(),
                    started_at_ms: bctx.prep_start_ms,
                }));
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(submitted_cls)
    }

    fn peel_candidate(
        &self,
        batch_id: u64,
        task: &Node,
        conflict_files: &[String],
        error: &str,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<(), String> {
        let mut committed_node: Option<Node> = None;
        for attempt in 0..5 {
            let Some(latest) = self.store().node_get(&task.id)? else {
                return Ok(());
            };
            if latest.deleted
                || is_done_status(&latest.tags, &latest.body)
                || task_status(&latest).as_deref() != Some("approved")
                || task_has_submitted_field(&latest)
            {
                return Ok(());
            }
            let now_ms = self.store().now_ms();
            let mut patch = build_submit_rebound_patch(&latest, error, 0, now_ms);
            if !conflict_files.is_empty() {
                if let Some(obj) = patch.as_object_mut() {
                    obj.insert("conflict_files".to_string(), json!(conflict_files));
                }
            }
            let ops = vec![
                CommitOp::RemoveTags {
                    id: latest.id.clone(),
                    tags: vec!["status:approved".to_string()],
                    actor: self.train.caller_ref().principal.clone(),
                },
                CommitOp::AddTags {
                    id: latest.id.clone(),
                    tags: vec!["status:in_progress".to_string()],
                    actor: self.train.caller_ref().principal.clone(),
                },
                CommitOp::PatchNode {
                    id: latest.id.clone(),
                    patch,
                    actor: self.train.caller_ref().principal.clone(),
                },
            ];
            match self.store().commit_as(
                self.train.caller_ref(),
                &[Precondition::NodeVersion {
                    id: latest.id.clone(),
                    expected: latest.version,
                }],
                &ops,
            ) {
                Ok(_) => {
                    committed_node = Some(latest);
                    break;
                }
                Err(CommitError::PreconditionFailed(_)) if attempt < 4 => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        let Some(latest) = committed_node else {
            return Err(format!(
                "precondition retry exhausted while peeling candidate '{}'",
                task.id
            ));
        };
        *peeled_conflicts += 1;
        self.train.clear_tempfail_streak(&task.id);
        report.conflicts.push(task.id.clone());
        let note_ms = self.store().now_ms();
        self.train.post_task_note_best_effort_pub(
            &latest,
            &format!(
                "[flywheel] merge-train peeled {} (batch #{batch_id}): {error} (returned to in_progress)",
                latest.id
            ),
            note_ms,
        );
        let _ = self.emit_batch_event(
            EVENT_BATCH_PEELED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "task_id": latest.id,
                "conflict_files": conflict_files,
                "error": error,
            }),
        );
        Ok(())
    }

    fn emit_batch_event(&self, kind: &str, batch_id: u64, payload: Value) -> Result<(), String> {
        self.train
            .emit_flywheel_event_pub(kind, &format!("batch:{batch_id}"), payload)
    }

    async fn evaluate_fast_path(
        &self,
        bctx: &BatchRunCtx<'_>,
        prep: &IntegrationPrepReceipt,
        stacked: &[StackedCandidate],
    ) -> FastPathEval {
        let has_receipt = stacked.iter().any(|s| {
            s.task
                .body
                .get("verified_receipt")
                .or_else(|| s.task.body.get("verify_receipt"))
                .is_some_and(|v| !v.is_null())
        });
        let fail = |reason: &'static str| FastPathEval::Fallback {
            reason,
            has_receipt,
        };
        if bctx.baseline_recovery || bctx.prior_baseline_red.is_some() || stacked.is_empty() {
            return fail("baseline_red_or_empty");
        }
        let Some(head_rev) = prep.base_rev.filter(|&r| r > 0) else {
            return fail("unverified_head_rev");
        };
        let failed_revs = match self.train.load_state() {
            Ok((st, _)) => st.failed_revs,
            Err(_) => return fail("state_load_failed"),
        };
        if failed_revs.contains_key(&head_rev) {
            return fail("head_rev_marked_failed");
        }

        let now_ms = self.store().now_ms();
        let cfg = bctx.cfg;
        let mut min_receipt_base_rev = head_rev;
        let mut all_cl_files: Vec<String> = Vec::new();
        let mut per_candidate_files: Vec<Vec<String>> = Vec::with_capacity(stacked.len());

        let mut seen_crates: BTreeSet<String> = BTreeSet::new();
        let mut seen_plugin_ui = false;
        for item in stacked {
            let receipt = match validate_worker_verify_receipt(&item.task, now_ms, &cfg.scope_repos)
            {
                Ok(receipt) => receipt,
                Err(reason) => return fail(reason),
            };
            if receipt.base_rev > head_rev {
                return fail("receipt_base_ahead_of_head");
            }
            if failed_revs.contains_key(&receipt.base_rev) {
                return fail("receipt_base_marked_failed");
            }
            min_receipt_base_rev = min_receipt_base_rev.min(receipt.base_rev);
            let cl_files = match collect_exact_cl_files(item, &cfg.scope_repos) {
                Ok(cl_files) => cl_files,
                Err(reason) => return fail(reason),
            };
            if !receipt.changed_files.is_empty() {
                let receipt_set: BTreeSet<String> = receipt
                    .changed_files
                    .iter()
                    .map(|p| normalize_fast_path_rel(p, &cfg.scope_repos))
                    .collect();
                if cl_files.iter().any(|f| !receipt_set.contains(f)) {
                    return fail("receipt_missing_changed_file");
                }
            }
            if per_candidate_files.iter().any(|existing| scopes_overlap(&cl_files, existing)) {
                return fail("stacked_candidates_overlap");
            }
            let cand_crates: BTreeSet<&str> = cl_files
                .iter()
                .map(|f| fast_path_crate_bucket(f, &cfg.promotion.plugin_roots))
                .collect();
            if cand_crates.iter().any(|c| seen_crates.contains(*c)) {
                return fail("stacked_candidates_same_crate");
            }
            let cand_touches_plugin_ui = cl_files
                .iter()
                .any(|f| is_fast_path_plugin_ui_path(f, &cfg.promotion.plugin_roots));
            if cand_touches_plugin_ui && seen_plugin_ui {
                return fail("stacked_candidates_shared_ui_budget");
            }
            seen_plugin_ui |= cand_touches_plugin_ui;
            seen_crates.extend(cand_crates.into_iter().map(str::to_string));
            all_cl_files.extend(cl_files.iter().cloned());
            per_candidate_files.push(cl_files);
        }

        let ext_files = match self
            .ops
            .diff_rev_range(min_receipt_base_rev, head_rev, prep, cfg)
            .await
        {
            Ok(Some(files)) => files,
            Ok(None) | Err(_) => return fail("diff_rev_range_unavailable"),
        };
        if ext_files
            .iter()
            .any(|p| is_fast_path_shared_boundary_path(p, &cfg.scope_repos))
        {
            return fail("head_range_shared_boundary");
        }
        let norm_ext: Vec<String> = ext_files
            .iter()
            .filter_map(|p| trim_non_empty(p))
            .map(|p| normalize_fast_path_rel(p, &cfg.scope_repos))
            .collect();
        if !norm_ext.is_empty() && scopes_overlap(&all_cl_files, &norm_ext) {
            return fail("head_range_overlap");
        }
        if norm_ext.iter().any(|p| {
            seen_crates.contains(fast_path_crate_bucket(p, &cfg.promotion.plugin_roots))
        }) {
            return fail("head_range_same_crate");
        }
        if seen_plugin_ui
            && norm_ext
                .iter()
                .any(|p| is_fast_path_plugin_ui_path(p, &cfg.promotion.plugin_roots))
        {
            return fail("head_range_shared_ui_budget");
        }

        let touched = collect_touched_files(stacked);
        let scope = classify_presubmit_scope(&touched);
        if scope.needs_doc_hygiene_check
            && check_touched_doc_hygiene(&prep.workspace_root, &touched).is_err()
        {
            return fail("doc_hygiene_failed");
        }
        if crate::health::has_enabled_blocking_health_gates(cfg) {
            let ws_override =
                (!prep.workspace_root.as_os_str().is_empty()).then_some(prep.workspace_root.as_path());
            let budget = clamp_to_op_deadline(Duration::from_secs(
                cfg.landing.effective_verify_timeout_secs(),
            ));
            match tokio::time::timeout(
                budget,
                crate::health::run_blocking_health_gates_for_workspace(cfg, ws_override, &touched),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(_)) | Err(_) => return fail("blocking_health_gate_failed"),
            }
        }

        FastPathEval::Eligible {
            min_base_rev: min_receipt_base_rev,
            head_rev,
        }
    }
}

enum FastPathEval {
    Eligible { min_base_rev: u64, head_rev: u64 },
    Fallback { reason: &'static str, has_receipt: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerVerifyReceipt {
    receipt_sha256: String,
    base_rev: u64,
    verified_at_ms: i64,
    changed_files: Vec<String>,
}

fn path_has_wildcard_or_unsafe(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(|c| matches!(c, '*' | '?' | '[' | ']'))
        || trimmed.split('/').any(|seg| seg == "..")
}

fn normalize_fast_path_rel(raw: &str, scope_repos: &[String]) -> String {
    let mut clean = raw.trim();
    while let Some(rest) = clean.strip_prefix("./") {
        clean = rest;
    }
    for repo in scope_repos {
        let mut r = repo.trim();
        while let Some(rest) = r.strip_prefix("./") {
            r = rest;
        }
        let r = r.trim_matches('/');
        if !r.is_empty() {
            if let Some(rest) = clean.strip_prefix(r).and_then(|s| s.strip_prefix('/')) {
                clean = rest;
                break;
            }
        }
    }
    clean.to_string()
}

/// Returns `true` when `raw` hits any shared build/core/store/verifier boundary (or is an unsafe /
/// wildcard path), forcing full stacked verification instead of fast-path direct submit.
pub(crate) fn is_fast_path_shared_boundary_path(raw: &str, scope_repos: &[String]) -> bool {
    if path_has_wildcard_or_unsafe(raw) {
        return true;
    }
    let rel = normalize_fast_path_rel(raw, scope_repos);
    if rel.is_empty() {
        return true;
    }
    if matches!(
        rel.as_str(),
        "Cargo.toml"
            | "Cargo.lock"
            | "build.rs"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "clippy.toml"
            | ".clippy.toml"
            | "BUILD"
            | "plugin.toml"
            | "src/config.rs"
            | "src/config"
            | "tsconfig.json"
            | "tsconfig.base.json"
            | "package.json"
    ) || rel.ends_with(".bzl")
        || rel.ends_with("/Cargo.toml")
        || rel.ends_with("/Cargo.lock")
        || rel.ends_with("/build.rs")
        || rel.ends_with("/BUILD")
        || rel.ends_with("/plugin.toml")
        || rel.ends_with("/src/config.rs")
        || rel.ends_with("/src/config")
        || rel.starts_with("src/config/")
        || rel.contains("/src/config/")
    {
        return true;
    }
    const BOUNDARY_PREFIXES: &[&str] = &[
        ".cargo",
        "agent",
        "clients/web",
        "core",
        "imp",
        "packages/models",
        "packages/services",
        "packages/turn",
        "state/http",
        "state/store",
        "tools/verify",
    ];
    BOUNDARY_PREFIXES.iter().any(|pfx| {
        rel == *pfx || rel.strip_prefix(pfx).is_some_and(|rest| rest.starts_with('/'))
    })
}

fn trim_plugin_root(raw: &str) -> &str {
    let mut r = raw.trim();
    while let Some(rest) = r.strip_prefix("./") {
        r = rest;
    }
    r.trim_matches('/')
}

fn match_fast_path_plugin_root<'a>(
    rel: &'a str,
    plugin_roots: &[String],
) -> Option<(&'a str, &'a str)> {
    let mut best: Option<(usize, &'a str, &'a str)> = None;
    let mut match_root = |root: &str| {
        if let Some(after_root) = rel.strip_prefix(root).and_then(|s| s.strip_prefix('/')) {
            let (crate_name, after_plugin) = match after_root.split_once('/') {
                Some((name, rest)) => (name, rest),
                None => (after_root, ""),
            };
            if !crate_name.is_empty() {
                let end = root.len() + 1 + crate_name.len();
                if let Some(bucket) = rel.get(..end) {
                    if best.is_none_or(|(best_len, _, _)| root.len() > best_len) {
                        best = Some((root.len(), bucket, after_plugin));
                    }
                }
            }
        }
    };

    let mut had_root = false;
    for raw_root in plugin_roots {
        let root = trim_plugin_root(raw_root);
        if !root.is_empty() {
            had_root = true;
            match_root(root);
        }
    }
    if !had_root {
        for &default_root in DEFAULT_PLUGIN_ROOT_PREFIXES {
            match_root(default_root);
        }
    }

    best.map(|(_, bucket, after_plugin)| (bucket, after_plugin)).or_else(|| {
        rel.strip_prefix("agent/").map(|after| ("agent", after))
    })
}

fn fast_path_crate_bucket<'a>(rel: &'a str, plugin_roots: &[String]) -> &'a str {
    if let Some((bucket, _)) = match_fast_path_plugin_root(rel, plugin_roots) {
        return bucket;
    }
    rel.split('/').next().filter(|s| !s.is_empty()).unwrap_or(rel)
}

/// Returns `true` when `rel` is a non-test, non-skill frontend file under a plugin's `ui/` tree
/// (for example `<root>/<plugin>/ui/dist/*.js` or `<root>/<plugin>/ui/*.css`), which shares the
/// global frontend bundle ratchet budget across distinct plugins.
fn is_fast_path_plugin_ui_path(rel: &str, plugin_roots: &[String]) -> bool {
    let Some((_, after_plugin)) = match_fast_path_plugin_root(rel, plugin_roots) else {
        return false;
    };
    if after_plugin == "ui" {
        return true;
    }
    let Some(ui_rel) = after_plugin.strip_prefix("ui/") else {
        return false;
    };
    let segments: Vec<&str> = ui_rel.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return true;
    }
    if segments.first() == Some(&"skills") || is_frontend_test_path(&segments) {
        return false;
    }
    true
}

fn collect_exact_cl_files(
    item: &StackedCandidate,
    scope_repos: &[String],
) -> Result<Vec<String>, &'static str> {
    let source: &[String] = if item.changed_files.is_empty() {
        return Err("missing_exact_changed_files");
    } else {
        &item.changed_files
    };
    let mut out = BTreeSet::new();
    for raw in source {
        let Some(trimmed) = trim_non_empty(raw) else {
            continue;
        };
        if is_fast_path_shared_boundary_path(trimmed, scope_repos) {
            return Err(if path_has_wildcard_or_unsafe(trimmed) {
                "wildcard_or_unsafe_changed_file"
            } else {
                "cl_touches_shared_boundary"
            });
        }
        out.insert(normalize_fast_path_rel(trimmed, scope_repos));
    }
    if out.is_empty() {
        return Err("missing_exact_changed_files");
    }
    Ok(out.into_iter().collect())
}

fn validate_worker_verify_receipt(
    task: &Node,
    now_ms: i64,
    scope_repos: &[String],
) -> Result<WorkerVerifyReceipt, &'static str> {
    if task
        .body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        > 1
    {
        return Err("requires_multi_approval");
    }
    let Some(obj) = task
        .body
        .get("verified_receipt")
        .or_else(|| task.body.get("verify_receipt"))
        .and_then(Value::as_object)
    else {
        return Err("missing_verified_receipt");
    };
    let passed = obj
        .get("passed")
        .and_then(Value::as_bool)
        .or_else(|| obj.get("ok").and_then(Value::as_bool))
        .unwrap_or(false);
    if !passed
        || obj.get("presubmit_passed").and_then(Value::as_bool) == Some(false)
        || obj.get("presubmit").and_then(Value::as_bool) == Some(false)
    {
        return Err("receipt_not_passed");
    }
    let raw_sha = obj
        .get("verified_receipt_sha")
        .or_else(|| obj.get("receipt_sha256"))
        .or_else(|| obj.get("sha256"))
        .and_then(Value::as_str)
        .and_then(trim_non_empty)
        .map(|s| s.strip_prefix("sha256:").unwrap_or(s))
        .ok_or("missing_receipt_sha256")?;
    if !crate::tree_digest::is_valid_sha256_hex(raw_sha) {
        return Err("invalid_receipt_sha256");
    }
    let base_rev = obj
        .get("base_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0)
        .ok_or("missing_receipt_base_rev")?;
    let verified_at_ms = parse_pos_ts_ms(
        obj.get("verified_at_ms")
            .or_else(|| obj.get("timestamp_ms")),
    )
    .ok_or("missing_receipt_verified_at")?;
    if verified_at_ms > now_ms.saturating_add(FAST_PATH_MAX_CLOCK_SKEW_MS) {
        return Err("receipt_future_timestamp");
    }
    if now_ms.saturating_sub(verified_at_ms) > FAST_PATH_RECEIPT_MAX_AGE_MS {
        return Err("receipt_expired");
    }
    for edit_ts in [
        parse_pos_ts_ms(obj.get("edited_at_ms")),
        parse_pos_ts_ms(obj.get("last_edit_at_ms")),
        parse_pos_ts_ms(task.body.get("last_edit_at_ms")),
        parse_pos_ts_ms(task.body.get("edited_at_ms")),
        parse_pos_ts_ms(task.body.get("pending_updated_at_ms")),
        parse_pos_ts_ms(task.body.pointer("/diff_result/updated_at_ms")),
    ]
    .into_iter()
    .flatten()
    {
        if verified_at_ms < edit_ts {
            return Err("receipt_older_than_edit");
        }
    }
    if let Some(rec_pending) = obj
        .get("pending_change")
        .or_else(|| obj.get("pending_cl"))
        .or_else(|| obj.get("change_id"))
        .and_then(|v| {
            v.as_str()
                .and_then(trim_non_empty)
                .map(str::to_string)
                .or_else(|| v.as_u64().filter(|&n| n > 0).map(|n| n.to_string()))
        })
    {
        if task_pending_cl_str(task).as_deref() != Some(rec_pending.as_str()) {
            return Err("receipt_pending_cl_mismatch");
        }
    }
    let task_snap = task
        .body
        .get("snapshot_hash")
        .and_then(Value::as_str)
        .and_then(trim_non_empty)
        .or_else(|| task.body.pointer("/diff_result/result_snapshot_hash").and_then(Value::as_str).and_then(trim_non_empty))
        .or_else(|| task.body.pointer("/fast_track_approval/snapshot_hash").and_then(Value::as_str).and_then(trim_non_empty));
    let rec_snap = obj.get("snapshot_hash").and_then(Value::as_str).and_then(trim_non_empty);
    if task_snap.is_some() && task_snap != rec_snap {
        return Err("receipt_snapshot_mismatch");
    }
    let mut changed_files = Vec::new();
    if let Some(arr) = obj
        .get("changed_files")
        .or_else(|| obj.get("files"))
        .and_then(Value::as_array)
    {
        for raw in arr.iter().filter_map(Value::as_str).filter_map(trim_non_empty) {
            if is_fast_path_shared_boundary_path(raw, scope_repos) {
                return Err(if path_has_wildcard_or_unsafe(raw) {
                    "wildcard_or_unsafe_receipt_file"
                } else {
                    "receipt_touches_shared_boundary"
                });
            }
            changed_files.push(normalize_fast_path_rel(raw, scope_repos));
        }
    }
    Ok(WorkerVerifyReceipt {
        receipt_sha256: raw_sha.to_string(),
        base_rev,
        verified_at_ms,
        changed_files,
    })
}

fn is_fast_path_candidate_preeligible(task: &Node, now_ms: i64, cfg: &FlywheelConfig) -> bool {
    let Ok(receipt) = validate_worker_verify_receipt(task, now_ms, &cfg.scope_repos) else {
        return false;
    };
    if !receipt.changed_files.is_empty() {
        return true;
    }
    let scopes = extract_task_scopes(task);
    !scopes.is_empty()
        && scopes
            .iter()
            .all(|s| !is_fast_path_shared_boundary_path(s, &cfg.scope_repos))
}

fn task_wait_since_ms(task: &Node, now_ms: i64) -> Option<i64> {
    let first_pos = ["approved_at_ms", "stage_entered_ms", "updated_at_ms"]
        .into_iter()
        .find_map(|key| parse_pos_ts_ms(task.body.get(key)))
        .or_else(|| (task.updated_at > 0).then_some(task.updated_at))?;
    (first_pos <= now_ms).then_some(first_pos)
}

fn reserve_aged_low_prio_trailing_slot(
    picked: &mut [Node],
    candidates: &[Node],
    cap: usize,
    now_ms: i64,
    scope_repos: &[String],
) {
    let low_prio_floor = crate::triage::AUTO_SELF_TASK_MIN_PRIORITY;
    if cap < AGED_LOW_PRIO_MIN_BATCH_CAP
        || picked.len() != cap
        || candidates.len() <= cap
        || candidates.iter().any(|c| task_priority(c) <= 0)
        || picked.iter().any(|p| task_priority(p) >= low_prio_floor)
        || task_priority(&picked[cap - 1]) < 2
    {
        return;
    }

    let picked_ids: BTreeSet<&str> = picked.iter().map(|n| n.id.as_str()).collect();
    let prefix_scopes: Vec<Vec<String>> =
        picked[..cap - 1].iter().map(extract_task_scopes).collect();
    if prefix_scopes.iter().any(Vec::is_empty) {
        return;
    }
    let prefix_has_boundary = prefix_scopes.iter().any(|scopes| {
        scopes
            .iter()
            .any(|s| is_fast_path_shared_boundary_path(s, scope_repos))
    });

    let best = candidates
        .iter()
        .filter(|c| !picked_ids.contains(c.id.as_str()) && task_priority(c) >= low_prio_floor)
        .filter_map(|c| {
            let wait_since = task_wait_since_ms(c, now_ms)?;
            if now_ms.saturating_sub(wait_since) < AGED_LOW_PRIO_MIN_WAIT_MS {
                return None;
            }
            let scopes = extract_task_scopes(c);
            if prefix_scopes
                .iter()
                .any(|existing| scopes_overlap(&scopes, existing))
            {
                return None;
            }
            let cand_has_boundary = scopes
                .iter()
                .any(|s| is_fast_path_shared_boundary_path(s, scope_repos));
            let key = (
                !prefix_has_boundary && cand_has_boundary,
                wait_since,
                task_priority(c),
                c.id.as_str(),
            );
            Some((key, wait_since, c))
        })
        .min_by(|(ka, _, _), (kb, _, _)| ka.cmp(kb));

    let Some((_, aged_wait_since_ms, chosen)) = best else {
        return;
    };
    if task_wait_since_ms(&picked[cap - 1], now_ms)
        .is_some_and(|tail_wait_ms| tail_wait_ms <= aged_wait_since_ms)
    {
        return;
    }
    picked[cap - 1] = chosen.clone();
}

fn select_fast_path_or_batch(
    candidates: Vec<Node>,
    limit: Option<usize>,
    now_ms: i64,
    cfg: &FlywheelConfig,
) -> Vec<Node> {
    let Some(head_prio) = candidates.first().map(task_priority) else {
        return Vec::new();
    };
    if candidates.iter().any(|c| {
        task_priority(c) == head_prio && is_fast_path_candidate_preeligible(c, now_ms, cfg)
    }) {
        let fast_only: Vec<Node> = candidates
            .into_iter()
            .filter(|c| {
                task_priority(c) == head_prio && is_fast_path_candidate_preeligible(c, now_ms, cfg)
            })
            .collect();
        return select_scope_disjoint_batch(fast_only, limit);
    }
    let Some(cap) = limit.filter(|&c| c >= AGED_LOW_PRIO_MIN_BATCH_CAP) else {
        return select_scope_disjoint_batch(candidates, limit);
    };
    if candidates.len() <= cap
        || candidates.iter().any(|c| task_priority(c) <= 0)
        || !candidates
            .iter()
            .any(|c| task_priority(c) >= crate::triage::AUTO_SELF_TASK_MIN_PRIORITY)
    {
        return select_scope_disjoint_batch(candidates, limit);
    }
    let mut picked = select_scope_disjoint_batch(candidates.clone(), limit);
    reserve_aged_low_prio_trailing_slot(&mut picked, &candidates, cap, now_ms, &cfg.scope_repos);
    picked
}

fn has_rustc_error_code(low: &str) -> bool {
    let mut rest = low;
    while let Some(idx) = rest.find("error[e") {
        let after = &rest[idx + "error[e".len()..];
        let bytes = after.as_bytes();
        if bytes.len() >= 5 && bytes[..4].iter().all(u8::is_ascii_digit) && bytes[4] == b']' {
            return true;
        }
        rest = after;
    }
    false
}

fn has_deterministic_failure_marker(low: &str) -> bool {
    const MARKERS: &[&str] = &[
        "test result: failed",
        "error: could not compile",
        "aborting due to",
        "clippy::",
        "assertion failed",
        "assertion `left == right` failed",
        "panicked at",
        "<<<<<<<",
        "conflict (",
        "conflict markers",
        "merge conflict in",
        "[oss-denylist]",
    ];
    MARKERS.iter().any(|m| low.contains(m)) || has_rustc_error_code(low)
}

fn contains_ascii_word(low: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = low[start..].find(word) {
        let idx = start + rel;
        let end = idx + word.len();
        let prev_ok =
            idx == 0 || !matches!(low.as_bytes()[idx - 1], b'a'..=b'z' | b'0'..=b'9' | b'_');
        let next_ok =
            end == low.len() || !matches!(low.as_bytes()[end], b'a'..=b'z' | b'0'..=b'9' | b'_');
        if prev_ok && next_ok {
            return true;
        }
        start = end;
    }
    false
}

/// Returns `true` for strictly transient OS/lock/transport errors (e.g. `ETXTBSY`, `EAGAIN`,
/// `ESTALE`, lock contention) eligible for one bounded retry before peeling. Fails closed whenever
/// real compile, lint, test, or merge-conflict markers are present.
pub(super) fn is_transient_infra_error(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    if has_deterministic_failure_marker(&low) {
        return false;
    }
    const PHRASES: &[&str] = &[
        "resource temporarily unavailable",
        "(os error 11)",
        "stale file handle",
        "(os error 116)",
        "failed to acquire lock",
        "could not acquire lock",
        "unable to acquire lock",
        "cannot lock ref",
        "index.lock",
        "another git process seems to be running",
        "database is locked",
        "timed out waiting for lock",
        "timed out acquiring lock",
        "waiting for file lock",
        "connection reset by peer",
        "connection refused",
        "service unavailable",
        "temporarily unavailable",
    ];
    crate::shift_left::is_exec_file_busy(&low)
        || PHRASES.iter().any(|p| low.contains(p))
        || contains_ascii_word(&low, "eagain")
        || contains_ascii_word(&low, "ewouldblock")
        || contains_ascii_word(&low, "estale")
}

/// Returns `true` for stale-base or stale-working-copy errors eligible for one clean reset/rebase
/// onto `@HEAD` before peeling. Fails closed on real compile, lint, test, or conflict markers.
pub(super) fn is_stale_base_error(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    if has_deterministic_failure_marker(&low) {
        return false;
    }
    const PHRASES: &[&str] = &[
        "the working copy is stale",
        "stale working copy",
        "stale base",
        "base revision is stale",
        "update-stale",
        "out of date with head",
        "not at head",
        "non-fast-forward",
        "concurrent modification",
    ];
    PHRASES.iter().any(|p| low.contains(p))
}

fn is_retryable_transient_error(msg: &str) -> bool {
    !msg.contains(TRANSIENT_RETRY_EXHAUSTED_NOTE)
        && (is_transient_infra_error(msg) || is_stale_base_error(msg))
}

pub(super) fn annotate_transient_retry_exhausted(err: String) -> String {
    if err.contains(TRANSIENT_RETRY_EXHAUSTED_NOTE) {
        err
    } else {
        format!("{err} {TRANSIENT_RETRY_EXHAUSTED_NOTE}")
    }
}

/// Orders and optionally caps priority-sorted ready candidates while strictly preserving priority
/// tiers: within each tier, candidates whose `file_scopes` are disjoint from already-picked batch
/// members come first (in original FIFO order), followed by overlapping candidates from the same
/// tier before advancing to any lower-priority tier.
fn select_scope_disjoint_batch(candidates: Vec<Node>, limit: Option<usize>) -> Vec<Node> {
    let cap = limit.unwrap_or(candidates.len());
    if cap == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let mut picked: Vec<Node> = Vec::with_capacity(candidates.len().min(cap));
    let mut picked_scopes: Vec<Vec<String>> = Vec::with_capacity(candidates.len().min(cap));
    let mut iter = candidates.into_iter().peekable();
    while picked.len() < cap {
        let Some(tier_prio) = iter.peek().map(task_priority) else {
            break;
        };
        let mut overlapping: Vec<(Node, Vec<String>)> = Vec::new();
        while iter.peek().is_some_and(|n| task_priority(n) == tier_prio) {
            if picked.len() >= cap {
                break;
            }
            let Some(cand) = iter.next() else {
                break;
            };
            let scopes = extract_task_scopes(&cand);
            if picked_scopes
                .iter()
                .any(|existing| scopes_overlap(&scopes, existing))
            {
                overlapping.push((cand, scopes));
            } else {
                picked_scopes.push(scopes);
                picked.push(cand);
            }
        }
        for (cand, scopes) in overlapping {
            if picked.len() >= cap {
                break;
            }
            picked_scopes.push(scopes);
            picked.push(cand);
        }
    }
    picked
}

fn task_priority(task: &Node) -> i64 {
    task.body
        .get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(2)
}

fn partition_timeout_shrink(
    stacked: &mut Vec<StackedCandidate>,
    keep_len: usize,
    prior_baseline_red: Option<&BaselineRedDiagnostic>,
) -> Vec<String> {
    if let Some(diag) = prior_baseline_red {
        let fresh_count = stacked
            .iter()
            .filter(|s| !diag.is_deferred(&s.task))
            .count();
        if fresh_count > 0 && fresh_count < stacked.len() {
            let mut retained = Vec::with_capacity(fresh_count);
            let mut shed = Vec::with_capacity(stacked.len() - fresh_count);
            for item in stacked.drain(..) {
                if diag.is_deferred(&item.task) {
                    shed.push(item.task.id);
                } else {
                    retained.push(item);
                }
            }
            *stacked = retained;
            return shed;
        }
    }
    let keep = keep_len.clamp(1, stacked.len() - 1);
    stacked.drain(keep..).map(|s| s.task.id).collect()
}

pub(super) fn classify_stack_tier(
    workspace_root: Option<&Path>,
    touched_files: &[String],
    cfg: &FlywheelConfig,
) -> BatchTier {
    let repo_files: Vec<RepoChangedFile> = touched_files
        .iter()
        .map(|p| RepoChangedFile {
            path: p.clone(),
            is_deletion: false,
        })
        .collect();
    let plugin_roots: Vec<&str> = cfg
        .promotion
        .plugin_roots
        .iter()
        .map(String::as_str)
        .collect();
    classify_batch_tier(workspace_root, &repo_files, &plugin_roots)
}

fn prefix_tier_differs_from_failure(
    prep: &IntegrationPrepReceipt,
    prefix: &[StackedCandidate],
    failure: &VerifyFailureCtx,
    cfg: &FlywheelConfig,
) -> bool {
    let prefix_files = collect_touched_files(prefix);
    let prefix_scope = classify_presubmit_scope(&prefix_files);
    if failure.scope.needs_ui_budget_check && !prefix_scope.needs_ui_budget_check {
        return true;
    }
    let ws_override =
        (!prep.workspace_root.as_os_str().is_empty()).then_some(prep.workspace_root.as_path());
    classify_stack_tier(ws_override, &prefix_files, cfg)
        != classify_stack_tier(ws_override, &failure.touched_files, cfg)
        || classify_stack_tier(None, &prefix_files, cfg)
            != classify_stack_tier(None, &failure.touched_files, cfg)
}

fn candidate_effective_scopes(item: &StackedCandidate) -> Vec<String> {
    let mut set = BTreeSet::new();
    for f in &item.changed_files {
        if let Some(trimmed) = trim_non_empty(f) {
            set.insert(trimmed.to_string());
        }
    }
    for scope in extract_task_scopes(&item.task) {
        if let Some(trimmed) = trim_non_empty(&scope) {
            set.insert(trimmed.to_string());
        }
    }
    set.into_iter().collect()
}

fn collect_touched_files(stacked: &[StackedCandidate]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in stacked {
        let mut saw_changed = false;
        for f in &item.changed_files {
            if let Some(trimmed) = trim_non_empty(f) {
                set.insert(trimmed.to_string());
                saw_changed = true;
            }
        }
        if !saw_changed {
            for scope in extract_task_scopes(&item.task) {
                if let Some(trimmed) = trim_non_empty(&scope) {
                    set.insert(trimmed.to_string());
                }
            }
        }
    }
    set.into_iter().collect()
}

fn compute_overlap_ms(
    prep_start_ms: i64,
    active_promote: Option<&ActivePromoteBatch>,
    promote_still_active: bool,
    last_promote_ended_at_ms: i64,
    now_ms: i64,
) -> u64 {
    match active_promote {
        Some(ap) => {
            let end_ms = if promote_still_active || last_promote_ended_at_ms < ap.started_at_ms {
                now_ms
            } else {
                now_ms.min(last_promote_ended_at_ms)
            };
            end_ms.saturating_sub(prep_start_ms.max(ap.started_at_ms)).max(0) as u64
        }
        None => 0,
    }
}

/// Helper used by `PromoteTrain::run_promote_once` to clear `active_promote` when leaving Lane 2.
pub(crate) struct ActivePromoteGuard {
    slot: Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
    ended_at_ms: Arc<AtomicI64>,
    store: Arc<dyn StoreBackend>,
}

impl ActivePromoteGuard {
    pub fn set(
        slot: &Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
        ended_at_ms: &Arc<AtomicI64>,
        store: &Arc<dyn StoreBackend>,
        batch: ActivePromoteBatch,
    ) -> Self {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(batch);
        }
        Self {
            slot: Arc::clone(slot),
            ended_at_ms: Arc::clone(ended_at_ms),
            store: Arc::clone(store),
        }
    }
}

impl Drop for ActivePromoteGuard {
    fn drop(&mut self) {
        self.ended_at_ms.store(self.store.now_ms(), Ordering::Release);
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
#[path = "merge_train_test.rs"]
mod tests;
