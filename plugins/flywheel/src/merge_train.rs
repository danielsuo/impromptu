use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use impromptu_store::{CommitError, CommitOp, Node, Precondition, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::config::FlywheelConfig;
use crate::landing_gate::is_done_status;
use crate::promote_train::{
    build_submit_rebound_patch, classify_batch_tier, classify_presubmit_scope,
    compute_merge_train_backoff_ms, extract_task_scopes, scopes_overlap, task_has_submitted_field,
    task_pending_cl_str, task_status, task_submitted_cl_num, truncate_cached_failure_error,
    BatchTier, BoxFuture, MergeTrainState, PreSubmitCheckScope, PromoteCmdError, PromoteTrain,
    SubmitOutcome, SubmitRunReport, EVENT_TRACE_PROMOTE_TRAIN,
};
use crate::ui_assets::RepoChangedFile;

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
pub const EVENT_BATCH_SUBMITTED: &str = "flywheel.batch.submitted";
pub const EVENT_BATCH_PROMOTED: &str = "flywheel.batch.promoted";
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
/// exact subcommand timeout label before the coordinator aborts a non-responsive `ops` future.
const OP_TIMEOUT_GRACE: Duration = Duration::from_millis(250);
/// Maximum number of non-head P0 candidates probed solo when clean `base_rev` is red on a
/// multi-candidate batch.
const MAX_P0_SOLO_REPAIR_PROBES: usize = 4;
/// Maximum `BaselineAdvanced` re-verify cycles without shrinking the stack before deferring via
/// `PipelineError::TempFail` (avoiding false peels and global `consecutive_errors` backoff).
const MAX_BASELINE_ADVANCE_RETRIES: u8 = 2;

tokio::task_local! {
    static OP_DEADLINE: Instant;
}

pub(super) fn clamp_to_op_deadline(default: Duration) -> Duration {
    OP_DEADLINE
        .try_with(|dl| default.min(dl.saturating_duration_since(Instant::now())))
        .unwrap_or(default)
}

pub(crate) fn verify_phase_budget(cfg: &FlywheelConfig) -> Duration {
    let per_verify = cfg.landing.effective_verify_timeout_secs();
    let scaled = per_verify.saturating_mul(VERIFY_PHASE_BUDGET_MULTIPLIER);
    Duration::from_secs(scaled.min(MAX_VERIFY_PHASE_BUDGET_SECS.max(per_verify)))
}

pub(crate) fn active_prep_lease_ms(cfg: &FlywheelConfig, phase: &str) -> i64 {
    let submit_s = cfg.landing.submit_timeout_secs.max(1);
    let max_batch = cfg
        .landing
        .effective_max_batch_size()
        .unwrap_or(8)
        .clamp(2, 32) as u64;
    let secs = match phase {
        PHASE_VERIFYING => verify_phase_budget(cfg).as_secs().saturating_add(submit_s),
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
    Duration::from_secs(verify_phase_budget(cfg).as_secs().saturating_add(extra))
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

fn is_prep_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        i32::try_from(pid)
            .ok()
            .is_some_and(impromptu_core::child::is_pid_alive)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

async fn run_with_op_deadline<T>(budget: Duration, fut: impl Future<Output = T>) -> Result<T, ()> {
    let deadline = Instant::now() + budget;
    tokio::time::timeout(
        budget.saturating_add(OP_TIMEOUT_GRACE),
        OP_DEADLINE.scope(deadline, fut),
    )
    .await
    .map_err(|_| ())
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

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        stacked: &'a [&'a Node],
        touched_files: &'a [String],
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>>;
}

struct VerifyFailureCtx {
    failing_check: String,
    reason: String,
    base_rev: Option<u64>,
    touched_files: Vec<String>,
    scope: PreSubmitCheckScope,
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

#[derive(Clone, Debug)]
enum BisectOutcome {
    Isolated {
        culprit_idx: usize,
        reason: String,
    },
    BaselineRed {
        base_rev: Option<u64>,
        failing_check: String,
        error: String,
    },
    /// Clean `base_rev` advanced past the failing revision and the candidate no longer fails the
    /// gate on that newer revision; reuse any already-stacked `verified` prefix `(prep, prefix,
    /// next_idx)` in place (or rebuild onto `base_rev`) and re-verify under a bounded retry cap.
    BaselineAdvanced {
        base_rev: Option<u64>,
        verified: Option<(IntegrationPrepReceipt, Vec<StackedCandidate>, usize)>,
    },
    /// A multi-task bisection prefix timed out; shrink the batch to `stacked[..keep_len]` and
    /// defer the trimmed tail cleanly without marking it as a failure.
    PrefixTimedOut {
        keep_len: usize,
        error: String,
    },
    /// Cumulative `verifying` phase wall-clock budget expired mid-bisection.
    PhaseTimedOut {
        error: String,
    },
    TempFail {
        error: String,
    },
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
    report: SubmitRunReport,
    peeled_conflicts: usize,
    isolated_commit_err: Option<String>,
    exact_stack_files: std::sync::Mutex<BTreeMap<String, Vec<String>>>,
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
            report: SubmitRunReport::default(),
            peeled_conflicts: 0,
            isolated_commit_err: None,
            exact_stack_files: std::sync::Mutex::new(BTreeMap::new()),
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
                let mut capped = ready_candidates;
                if let Some(limit) = cfg.landing.effective_max_batch_size() {
                    capped.truncate(limit);
                }
                (capped, false)
            }
        };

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

    fn store(&self) -> &Store {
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
        let lease_ms = active_prep_lease_ms(cfg, &active.phase);
        let idle_lease_ms = active_prep_idle_lease_ms(cfg);
        let age_ms = now_ms.saturating_sub(active.started_at_ms);
        let last_touch_ms = state.updated_at_ms.max(active.started_at_ms);
        let idle_ms = now_ms.saturating_sub(last_touch_ms);
        let lease_expired = age_ms >= lease_ms || idle_ms >= idle_lease_ms;
        let dead_owner = active.pid != std::process::id() && !is_prep_pid_alive(active.pid);
        if !lease_expired && !dead_owner {
            return Ok(PrepLeaseStatus::ActiveLeaseHeld);
        }

        let stale = state.active_prep.take().expect("active_prep checked Some");
        let reason = if lease_expired {
            REASON_PREP_LEASE_EXPIRED
        } else {
            REASON_PREP_OWNER_DEAD
        };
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
                "age_ms": age_ms,
                "idle_ms": idle_ms,
                "lease_ms": lease_ms,
                "idle_lease_ms": idle_lease_ms,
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
    ) -> Result<StackCandidateOutcome, PipelineError> {
        let default = Duration::from_secs(bctx.cfg.landing.submit_timeout_secs.max(1));
        let Some(budget) = bctx.remaining_op_budget(default) else {
            return Ok(StackCandidateOutcome::TempFail {
                error: bctx.verify_budget_exhausted_msg(),
            });
        };
        let (res, exact) = shell::capture_stack_files_exact(run_with_op_deadline(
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
                    if exact && !changed_files.is_empty() =>
                {
                    map.insert(task.id.clone(), changed_files.clone());
                }
                _ => {
                    map.remove(&task.id);
                }
            }
        }
        match res {
            Ok(res) => res.map_err(PipelineError::Fatal),
            Err(()) => Ok(StackCandidateOutcome::TempFail {
                error: format!(
                    "integration_stack timed out after {}s",
                    timeout_secs_label(budget)
                ),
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
        only_check: Option<&str>,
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
            match only_check {
                Some(check) => {
                    self.ops
                        .verify_stack_check(prep, stacked, scope, touched_files, check, bctx.cfg)
                        .await
                }
                None => {
                    self.ops
                        .verify_merged_stack(prep, stacked, scope, touched_files, bctx.cfg)
                        .await
                }
            }
        });
        match run_with_op_deadline(budget, fut).await {
            Ok(res) => res.map_err(PipelineError::Fatal),
            Err(()) => {
                let target = only_check.unwrap_or("pre-submit verification");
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
        if !preserve_red {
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
        !task_has_submitted_field(t)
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
        let mut ready = self.filter_ready_candidates(&tasks, now_ms);
        if let Some(limit) = cfg.landing.effective_max_batch_size() {
            ready.truncate(limit);
        }
        Ok(ready)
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

        // 3. Combined parallel pre-submit verification + binary search culprit peeling.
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
        self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
            .await?;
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
            self.verify_and_peel(bctx, &mut prep_receipt, &mut stacked)
                .await?;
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
        match self
            .call_check_head_and_rebase(
                prep_receipt.base_rev,
                &stacked_refs,
                &touched_before_rebase,
                &prep_receipt,
                cfg,
            )
            .await?
        {
            HeadRebaseOutcome::FastForward { head_rev } => {
                if head_rev > 0 && prep_receipt.base_rev.is_none_or(|b| head_rev > b) {
                    prep_receipt.base_rev = Some(head_rev);
                }
            }
            HeadRebaseOutcome::RebasedCleanNoOverlap { head_rev, .. } => {
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
            }
            HeadRebaseOutcome::RebasedNeedsReverify { head_rev, .. } => {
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
        if self.train.is_submit_paused().unwrap_or(false) {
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
                            match run_with_op_deadline(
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
                            }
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
        let prep_receipt = self.prepare_workspace(bctx, base).await?;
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
        self.stack_candidates_onto(bctx, &prep_receipt, &mut stacked, candidates)
            .await?;
        Ok((prep_receipt, stacked))
    }

    async fn stack_candidates_onto(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep_receipt: &IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        candidates: Vec<Node>,
    ) -> Result<(), PipelineError> {
        for cand in candidates {
            match self.call_try_stack(bctx, &cand, prep_receipt).await? {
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
        }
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
    /// or incrementing `consecutive_errors`: puts `stacked[0]` on bounded per-candidate `TempFail`
    /// cooldown (so a persistently wedged head candidate cannot starve siblings) and leaves
    /// `stacked[1..]` untouched in `status:approved` (`report.deferred`) for immediate next-tick
    /// assembly.
    fn defer_on_verify_phase_exhausted(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        stacked: &mut Vec<StackedCandidate>,
        error: &str,
    ) {
        if stacked.is_empty() {
            return;
        }
        let fallback = bctx.verify_budget_exhausted_msg();
        let raw = trim_non_empty(error).unwrap_or(&fallback);
        let bounded = truncate_cached_failure_error(raw);
        let mut iter = stacked.drain(..);
        let head = iter.next().expect("stacked checked non-empty");
        let head_id = head.task.id.clone();
        self.apply_outcome_isolated(
            bctx,
            &head.task,
            SubmitOutcome::TempFail {
                error: bounded.clone(),
            },
            "verify_phase_timeout",
        );
        let mut deferred_ids = Vec::new();
        for item in iter {
            let id = item.task.id;
            if !bctx.report.deferred.iter().any(|existing| existing == &id) {
                bctx.report.deferred.push(id.clone());
            }
            deferred_ids.push(id);
        }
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
                self.defer_on_verify_phase_exhausted(bctx, stacked, &e);
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        if !stacked.is_empty() {
            self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
        }
        Ok(())
    }

    /// If a brand-new P0 candidate became ready while a strictly lower-priority (`> 0`) stack
    /// failed verification, switches straight to the P0 head candidate instead of delaying P0
    /// (such as a baseline repair) behind multi-step lower-priority bisection.
    async fn try_preempt_failed_verify_with_p0(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
    ) -> Result<bool, PipelineError> {
        if bctx.verify_phase_exhausted() || stacked.iter().any(|s| task_priority(&s.task) <= 0) {
            return Ok(false);
        }
        let now_ms = self.store().now_ms();
        let current_ids: BTreeSet<&str> = stacked.iter().map(|s| s.task.id.as_str()).collect();
        let p0_ready: Vec<Node> = self
            .load_ready_candidates(bctx.cfg, now_ms)?
            .into_iter()
            .filter(|t| {
                task_priority(t) <= 0
                    && !current_ids.contains(t.id.as_str())
                    && !bctx.prior_baseline_red.as_ref().is_some_and(|d| d.is_deferred(t))
            })
            .take(1)
            .collect();
        if p0_ready.is_empty() {
            return Ok(false);
        }
        let prepared = self.prepare_candidates_disjoint(bctx, p0_ready).await?;
        if prepared.is_empty() {
            return Ok(false);
        }
        let (new_prep, new_stacked) = self
            .assemble_speculative_stack(
                bctx,
                PrepareBase::Head {
                    min_rev: prep.base_rev,
                },
                prepared,
                true,
            )
            .await?;
        if new_stacked.is_empty() {
            return Ok(false);
        }
        bctx.baseline_recovery = true;
        *prep = new_prep;
        *stacked = new_stacked;
        self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
        Ok(true)
    }

    /// When a multi-task stack hits `BaselineRed` on `failing_check`, checks whether any non-head
    /// P0 (or fresh `!is_deferred` under an active `baseline_red`) candidate in `stacked[1..]`
    /// heals `failing_check` solo on clean `base_rev`.
    async fn try_rescue_stacked_p0_repair(
        &self,
        bctx: &BatchRunCtx<'_>,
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
            let solo = match self.call_try_stack(bctx, &cand.task, &solo_prep).await? {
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
                    Some(failing_check),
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

    async fn verify_and_peel(
        &self,
        bctx: &mut BatchRunCtx<'_>,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
    ) -> Result<(), PipelineError> {
        let cfg = bctx.cfg;
        bctx.stack_verified = false;
        let mut baseline_advance_retries: u8 = 0;
        let mut mid_verify_p0_preempted = false;
        let mut rescued_p0_solo = false;
        while !stacked.is_empty() {
            if bctx.verify_phase_exhausted() {
                let msg = bctx.verify_budget_exhausted_msg();
                self.defer_on_verify_phase_exhausted(bctx, stacked, &msg);
                return Ok(());
            }
            let touched = collect_touched_files(stacked);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
            match self
                .call_verify_stack(bctx, prep, &refs, &scope, &touched, None)
                .await?
            {
                VerifyStackOutcome::Passed { .. } => {
                    bctx.stack_verified = true;
                    return Ok(());
                }
                VerifyStackOutcome::TempFail { error, timed_out } => {
                    if timed_out && stacked.len() > 1 {
                        if bctx.verify_phase_exhausted() {
                            self.defer_on_verify_phase_exhausted(bctx, stacked, &error);
                            return Ok(());
                        }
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
                    if !mid_verify_p0_preempted {
                        mid_verify_p0_preempted = true;
                        if self
                            .try_preempt_failed_verify_with_p0(bctx, prep, stacked)
                            .await?
                        {
                            continue;
                        }
                    }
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
                    // Binary-search culprit isolation on prefixes `stacked[..=mid]`, probing clean
                    // `base_rev` before peeling index `0` (including single-task batches).
                    let bisect_outcome = match self
                        .binary_isolate_culprit(bctx, prep, stacked, initial, cfg)
                        .await
                    {
                        Ok(o) => o,
                        Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                            BisectOutcome::PhaseTimedOut { error: e }
                        }
                        Err(e) => return Err(e),
                    };
                    let (culprit_idx, culprit_msg) = match bisect_outcome {
                        BisectOutcome::Isolated {
                            culprit_idx,
                            reason,
                        } => (culprit_idx, reason),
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
                                    rescued_p0_solo = true;
                                    bctx.baseline_recovery = true;
                                    *prep = solo_prep;
                                    *stacked = vec![solo];
                                    self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                                    continue;
                                }
                            }
                            let mut current_ids: Vec<String> =
                                stacked.drain(..).map(|item| item.task.id).collect();
                            if bctx
                                .prior_baseline_red
                                .as_ref()
                                .filter(|d| d.base_rev == base_rev)
                                .is_none()
                            {
                                for id in &bctx.report.deferred {
                                    if !current_ids.iter().any(|existing| existing == id) {
                                        current_ids.push(id.clone());
                                    }
                                }
                            }
                            let deferred_task_ids = self.merge_deferred_task_ids(
                                bctx.prior_baseline_red.as_ref(),
                                base_rev,
                                current_ids,
                                cfg,
                            );
                            let bounded = truncate_cached_failure_error(
                                trim_non_empty(&error).unwrap_or("baseline verification failed"),
                            );
                            bctx.report.baseline_red = Some(BaselineRedDiagnostic {
                                batch_id: bctx.batch_id,
                                base_rev,
                                failing_check,
                                error: bounded,
                                deferred_task_ids,
                                detected_at_ms: self.store().now_ms(),
                            });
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
                                self.defer_on_verify_phase_exhausted(bctx, stacked, &msg);
                                return Ok(());
                            }
                            baseline_advance_retries += 1;
                            let prev_len = stacked.len();
                            if let Some((vprep, mut vprefix, next_idx)) = verified {
                                let tail = stacked[next_idx..]
                                    .iter()
                                    .map(|s| s.task.clone())
                                    .collect();
                                self.stack_candidates_onto(bctx, &vprep, &mut vprefix, tail)
                                    .await?;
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
                                        self.defer_on_verify_phase_exhausted(bctx, stacked, &e);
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
                        BisectOutcome::PrefixTimedOut { keep_len, error } => {
                            if bctx.verify_phase_exhausted() {
                                self.defer_on_verify_phase_exhausted(bctx, stacked, &error);
                                return Ok(());
                            }
                            self.shrink_stack_after_verify_timeout(
                                bctx, prep, stacked, keep_len, &error,
                            )
                            .await?;
                            continue;
                        }
                        BisectOutcome::PhaseTimedOut { error } => {
                            self.defer_on_verify_phase_exhausted(bctx, stacked, &error);
                            return Ok(());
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
                        self.defer_on_verify_phase_exhausted(bctx, stacked, &msg);
                        return Ok(());
                    }
                    match self.rebuild_stack(bctx, prep.base_rev, stacked).await {
                        Ok((rebuilt_prep, rebuilt_stacked)) => {
                            *prep = rebuilt_prep;
                            *stacked = rebuilt_stacked;
                        }
                        Err(PipelineError::TempFail(e)) if bctx.verify_phase_exhausted() => {
                            self.defer_on_verify_phase_exhausted(bctx, stacked, &e);
                            return Ok(());
                        }
                        Err(e) => return Err(e),
                    }
                    if !stacked.is_empty() {
                        self.refresh_verifying_prep(bctx, prep.base_rev, stacked);
                    }
                }
            }
        }
        Ok(())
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
        let mut verify_failure = Some(initial);
        let mut bisect_floor = prep.base_rev;
        let mut latest_passed_base_rev: Option<u64> = None;
        let mut last_passed_prefix: Option<(IntegrationPrepReceipt, Vec<StackedCandidate>)> = None;

        while lo < hi {
            if bctx.verify_phase_exhausted() {
                return Ok(BisectOutcome::PhaseTimedOut {
                    error: bctx.verify_budget_exhausted_msg(),
                });
            }
            last_passed_prefix = None;
            let mid = lo + (hi - lo) / 2;
            let prefix = &stacked[..=mid];
            let sub_prep = self
                .prepare_workspace(bctx, PrepareBase::AtLeast(bisect_floor))
                .await?;
            bisect_floor = bisect_floor.max(sub_prep.base_rev);
            self.refresh_verifying_prep(bctx, sub_prep.base_rev.or(prep.base_rev), stacked);
            let mut sub_kept = Vec::with_capacity(prefix.len());
            for (i, item) in prefix.iter().enumerate() {
                match self.call_try_stack(bctx, &item.task, &sub_prep).await? {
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
                        sub_kept.clear();
                        break;
                    }
                    StackCandidateOutcome::AlreadySubmitted { .. } => {}
                    StackCandidateOutcome::TempFail { error } => {
                        if bctx.verify_phase_exhausted() {
                            return Ok(BisectOutcome::PhaseTimedOut { error });
                        }
                        return Ok(BisectOutcome::TempFail { error });
                    }
                }
            }
            if sub_kept.is_empty() {
                continue;
            }
            let touched = collect_touched_files(&sub_kept);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = sub_kept.iter().map(|s| &s.task).collect();
            match self
                .call_verify_stack(
                    bctx,
                    &sub_prep,
                    &refs,
                    &scope,
                    &touched,
                    Some(&target_check),
                )
                .await?
            {
                VerifyStackOutcome::Passed { .. } => {
                    latest_passed_base_rev = latest_passed_base_rev.max(sub_prep.base_rev);
                    last_passed_prefix = Some((sub_prep, sub_kept));
                    lo = mid + 1;
                }
                VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                } => {
                    culprit_msg =
                        format!("isolated by batch bisection (`{failing_check}`): {error}");
                    verify_failure = Some(VerifyFailureCtx {
                        failing_check,
                        reason: culprit_msg.clone(),
                        base_rev: sub_prep.base_rev,
                        touched_files: touched,
                        scope,
                    });
                    hi = mid;
                }
                VerifyStackOutcome::TempFail { error, timed_out } => {
                    if timed_out && bctx.verify_phase_exhausted() {
                        return Ok(BisectOutcome::PhaseTimedOut { error });
                    }
                    if timed_out && sub_kept.len() > 1 {
                        let keep_len = lo.max(prefix.len() / 2);
                        return Ok(BisectOutcome::PrefixTimedOut { keep_len, error });
                    }
                    return Ok(BisectOutcome::TempFail { error });
                }
            }
        }
        if lo == 0 {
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
        Ok(BisectOutcome::Isolated {
            culprit_idx: lo,
            reason: culprit_msg,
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
                error: bctx.verify_budget_exhausted_msg(),
            });
        }
        let candidate = &stacked[culprit_idx];
        let base_prep = self
            .prepare_workspace(bctx, PrepareBase::AtLeast(failure.base_rev))
            .await
            .map_err(|err| {
                let wrap = |msg: String| {
                    format!(
                        "failed preparing clean base_rev {} to verify `{}` before peeling `{}`: {msg}",
                        format_base_rev(failure.base_rev),
                        failure.failing_check,
                        candidate.task.id
                    )
                };
                match err {
                    PipelineError::TempFail(msg) => PipelineError::TempFail(wrap(msg)),
                    PipelineError::Fatal(msg) => PipelineError::Fatal(wrap(msg)),
                }
            })?;
        self.refresh_verifying_prep(bctx, base_prep.base_rev.or(failure.base_rev), stacked);
        let base_rev_label = format_base_rev(base_prep.base_rev);
        let outcome = self
            .call_verify_stack(
                bctx,
                &base_prep,
                &[],
                &failure.scope,
                &failure.touched_files,
                Some(&failure.failing_check),
            )
            .await
            .map_err(|err| match err {
                PipelineError::TempFail(msg) => PipelineError::TempFail(msg),
                PipelineError::Fatal(msg) => PipelineError::Fatal(format!(
                    "failed verifying `{}` on clean base_rev {base_rev_label} before peeling `{}`: {msg}",
                    failure.failing_check, candidate.task.id
                )),
            })?;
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
                Ok(BisectOutcome::PhaseTimedOut {
                    error: format!(
                        "clean base_rev {base_rev_label} check `{}` timed out: {error}",
                        failure.failing_check
                    ),
                })
            }
            VerifyStackOutcome::TempFail { error, .. } => Ok(BisectOutcome::TempFail {
                error: format!(
                    "clean base_rev {base_rev_label} check `{}` transiently failed: {error}",
                    failure.failing_check
                ),
            }),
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
                error: bctx.verify_budget_exhausted_msg(),
            });
        }
        for (i, item) in to_stack.iter().enumerate() {
            let is_target = i + 1 == to_stack.len();
            match self.call_try_stack(bctx, &item.task, base_prep).await? {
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
                        }
                    } else {
                        BisectOutcome::BaselineAdvanced {
                            base_rev: base_prep.base_rev,
                            verified: None,
                        }
                    });
                }
                StackCandidateOutcome::TempFail { error } => {
                    if bctx.verify_phase_exhausted() {
                        return Ok(BisectOutcome::PhaseTimedOut { error });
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
        match self
            .call_verify_stack(
                bctx,
                base_prep,
                &refs,
                &scope,
                &touched,
                Some(&failure.failing_check),
            )
            .await?
        {
            VerifyStackOutcome::Passed { .. } => Ok(BisectOutcome::BaselineAdvanced {
                base_rev: base_prep.base_rev,
                // Reuse in place only when no prefix item was skipped as AlreadySubmitted;
                // otherwise rebuild so `stack_candidates_onto` records its Submitted receipt.
                verified: (prefix.len() == culprit_idx + 1)
                    .then(|| (base_prep.clone(), prefix, culprit_idx + 1)),
            }),
            VerifyStackOutcome::Failed {
                failing_check,
                error,
            } if failing_check == failure.failing_check => Ok(BisectOutcome::Isolated {
                culprit_idx,
                reason: format!(
                    "pre-submit verification `{failing_check}` failed on base_rev {rev_label}: {error}"
                ),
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
                Ok(BisectOutcome::PhaseTimedOut { error })
            }
            VerifyStackOutcome::TempFail { error, timed_out } if timed_out && prefix.len() > 1 => {
                Ok(BisectOutcome::PrefixTimedOut {
                    keep_len: culprit_idx,
                    error,
                })
            }
            VerifyStackOutcome::TempFail { error, .. } => Ok(BisectOutcome::TempFail { error }),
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
            if !remaining.is_empty() && self.train.is_submit_paused().unwrap_or(false) {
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
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    break;
                };
                let item = remaining.remove(idx);
                let task = item.task;
                active_scopes.push((task.id.clone(), candidate_scopes));
                let runner = self.train.submit_runner_arc();
                let cfg_c = cfg.clone();
                join_set.spawn(async move {
                    let _permit = permit;
                    let outcome = runner.run_submit(&task, &cfg_c).await;
                    (task, outcome)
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
    store: Store,
}

impl ActivePromoteGuard {
    pub fn set(
        slot: &Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
        ended_at_ms: &Arc<AtomicI64>,
        store: &Store,
        batch: ActivePromoteBatch,
    ) -> Self {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(batch);
        }
        Self {
            slot: Arc::clone(slot),
            ended_at_ms: Arc::clone(ended_at_ms),
            store: store.clone(),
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
