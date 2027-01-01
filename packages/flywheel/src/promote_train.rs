//! Pipelined, double-buffered submit & coalesced promotion train for scoped flywheel tasks.
//!
//! Two independent async lanes operate concurrently without ever blocking each other:
//!
//! 1. **Submit lane (`SubmitLane`)**: Picks up `status:approved` flywheel tasks with `pending_cl`
//!    and no `submitted_cl`, runs optional `pre_submit_guard_cmd` + `submit_cmd` concurrently across
//!    disjoint `file_scopes` (up to `max_concurrent_submits`, serializing overlapping scopes), and
//!    records `submitted_cl` on the task immediately while keeping it `status:approved` for Batch K+1.
//! 2. **Promote lane (`PromoteLane`)**: Coalesces all `status:approved` flywheel tasks with
//!    `submitted_cl > last_promoted_rev` into one batch `(last_promoted_rev, target_rev]`, classifies
//!    the diff into [`BatchTier::DocsOnly`], [`BatchTier::UiOnly`], or [`BatchTier::Binary`], runs
//!    only the minimal required verify/promote path, bisects multi-CL failures to isolate culprits
//!    without dropping the passing prefix, and atomically closes every `submitted_cl <= target_rev`
//!    task to `status:done` (stamping `dev_verified` and emitting `task.promoted`).
//!
//! All rules stay strictly scoped to tasks matching [`FlywheelConfig::is_task_in_scope`].

use crate::channel::{
    collect_nodes_by_tag_with_exclusion, EDGE_ABOUT, EDGE_REPLIES_TO, FLYWHEEL_CHANNEL_TAG,
};
use crate::config::FlywheelConfig;
use crate::landing_gate::{
    extract_change_value_token, extract_exempt_resolution, extract_pending_token,
    extract_submitted_token, extract_task_created_ms, has_exempt_resolution, has_tag,
    is_done_status, is_exempt_from_landing_gate, parse_cl_number, select_change_field,
    task_touches_repo_code,
};
use crate::merge_train::{
    ActivePrepState, ActivePromoteBatch, ActivePromoteGuard, EVENT_BATCH_PROMOTED,
    IntegrationWorkspaceOps, MergeTrainCoordinator, ShellIntegrationWorkspaceOps,
};
use crate::proof_receipt::{
    policy_from_config, proof_cache_env_from_config, tasks_in_proof_scope, CheckSpec,
    CheckSuiteSpec, ProofBeginOutcome, ProofRunOutcome, ENV_PROOF_CACHE_DIR,
    ENV_PROOF_MAX_AGE_SECS,
};
use crate::scrub_flywheel_child_env;
use crate::shift_left::classify_promote_failure;
use crate::ui_assets::{
    RepoChangedFile, UiDiffClassification, classify_ui_only_diff_with_plugin_roots,
    is_non_runtime_doc_rel, is_ui_asset_rel_with_plugin_roots,
};
use crate::child::{CommandRunOutcome, run_command_pgid};
use impromptu_core::state::node_tag_entries_backend;
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Handle, Node, Precondition, StoreBackend, StoreBackendExt, format_state_node_id,
    is_human_principal, is_store_principal, next_node_id, normalize_tags, opt_trimmed_str,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

mod restart_verify;
pub use restart_verify::{
    ACTION_RESTART_ROLLBACK_DETECTED, ACTION_RESTART_VERIFICATION_PENDING,
    ACTION_SERVING_REV_ADVANCED, ACTION_SERVING_REV_DRIFT_CLAMPED,
    MAX_RESTART_VERIFY_TIMEOUT_SECS, MIN_RESTART_VERIFY_TIMEOUT_SECS, PendingRestartPromotion,
    RestartRollbackKind, RestartVerifyDecision, SERVING_REV_DRIFT_CACHE_TTL_MS, ServingRevAdvance,
    ServingRevDrift, ServingRevProbe, drift_alert_node_id, evaluate_pending_restart,
    evaluate_serving_rev_advance, evaluate_serving_rev_drift, parse_serving_rev_probe,
    receipt_pre_restart_boot_id, receipt_restart_pending, restart_verify_timeout_ms,
    rollback_alert_node_id, rollback_culprit_cl,
};
pub(crate) use restart_verify::{emit_deduped_lead_alert, plan_deduped_lead_alert};
use restart_verify::{
    MAX_SERVING_REV_PROBE_CMD_TIMEOUT_SECS, MIN_SERVING_REV_PROBE_CMD_TIMEOUT_SECS,
    ServingRevProbeCache,
};

pub const STATE_PROMOTE_TRAIN_KEY: &str = "flywheel.promote_train.state";
pub const STATE_MERGE_TRAIN_KEY: &str = "flywheel.merge_train.state";
pub const EVENT_TASK_PROMOTED: &str = "task.promoted";
pub const EVENT_TRACE_PROMOTE_TRAIN: &str = "trace.flywheel_promote_train";
pub const GATE_TEMPFAIL_EXIT_CODE: i32 = 75;
pub const DEFAULT_PRESUBMIT_CHECK_TIMEOUT_SECS: u64 = 30;
/// Maximum failed revisions retained per unpromoted window in [`PromoteTrainState::failed_revs`].
pub const MAX_TRACKED_FAILED_REVS: usize = 64;
/// Maximum UTF-8 byte length stored per entry in [`PromoteTrainState::failed_revs`] and
/// lane `last_error` checkpoints.
pub const MAX_CACHED_FAILURE_ERROR_BYTES: usize = 4096;
/// Maximum exponential error backoff cap (ms) for [`MergeTrainCoordinator::run_submit_once`].
pub const MAX_MERGE_TRAIN_BACKOFF_MS: u64 = 300_000;
/// Maximum in-step newer-`HEAD` fast-forward probes per [`PromoteTrain::run_promote_once`] call
/// (excluding one bounded post-bisect `HEAD` check when bisection executed at least one midpoint
/// probe and earlier probes exhausted this budget).
pub const MAX_HEAD_PROBES_PER_STEP: usize = 4;
pub const PROMOTER_STAGE_DIR_NAME: &str = "promoter";
pub const PROMOTER_BIN_DIR_NAME: &str = "bin";
pub const PROMOTER_UI_ASSETS_DIR_NAME: &str = "ui-assets";
pub const PROMOTER_VERIFIED_STAMP_FILENAME: &str = "dev_verified.json";
const LEAD_ACTOR_NODE_ID: &str = "agent:lead";
const LEAD_FORK_ACTOR_PREFIX: &str = "agent:lead-f-";
const LEAD_FORK_OF_TAG: &str = "fork_of:lead";
const LEAD_TURN_DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(500);
const MERGE_TRAIN_DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_MERGE_TRAIN_DRAIN_GRACE_SECS: u64 = 600;
const ACTION_BINARY_COOLDOWN_DEFERRED: &str = "binary_cooldown_deferred";
const ACTION_LEAD_TURN_DRAIN_STARTED: &str = "lead_turn_drain_started";
const ACTION_LEAD_TURN_DRAINED: &str = "lead_turn_drained";
const ACTION_LEAD_TURN_DRAIN_EXPIRED: &str = "lead_turn_drain_expired";
const ACTION_MERGE_TRAIN_DRAIN_STARTED: &str = "merge_train_drain_started";
const ACTION_MERGE_TRAIN_DRAINED: &str = "merge_train_drained";
const ACTION_MERGE_TRAIN_DRAIN_EXPIRED: &str = "merge_train_drain_expired";
const ACTION_SUBMIT_RECEIPT_SKIPPED: &str = "submit_receipt_skipped";
pub(crate) const EDGE_REQUESTS_CHANGES: &str = "requests_changes";

type DeferredBinaryKey = (u64, u64, Option<(u64, BatchTier)>);
const DIFF_RANGE_ERROR_RETRY_BACKOFF_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeferredBinaryCacheEntry {
    key: DeferredBinaryKey,
    cooldown_until_ms: i64,
    /// `None` when `diff_range` succeeded (cached for the full cooldown); `Some(ts)` when
    /// `diff_range` failed so retries back off without pinning transient `DocsOnly`/`UiOnly`
    /// batches for the entire binary cooldown.
    retry_after_ms: Option<i64>,
}
pub const PROMOTER_DEPLOY_LOCK_FILENAME: &str = ".promoter_deploy.lock";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Promotion execution tier mapped onto [`BatchTier`] semantics (`docs_only`, `ui_assets_only`, `full_binary`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromoteTier {
    DocsOnly,
    UiAssetsOnly,
    #[default]
    FullBinary,
}

impl PromoteTier {
    pub const fn from_flags(docs_only: bool, ui_assets_only: bool) -> Self {
        if docs_only {
            Self::DocsOnly
        } else if ui_assets_only {
            Self::UiAssetsOnly
        } else {
            Self::FullBinary
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DocsOnly => "docs_only",
            Self::UiAssetsOnly => "ui_assets_only",
            Self::FullBinary => "full_binary",
        }
    }

    pub const fn requires_binary_build(self) -> bool {
        matches!(self, Self::FullBinary)
    }
}

/// Computes the minimum embedded binary build revision required during promotion.
///
/// For [`PromoteTier::DocsOnly`] and [`PromoteTier::UiAssetsOnly`], an unchanged binary only needs
/// to be at least as fresh as `last_binary_affecting_rev` (never falsely failing because a newer
/// docs/UI CL has a higher CL number).
pub fn effective_min_binary_rev(
    tier: PromoteTier,
    requested_min_rev: Option<u64>,
    last_binary_affecting_rev: Option<u64>,
) -> Option<u64> {
    let req = requested_min_rev.filter(|&r| r > 0);
    if tier.requires_binary_build() {
        return req;
    }
    match (req, last_binary_affecting_rev.filter(|&r| r > 0)) {
        (Some(r), Some(bin)) => Some(r.min(bin)),
        (None, Some(bin)) => Some(bin),
        (req_only, None) => req_only,
    }
}

/// Isolated filesystem layout for the promoter (`<state_dir>/promoter/{bin,ui-assets,dev_verified.json,.promoter_deploy.lock}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromoterStagingLayout {
    pub root: std::path::PathBuf,
    pub bin_dir: std::path::PathBuf,
    pub ui_assets_dir: std::path::PathBuf,
    pub stamp_file: std::path::PathBuf,
    pub lock_file: std::path::PathBuf,
}

impl PromoterStagingLayout {
    pub fn for_state_dir(state_dir: &Path) -> Self {
        let root = state_dir.join(PROMOTER_STAGE_DIR_NAME);
        Self {
            bin_dir: root.join(PROMOTER_BIN_DIR_NAME),
            ui_assets_dir: root.join(PROMOTER_UI_ASSETS_DIR_NAME),
            stamp_file: root.join(PROMOTER_VERIFIED_STAMP_FILENAME),
            lock_file: root.join(PROMOTER_DEPLOY_LOCK_FILENAME),
            root,
        }
    }

    pub fn is_disjoint_from_worker(
        &self,
        worker_bin_dir: &Path,
        worker_stamp_file: &Path,
        worker_lock_file: &Path,
    ) -> bool {
        let same_or_nested = |a: &Path, b: &Path| a == b || a.starts_with(b) || b.starts_with(a);
        !same_or_nested(&self.bin_dir, worker_bin_dir)
            && self.stamp_file != worker_stamp_file
            && self.lock_file != worker_lock_file
            && !worker_stamp_file.starts_with(&self.root)
            && !worker_lock_file.starts_with(&self.root)
    }
}

/// Fast pre-submit verification scope derived from touched repository-relative paths.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreSubmitCheckScope {
    pub needs_ui_budget_check: bool,
    pub needs_doc_hygiene_check: bool,
    pub matched_paths: Vec<String>,
}

impl PreSubmitCheckScope {
    pub const fn needs_any(&self) -> bool {
        self.needs_ui_budget_check || self.needs_doc_hygiene_check
    }
}

fn is_ui_budget_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if file_name == "llms.txt"
        || file_name == "llms-full.txt"
        || lower.starts_with("clients/web/")
        || lower.starts_with("agent/ui/")
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("packages/") {
        if let Some((_plugin, sub)) = rest.split_once('/') {
            if sub.starts_with("ui/") {
                return true;
            }
        }
    }
    if file_name.starts_with("tsconfig") && file_name.ends_with(".json") {
        return true;
    }
    matches!(
        file_name.rsplit('.').next(),
        Some("css" | "ts" | "tsx" | "js" | "mjs" | "html")
    )
}

fn is_doc_hygiene_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    matches!(
        file_name.rsplit('.').next(),
        Some("md" | "txt" | "rst" | "orig" | "rej")
    ) || lower.starts_with("docs/")
        || lower.starts_with("specs/")
}

pub fn classify_presubmit_scope<S: AsRef<str>>(repo_rel_paths: &[S]) -> PreSubmitCheckScope {
    let mut scope = PreSubmitCheckScope::default();
    for raw in repo_rel_paths {
        let rel = raw
            .as_ref()
            .trim()
            .trim_start_matches("./")
            .trim_start_matches('/');
        if rel.is_empty() {
            continue;
        }
        let ui = is_ui_budget_path(rel);
        let doc = is_doc_hygiene_path(rel);
        if ui {
            scope.needs_ui_budget_check = true;
        }
        if doc {
            scope.needs_doc_hygiene_check = true;
        }
        if ui || doc {
            scope.matched_paths.push(rel.to_string());
        }
    }
    scope.matched_paths.sort();
    scope.matched_paths.dedup();
    scope
}

pub fn check_touched_doc_hygiene<S: AsRef<str>>(
    repo_root: &Path,
    repo_rel_paths: &[S],
) -> Result<(), Vec<String>> {
    let mut findings = Vec::new();
    for raw in repo_rel_paths {
        let rel = raw
            .as_ref()
            .trim()
            .trim_start_matches("./")
            .trim_start_matches('/');
        if rel.is_empty() || rel.split('/').any(|seg| seg == "..") {
            continue;
        }
        let lower = rel.to_ascii_lowercase();
        let full = repo_root.join(rel);
        if (lower.ends_with(".orig") || lower.ends_with(".rej")) && full.exists() {
            findings.push(format!("leftover merge artifact `{rel}`"));
            continue;
        }
        if lower.ends_with(".md") || lower.ends_with("llms.txt") {
            if let Ok(meta) = std::fs::metadata(&full) {
                if meta.is_file() && meta.len() == 0 {
                    findings.push(format!("0-byte documentation file `{rel}`"));
                }
            }
        }
    }
    if findings.is_empty() {
        Ok(())
    } else {
        Err(findings)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchTier {
    DocsOnly,
    UiOnly,
    Binary,
}

impl BatchTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DocsOnly => "docs_only",
            Self::UiOnly => "ui_only",
            Self::Binary => "binary",
        }
    }
}

/// Typed `outcome` discriminator emitted on [`EVENT_TRACE_PROMOTE_TRAIN`] payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromoteTraceOutcome {
    HeadFastForward,
    CanaryFailed,
    Rollback,
    BisectCulprit,
}

impl PromoteTraceOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HeadFastForward => "head_fast_forward",
            Self::CanaryFailed => "canary_failed",
            Self::Rollback => "rollback",
            Self::BisectCulprit => "bisect_culprit",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteTrainState {
    #[serde(default)]
    pub last_promoted_rev: u64,
    #[serde(default)]
    pub last_promoted_binary_rev: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_binary_promoted_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub next_batch_seq: u64,
    #[serde(default)]
    pub consecutive_canary_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_culprit_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_batch_tip: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_culprit_tier: Option<BatchTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since_ms: Option<i64>,
    /// Bounded cache (`<= MAX_TRACKED_FAILED_REVS`) of revisions `> last_promoted_rev` already
    /// proven failing in the active failure window so bisection skips redundant rebuilds and
    /// `head_fast_forward` receipts record superseded broken revisions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed_revs: BTreeMap<u64, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_batch_tier: Option<BatchTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_restart: Option<PendingRestartPromotion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kick_requested_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden_culprit_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub override_culprit_seq: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub control_seq: u64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl PromoteTrainState {
    pub(crate) fn set_blocked_culprit(
        &mut self,
        culprit_cl: u64,
        batch_tip: u64,
        tier: BatchTier,
        now_ms: i64,
    ) {
        if self.blocked_culprit_cl != Some(culprit_cl) || self.blocked_since_ms.is_none() {
            self.blocked_since_ms = Some(now_ms);
        }
        self.blocked_culprit_cl = Some(culprit_cl);
        self.blocked_batch_tip = Some(batch_tip);
        self.blocked_culprit_tier = Some(tier);
    }

    pub(crate) fn clear_blocked_culprit(&mut self) {
        self.blocked_culprit_cl = None;
        self.blocked_batch_tip = None;
        self.blocked_culprit_tier = None;
        self.blocked_since_ms = None;
    }

    /// Preserves newer operator pause/resume/kick/culprit-override mutations committed concurrently
    /// via `flywheel/control` while an in-flight promotion batch was finishing its checkpoint.
    pub fn merge_control_from(&mut self, latest: &Self) {
        let newer = latest.control_seq > self.control_seq
            || (latest.control_seq == self.control_seq
                && (latest.paused != self.paused
                    || latest.kick_requested_at_ms != self.kick_requested_at_ms)
                && latest.updated_at_ms > self.updated_at_ms);
        if !newer {
            return;
        }
        self.control_seq = latest.control_seq;
        self.paused = latest.paused;
        self.pause_reason = latest.pause_reason.clone();
        self.paused_by = latest.paused_by.clone();
        self.paused_at_ms = latest.paused_at_ms;
        self.kick_requested_at_ms = latest.kick_requested_at_ms;
        if latest.override_culprit_seq > self.override_culprit_seq {
            self.override_culprit_seq = latest.override_culprit_seq;
            if let Some(ov) = latest.overridden_culprit_rev {
                self.overridden_culprit_rev = Some(ov);
                if self.blocked_culprit_cl == Some(ov) && latest.blocked_culprit_cl.is_none() {
                    self.clear_blocked_culprit();
                    self.failed_revs.remove(&ov);
                }
            }
        }
    }
}

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Durable Lane 1 (`MergeTrainCoordinator`) checkpoint persisted on its own dedicated Store node
/// (`STATE_MERGE_TRAIN_KEY`) so Lane 1 and Lane 2 state commits never clobber each other.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTrainState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_prep: Option<ActivePrepState>,
    #[serde(default)]
    pub next_batch_seq: u64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub consecutive_errors: u32,
    /// Episode-stable timestamp when the current `consecutive_errors > 0` streak began (preserved
    /// across retries so lead-first SLA escalation does not reset; cleared when healthy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_streak_started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_red: Option<crate::merge_train::BaselineRedDiagnostic>,
    /// Episode-stable timestamp when the current `(base_rev, failing_check)` `baseline_red`
    /// incident began (preserved across retries; cleared when healthy or replaced).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_red_started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kick_requested_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub control_seq: u64,
}

impl MergeTrainState {
    pub(crate) fn clear_error(&mut self) {
        self.last_error = None;
        self.last_error_phase = None;
        self.last_error_at_ms = None;
        self.consecutive_errors = 0;
        self.error_streak_started_at_ms = None;
        self.backoff_until_ms = None;
        self.baseline_red = None;
        self.baseline_red_started_at_ms = None;
    }

    /// Keeps `error_streak_started_at_ms` and `baseline_red_started_at_ms` stable across retries
    /// of the same failure episode while resetting them when healthy or when a distinct episode
    /// starts.
    pub fn sync_episode_starts(&mut self, prev: Option<&Self>, now_ms: i64) {
        if self.consecutive_errors > 0 {
            let carried = match prev {
                Some(p) if p.consecutive_errors > 0 => p
                    .error_streak_started_at_ms
                    .or(p.last_error_at_ms)
                    .filter(|&t| t > 0),
                Some(_) => None,
                None => self.error_streak_started_at_ms.filter(|&t| t > 0),
            };
            self.error_streak_started_at_ms =
                Some(carried.or_else(|| self.last_error_at_ms.filter(|&t| t > 0)).unwrap_or(now_ms));
        } else {
            self.error_streak_started_at_ms = None;
        }

        if let Some(ref diag) = self.baseline_red {
            let carried = match prev {
                Some(p) => p.baseline_red.as_ref().and_then(|pd| {
                    (pd.base_rev == diag.base_rev
                        && pd.failing_check.trim() == diag.failing_check.trim())
                    .then(|| {
                        p.baseline_red_started_at_ms
                            .or(Some(pd.detected_at_ms))
                            .filter(|&t| t > 0)
                    })
                    .flatten()
                }),
                None => self.baseline_red_started_at_ms.filter(|&t| t > 0),
            };
            self.baseline_red_started_at_ms = Some(
                carried
                    .or_else(|| Some(diag.detected_at_ms).filter(|&t| t > 0))
                    .unwrap_or(now_ms),
            );
        } else {
            self.baseline_red_started_at_ms = None;
        }
    }

    /// Preserves newer operator pause/resume/kick mutations committed concurrently via
    /// `flywheel/control` while an in-flight submit batch was completing its safe checkpoint.
    pub fn merge_control_from(&mut self, latest: &Self) {
        let newer = latest.control_seq > self.control_seq
            || (latest.control_seq == self.control_seq
                && (latest.paused != self.paused
                    || latest.kick_requested_at_ms != self.kick_requested_at_ms)
                && latest.updated_at_ms > self.updated_at_ms);
        if !newer {
            return;
        }
        let prev_kick = self.kick_requested_at_ms;
        self.control_seq = latest.control_seq;
        self.paused = latest.paused;
        self.pause_reason = latest.pause_reason.clone();
        self.paused_by = latest.paused_by.clone();
        self.paused_at_ms = latest.paused_at_ms;
        self.kick_requested_at_ms = latest.kick_requested_at_ms;
        let fresh_kick = latest.kick_requested_at_ms.is_some_and(|kick_ms| {
            prev_kick.is_none_or(|prev_ms| kick_ms > prev_ms)
                && self
                    .last_error_at_ms
                    .is_none_or(|err_ms| kick_ms > err_ms)
        });
        if fresh_kick && latest.backoff_until_ms.is_none() {
            self.backoff_until_ms = None;
        }
    }
}

pub(crate) fn compute_merge_train_backoff_ms(base_ms: u64, consecutive_errors: u32) -> i64 {
    if base_ms == 0 {
        return 0;
    }
    let shift = consecutive_errors.saturating_sub(1).min(16);
    let factor = 1u64 << shift;
    let capped = base_ms
        .saturating_mul(factor)
        .min(MAX_MERGE_TRAIN_BACKOFF_MS);
    i64::try_from(capped).unwrap_or(MAX_MERGE_TRAIN_BACKOFF_MS as i64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRangeResult {
    #[serde(default)]
    pub files: Vec<RepoChangedFile>,
    #[serde(default)]
    pub per_rev: BTreeMap<u64, Vec<RepoChangedFile>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    Submitted { submitted_cl: u64, receipt: Value },
    AlreadyExempt { reason: String },
    Conflict { error: String },
    TempFail { error: String },
    Fatal { error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromoteCmdError {
    TempFail(String),
    Fatal(String),
}

impl PromoteCmdError {
    pub fn message(&self) -> &str {
        match self {
            Self::TempFail(s) | Self::Fatal(s) => s.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubcmdError {
    TempFail(String),
    TimedOut(String),
    Fatal(String),
}

impl From<SubcmdError> for PromoteCmdError {
    fn from(err: SubcmdError) -> Self {
        match err {
            SubcmdError::TempFail(msg) | SubcmdError::TimedOut(msg) => Self::TempFail(msg),
            SubcmdError::Fatal(msg) => Self::Fatal(msg),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SubmitRunReport {
    pub submitted: Vec<(String, u64)>,
    pub conflicts: Vec<String>,
    pub tempfails: Vec<String>,
    /// Tasks trimmed from a timed-out multi-task stack and left untouched `status:approved`
    /// for a subsequent batch (without incrementing failures or setting retry backoff).
    pub deferred: Vec<String>,
    pub failed: Vec<String>,
    pub baseline_red: Option<crate::merge_train::BaselineRedDiagnostic>,
}

struct BatchPromoteTarget<'a> {
    batch_id: u64,
    from_rev: u64,
    to_rev: u64,
    tier: BatchTier,
    min_binary_cl: u64,
    tip_task: &'a Node,
    batch_cls: &'a [u64],
}

#[derive(Clone, Copy, Debug)]
struct PriorBlockedCulprit {
    culprit_cl: u64,
    wait_tip: u64,
    culprit_tier: Option<BatchTier>,
    override_seq_at_capture: u64,
}

impl PriorBlockedCulprit {
    fn from_state(state: &PromoteTrainState, culprit_cl: u64) -> Self {
        Self {
            culprit_cl,
            wait_tip: state.blocked_batch_tip.unwrap_or(culprit_cl),
            culprit_tier: state.blocked_culprit_tier,
            override_seq_at_capture: state.override_culprit_seq,
        }
    }

    fn is_overridden_in(self, state: &PromoteTrainState) -> bool {
        state.override_culprit_seq > self.override_seq_at_capture
            && state.overridden_culprit_rev == Some(self.culprit_cl)
            && state.blocked_culprit_cl.is_none()
    }
}

struct PromotedBatchCommit<'a> {
    batch_id: u64,
    started_ms: i64,
    target_rev: u64,
    max_binary_cl: u64,
    tier: BatchTier,
    batch_cls: &'a [u64],
    receipt: &'a Value,
    already_closed: Vec<String>,
    prior_blocked: Option<PriorBlockedCulprit>,
    force_fast_forward_trace: bool,
}

struct BisectBatch {
    batch_id: u64,
    started_ms: i64,
    batch_cls: Vec<u64>,
    batch_tasks: Vec<(u64, Node)>,
    tier: BatchTier,
    rolled_back: bool,
    orig_error: String,
    closed_tasks: Vec<String>,
    prior_blocked: Option<PriorBlockedCulprit>,
    head_probes_remaining: usize,
}

pub(crate) fn truncate_cached_failure_error(error: &str) -> String {
    if error.len() <= MAX_CACHED_FAILURE_ERROR_BYTES {
        return error.to_string();
    }
    const HEAD_BYTES: usize = 1024;
    const SEP: &str = "\n...[truncated]...\n";
    let tail_budget = MAX_CACHED_FAILURE_ERROR_BYTES.saturating_sub(HEAD_BYTES + SEP.len());
    let mut head_end = HEAD_BYTES.min(error.len());
    while head_end > 0 && !error.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = error.len().saturating_sub(tail_budget).max(head_end);
    while tail_start < error.len() && !error.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{}{SEP}{}", &error[..head_end], &error[tail_start..])
}

fn record_failed_rev(state: &mut PromoteTrainState, rev: u64, error: &str) {
    if rev == 0 || rev <= state.last_promoted_rev {
        return;
    }
    state.failed_revs.retain(|&r, _| r > state.last_promoted_rev);
    state
        .failed_revs
        .insert(rev, truncate_cached_failure_error(error));
    while state.failed_revs.len() > MAX_TRACKED_FAILED_REVS {
        let evict = state
            .failed_revs
            .keys()
            .copied()
            .find(|&r| Some(r) != state.blocked_culprit_cl && r != rev)
            .or_else(|| state.failed_revs.keys().next().copied());
        let Some(key) = evict else {
            break;
        };
        state.failed_revs.remove(&key);
    }
}

fn unique_batch_revs(batch_tasks: &[(u64, Node)], extra_head: Option<u64>) -> Vec<u64> {
    let mut set = BTreeSet::new();
    for (cl, _) in batch_tasks {
        set.insert(*cl);
    }
    if let Some(head) = extra_head.filter(|&r| r > 0) {
        set.insert(head);
    }
    set.into_iter().collect()
}

struct DeferredTailFailure<'a> {
    batch_id: u64,
    prior: PriorBlockedCulprit,
    target_rev: u64,
    tier: BatchTier,
    rolled_back: bool,
    error: String,
    batch_tasks: &'a [(u64, Node)],
}

struct BisectCursor<'a> {
    batch_id: u64,
    started_ms: i64,
    batch_cls: &'a mut Vec<u64>,
    batch_tasks: &'a mut Vec<(u64, Node)>,
    closed_tasks: &'a [String],
    prior_blocked: Option<PriorBlockedCulprit>,
    culprit_floor: Option<(u64, BatchTier)>,
    head_probes_remaining: &'a mut usize,
    batch_tip_rev: &'a mut u64,
    tip_error: &'a mut String,
    rolled_back: &'a mut bool,
    lo: &'a mut usize,
    hi: &'a mut usize,
    last_good_idx: &'a mut Option<usize>,
    first_bad_idx: &'a mut usize,
}

enum BatchPromoteErr {
    Paused,
    TempFail(String),
    Fatal { error: String, rolled_back: bool },
}

fn binary_cooldown_until_ms(
    state: &PromoteTrainState,
    cfg: &FlywheelConfig,
    now_ms: i64,
) -> Option<i64> {
    let cooldown_secs = cfg.promotion.binary_promote_cooldown_secs;
    if cooldown_secs == 0 {
        return None;
    }
    let last_ms = state.last_binary_promoted_at_ms?;
    if state
        .kick_requested_at_ms
        .is_some_and(|kick_ms| kick_ms > last_ms)
    {
        return None;
    }
    let cooldown_ms = i64::try_from(cooldown_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let until_ms = last_ms.saturating_add(cooldown_ms);
    (now_ms < until_ms).then_some(until_ms)
}

fn paused_promote_outcome(closed_tasks: Vec<String>) -> PromoteStepOutcome {
    if closed_tasks.is_empty() {
        PromoteStepOutcome::Idle
    } else {
        PromoteStepOutcome::AlreadyPromotedClosed { closed_tasks }
    }
}

fn deferred_cooldown_outcome(
    already_closed: Vec<String>,
    target_rev: u64,
    cooldown_until_ms: i64,
) -> PromoteStepOutcome {
    if !already_closed.is_empty() {
        return PromoteStepOutcome::AlreadyPromotedClosed {
            closed_tasks: already_closed,
        };
    }
    PromoteStepOutcome::DeferredForCooldown {
        target_rev,
        cooldown_until_ms,
    }
}

fn is_task_fast_tracked(task: &Node) -> bool {
    task.body
        .get("fast_track_approval")
        .is_some_and(|v| !v.is_null())
        || has_tag(&task.tags, "review:fast_track")
}

fn collect_batch_task_attribution(tasks: &[&Node]) -> (Vec<String>, Vec<String>) {
    let mut task_ids = Vec::new();
    let mut fast_track_task_ids = Vec::new();
    for task in tasks {
        if !task_ids.contains(&task.id) {
            task_ids.push(task.id.clone());
        }
        if is_task_fast_tracked(task) && !fast_track_task_ids.contains(&task.id) {
            fast_track_task_ids.push(task.id.clone());
        }
    }
    (task_ids, fast_track_task_ids)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromoteStepOutcome {
    Idle,
    Promoted {
        target_rev: u64,
        max_binary_cl: u64,
        tier: BatchTier,
        closed_tasks: Vec<String>,
    },
    AlreadyPromotedClosed {
        closed_tasks: Vec<String>,
    },
    TempFail {
        error: String,
    },
    Bisected {
        promoted_rev: Option<u64>,
        closed_tasks: Vec<String>,
        culprit_cl: u64,
        culprit_tasks: Vec<String>,
        error: String,
    },
    DeferredBehindCulprit {
        culprit_cl: u64,
        blocked_batch_tip: u64,
    },
    DeferredForCooldown {
        target_rev: u64,
        cooldown_until_ms: i64,
    },
    PendingRestartVerification {
        batch_id: u64,
        target_rev: u64,
        from_rev: u64,
        elapsed_ms: i64,
    },
    Failed {
        error: String,
    },
}

/// Pluggable submit executor (`submit_cmd` + optional `pre_submit_guard_cmd`).
pub trait SubmitRunner: Send + Sync {
    fn run_submit<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, SubmitOutcome>;
}

/// Pluggable coalesced promotion executor (`diff_range`, `docs_verify`, `ui_promote`, `stage_dev`,
/// `promote_main`, `rollback`).
pub trait PromoteRunner: Send + Sync {
    fn diff_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<DiffRangeResult, String>>;

    fn verify_docs<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>>;

    fn promote_ui<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        min_binary_cl: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>>;

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        tip_task: &'a Node,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>>;

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        tip_task: &'a Node,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>>;

    fn rollback_main<'a>(&'a self, cfg: &'a FlywheelConfig) -> BoxFuture<'a, Result<(), String>>;

    /// Probes the latest submitted upstream revision strictly greater than `after_rev` when
    /// available (default `None`), letting [`PromoteTrain`] probe and fast-forward `HEAD` past
    /// superseded broken intermediate revisions before bisecting.
    fn latest_rev<'a>(
        &'a self,
        _after_rev: u64,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<u64>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Probes the currently serving live revision and readiness via `serving_rev_cmd`
    /// (default `Ok(None)` when unconfigured).
    fn probe_serving_rev<'a>(
        &'a self,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<ServingRevProbe>, String>> {
        Box::pin(async { Ok(None) })
    }
}

/// Classifies a batch's changed files into [`BatchTier`] (fail-closed to [`BatchTier::Binary`]
/// whenever the diff is empty, touches non-doc/non-UI files, or deletes servable UI assets).
pub fn classify_batch_tier(
    repo_root: Option<&Path>,
    files: &[RepoChangedFile],
    plugin_roots: &[&str],
) -> BatchTier {
    if files.is_empty() {
        return BatchTier::Binary;
    }
    if files.iter().all(|f| is_non_runtime_doc_rel(&f.path)) {
        return BatchTier::DocsOnly;
    }
    if let Some(root) = repo_root.filter(|p| p.is_dir()) {
        if matches!(
            classify_ui_only_diff_with_plugin_roots(root, files, false, plugin_roots),
            UiDiffClassification::Ready { .. }
        ) {
            return BatchTier::UiOnly;
        }
        return BatchTier::Binary;
    }
    let mut saw_ui = false;
    for f in files {
        if is_ui_asset_rel_with_plugin_roots(&f.path, plugin_roots) {
            if f.is_deletion {
                return BatchTier::Binary;
            }
            saw_ui = true;
        } else if !is_non_runtime_doc_rel(&f.path) {
            return BatchTier::Binary;
        }
    }
    if saw_ui {
        BatchTier::UiOnly
    } else {
        BatchTier::Binary
    }
}

/// Computes the highest revision in `per_rev` requiring a binary build, falling back to
/// `fallback_binary_rev` when all CLs in the batch are `DocsOnly` or `UiOnly`.
pub fn compute_max_binary_cl(
    per_rev: &BTreeMap<u64, Vec<RepoChangedFile>>,
    fallback_binary_rev: u64,
    repo_root: Option<&Path>,
    plugin_roots: &[&str],
) -> u64 {
    let mut max_bin = fallback_binary_rev;
    for (&cl, files) in per_rev {
        if classify_batch_tier(repo_root, files, plugin_roots) == BatchTier::Binary {
            max_bin = max_bin.max(cl);
        }
    }
    max_bin
}

/// Extracts normalized scope patterns from a task's body/tags.
pub fn extract_task_scopes(task: &Node) -> Vec<String> {
    let mut out = BTreeSet::new();
    for key in ["file_scopes", "scopes", "paths"] {
        if let Some(arr) = task.body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(normalize_scope(s));
                }
            }
        }
    }
    for t in &task.tags {
        if let Some(rest) = t
            .strip_prefix("scope:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(normalize_scope(rest));
        }
    }
    out.into_iter().collect()
}

fn normalize_scope(raw: &str) -> String {
    let s = raw.trim().trim_start_matches("./");
    let s = s
        .strip_suffix("/**")
        .or_else(|| s.strip_suffix("/*"))
        .unwrap_or(s);
    s.trim_end_matches('/').to_string()
}

/// Returns `true` when two task scope lists overlap (or either is empty, which conservatively acts
/// as a repo-wide scope).
pub fn scopes_overlap(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    for sa in a {
        for sb in b {
            if single_scope_overlap(sa, sb) {
                return true;
            }
        }
    }
    false
}

fn single_scope_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "*" || b == "*" || a.is_empty() || b.is_empty() {
        return true;
    }
    let a_dir = format!("{a}/");
    let b_dir = format!("{b}/");
    b.starts_with(&a_dir) || a.starts_with(&b_dir)
}

pub(crate) fn task_status(task: &Node) -> Option<String> {
    if let Some(s) = task.body.get("status").and_then(Value::as_str) {
        let low = s.trim().to_ascii_lowercase();
        if !low.is_empty() {
            return Some(low);
        }
    }
    task.tags.iter().find_map(|t| {
        t.strip_prefix("status:")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    })
}

/// Returns a task's canonical creation timestamp (`created_ms`), falling back to `created_at`,
/// `created_at_ms`, and then `node.updated_at` when absent or non-positive so peeled/re-approved
/// tasks retain FIFO order across `updated_at` bumps and `0`/negative values cannot jump the queue.
fn task_created_timestamp_ms(task: &Node) -> i64 {
    extract_task_created_ms(&task.body).unwrap_or(task.updated_at)
}

pub(crate) fn task_submitted_cl_num(task: &Node) -> Option<u64> {
    extract_submitted_token(&task.body).and_then(|s| parse_cl_number(&s))
}

pub(crate) fn task_has_submitted_field(task: &Node) -> bool {
    select_change_field(&task.body, "submitted_change", "submitted_cl").is_some()
}

pub(crate) fn task_pending_cl_str(task: &Node) -> Option<String> {
    extract_pending_token(&task.body)
}

pub(crate) fn task_has_pending_field(task: &Node) -> bool {
    select_change_field(&task.body, "pending_change", "pending_cl").is_some()
}

/// Returns `Ok(true)` when any incoming `requests_changes` edge targets `task_id`.
/// Propagates Store read errors so submit guards fail closed.
pub(crate) fn has_requests_changes_edge(store: &dyn StoreBackend, task_id: &str) -> Result<bool, String> {
    let dst = Handle::Node(task_id.to_string()).to_string();
    store
        .edge_list_kind(None, Some(&dst), Some(EDGE_REQUESTS_CHANGES))
        .map(|edges| !edges.is_empty())
}

/// Outcome of re-checking a candidate task's fresh Store eligibility against a prior snapshot.
pub(crate) enum FreshSubmitEligibility {
    Eligible(Node),
    Ineligible(&'static str),
}

/// Re-reads `task.id` from `store` and verifies that it is still approved and eligible to submit
/// the exact non-empty pending change captured in `task`, failing closed on Store read errors.
pub(crate) fn check_fresh_submit_eligibility(
    store: &dyn StoreBackend,
    task: &Node,
) -> Result<FreshSubmitEligibility, String> {
    let Some(latest) = store.node_get(&task.id)? else {
        return Ok(FreshSubmitEligibility::Ineligible("missing"));
    };
    if latest.deleted {
        return Ok(FreshSubmitEligibility::Ineligible("deleted"));
    }
    if task_status(&latest).as_deref() != Some("approved") {
        return Ok(FreshSubmitEligibility::Ineligible("status_not_approved"));
    }
    if is_done_status(&latest.tags, &latest.body) {
        return Ok(FreshSubmitEligibility::Ineligible("done_status"));
    }
    if task_has_submitted_field(&latest) {
        return Ok(FreshSubmitEligibility::Ineligible("already_submitted"));
    }
    if is_exempt_from_landing_gate(&latest.tags, &latest.body) {
        return Ok(FreshSubmitEligibility::Ineligible("exempt_or_held"));
    }
    let Some(expected_pending) = task_pending_cl_str(task) else {
        return Ok(FreshSubmitEligibility::Ineligible("missing_pending_change"));
    };
    if task_pending_cl_str(&latest).as_deref() != Some(expected_pending.as_str()) {
        return Ok(FreshSubmitEligibility::Ineligible("pending_change_changed"));
    }
    if has_requests_changes_edge(store, &latest.id)? {
        return Ok(FreshSubmitEligibility::Ineligible("requests_changes"));
    }
    Ok(FreshSubmitEligibility::Eligible(latest))
}

fn is_preswap_receipt_preflight_rejection(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    if low.contains("automatic lkg rollback") || low.contains("(rolled back)") {
        return false;
    }
    low.contains("refusing to promote:")
        && (low.contains("unsubmitted/dirty")
            || low.contains("workspace_dirty")
            || (low.contains("dev_verified")
                && (low.contains("dirty")
                    || low.contains("is older than")
                    || low.contains("does not match staged")
                    || low.contains("recorded gate_passed=false")))
            || (low.contains("verification receipt")
                && (low.contains("missing") || low.contains("recorded gate_passed=false")))
            || low.contains("digest changed since")
            || low.contains("was not verified in")
            || low.contains("slim --dev-only receipt missing"))
}

fn is_submit_conflict(detail: &str) -> bool {
    let low = detail.to_ascii_lowercase();
    [
        "merge conflict",
        "rebase conflict",
        "has conflicts",
        "with conflicts",
        "unresolved conflict",
        "cannot merge",
        "need sync",
        "needs sync",
        "not up to date",
        "out of date",
        "patch failed",
        "already modified",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

pub(crate) fn build_submit_rebound_patch(
    latest: &Node,
    error: &str,
    consecutive_failures: u32,
    now_ms: i64,
) -> Value {
    let bounded_error = truncate_cached_failure_error(error);
    let mut patch = serde_json::Map::new();
    patch.insert("status".into(), json!("in_progress"));
    patch.insert("last_submit_error".into(), json!(&bounded_error));
    patch.insert("submit_next_retry_at_ms".into(), Value::Null);
    patch.insert("submit_consecutive_failures".into(), json!(consecutive_failures));
    patch.insert("fast_track_approval".into(), Value::Null);
    if latest.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true) {
        patch.insert("dispatched_worker".into(), Value::Null);
        patch.insert("needs_redispatch".into(), json!(true));
    }
    if let Some(ft) = latest
        .body
        .get("fast_track_approval")
        .filter(|v| !v.is_null())
    {
        let change_id = ft
            .get("change_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| task_pending_cl_str(latest))
            .unwrap_or_default();
        let prev_snapshot = ft
            .get("snapshot_hash")
            .and_then(Value::as_str)
            .map(str::to_string);
        patch.insert(
            "fast_track_invalidated".into(),
            json!({
                "change_id": change_id,
                "previous_snapshot_hash": prev_snapshot,
                "reason": bounded_error,
                "invalidated_at_ms": now_ms,
            }),
        );
    }
    Value::Object(patch)
}

/// Default subprocess-based [`SubmitRunner`] honoring `[flywheel.landing]` commands.
#[derive(Clone, Debug, Default)]
pub struct CmdSubmitRunner;

impl SubmitRunner for CmdSubmitRunner {
    fn run_submit<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, SubmitOutcome> {
        Box::pin(async move {
            if is_exempt_from_landing_gate(&task.tags, &task.body) {
                return SubmitOutcome::AlreadyExempt {
                    reason: "task carries exempt resolution or hold_pending".to_string(),
                };
            }
            if let Some(cl) = task_submitted_cl_num(task) {
                return SubmitOutcome::Submitted {
                    submitted_cl: cl,
                    receipt: json!({ "submitted_cl": cl, "reused": true }),
                };
            }
            if let Some(sub) = extract_submitted_token(&task.body) {
                return SubmitOutcome::AlreadyExempt {
                    reason: format!("task already carries submitted_change '{sub}'"),
                };
            }
            let Some(pending) = task_pending_cl_str(task) else {
                if !task_touches_repo_code(&task.tags, &task.body, None, None) {
                    return SubmitOutcome::AlreadyExempt {
                        reason: "non-code task requires no submit".to_string(),
                    };
                }
                return SubmitOutcome::Fatal {
                    error: format!("approved code task '{}' has no pending_cl", task.id),
                };
            };
            let Some(submit_argv) = cfg.landing.submit_cmd.as_ref() else {
                return SubmitOutcome::TempFail {
                    error: "flywheel.landing.submit_cmd is not configured".to_string(),
                };
            };

            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
            if let Some(guard_argv) = cfg.landing.pre_submit_guard_cmd.as_ref() {
                let guard_env = if tasks_in_proof_scope(cfg, &[task]) {
                    proof_cache_env_from_config(cfg)
                } else {
                    Vec::new()
                };
                if let Err(err) = run_task_subcmd_with_extra(
                    guard_argv,
                    task,
                    &guard_env,
                    "pre_submit_guard",
                    timeout,
                )
                .await
                {
                    return match err {
                        PromoteCmdError::TempFail(msg) => SubmitOutcome::TempFail { error: msg },
                        PromoteCmdError::Fatal(msg) if is_submit_conflict(&msg) => {
                            SubmitOutcome::Conflict { error: msg }
                        }
                        PromoteCmdError::Fatal(msg) => SubmitOutcome::Fatal { error: msg },
                    };
                }
            }

            let out = match run_task_subcmd(submit_argv, task, "submit", timeout).await {
                Ok(s) => s,
                Err(PromoteCmdError::TempFail(msg)) => {
                    return SubmitOutcome::TempFail { error: msg };
                }
                Err(PromoteCmdError::Fatal(msg)) if is_submit_conflict(&msg) => {
                    return SubmitOutcome::Conflict { error: msg };
                }
                Err(PromoteCmdError::Fatal(msg)) => return SubmitOutcome::Fatal { error: msg },
            };

            match parse_submitted_cl_from_output(&out, &pending) {
                Ok((cl, receipt)) => SubmitOutcome::Submitted {
                    submitted_cl: cl,
                    receipt,
                },
                Err(e) => SubmitOutcome::Fatal {
                    error: format!("submit_cmd output missing submitted_cl: {e}"),
                },
            }
        })
    }
}

/// Default subprocess-based [`PromoteRunner`] honoring `[flywheel.promotion]` commands and git diff
/// fallback.
#[derive(Clone, Debug, Default)]
pub struct CmdPromoteRunner;

impl PromoteRunner for CmdPromoteRunner {
    fn diff_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.clamp(5, 120));
            if let Some(argv) = cfg.promotion.diff_range_cmd.as_ref() {
                let extra = build_batch_env(from_rev, to_rev, 0, batch_cls, None);
                let out = run_batch_subcmd(argv, &extra, "diff_range", timeout)
                    .await
                    .map_err(|e| e.message().to_string())?;
                return serde_json::from_str::<DiffRangeResult>(&out)
                    .map_err(|e| format!("invalid JSON from diff_range_cmd: {e}"));
            }
            if let Some(root) = cfg.promotion.workspace_root.as_deref() {
                let path = Path::new(root);
                if path.join(".git").exists() && from_rev > 0 && to_rev > from_rev {
                    let range = format!("{from_rev}..{to_rev}");
                    let argv = vec![
                        "git".to_string(),
                        "-C".to_string(),
                        root.to_string(),
                        "diff".to_string(),
                        "--name-status".to_string(),
                        range,
                    ];
                    if let Ok(out) = run_batch_subcmd(&argv, &[], "git_diff_range", timeout).await {
                        let files = parse_git_name_status(&out);
                        return Ok(DiffRangeResult {
                            files,
                            per_rev: BTreeMap::new(),
                        });
                    }
                }
            }
            Ok(DiffRangeResult::default())
        })
    }

    fn verify_docs<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.max(1));
            let Some(argv) = cfg.promotion.docs_verify_cmd.as_ref() else {
                return Ok(json!({
                    "tier": "docs_only",
                    "from_rev": from_rev,
                    "to_rev": to_rev,
                    "verified": true,
                    "fast_path": true,
                }));
            };
            let mut extra =
                build_batch_env(from_rev, to_rev, 0, batch_cls, Some(BatchTier::DocsOnly));
            let policy = policy_from_config(cfg);
            if policy.is_some() {
                extra.extend(proof_cache_env_from_config(cfg));
            }
            let ws_root = cfg
                .promotion
                .workspace_root
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from);
            let mut pending_proof = None;
            let mut proof_suite = None;
            if let (Some(ref pol), Some(ws)) = (&policy, ws_root) {
                let cls_csv = batch_cls
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let suite = CheckSuiteSpec::new(
                    "flywheel.docs_verify",
                    vec![CheckSpec::new("docs_verify", argv.clone())
                        .with_context("from_rev", from_rev.to_string())
                        .with_context("to_rev", to_rev.to_string())
                        .with_context("batch_cls", cls_csv)],
                );
                let overrides = pol.select_env_overrides(&extra);
                match pol
                    .begin_async(ws, suite.clone(), (to_rev > 0).then_some(to_rev), false, overrides)
                    .await
                {
                    ProofBeginOutcome::Hit(receipt) => {
                        return Ok(json!({
                            "tier": "docs_only",
                            "from_rev": from_rev,
                            "to_rev": to_rev,
                            "verified": true,
                            "cached": true,
                            "tree_sha256": receipt.tree_sha256,
                            "suite_sha256": receipt.suite_sha256,
                            "tool_env_sha256": receipt.tool_env_sha256,
                            "receipt_sha256": receipt.receipt_sha256,
                        }));
                    }
                    ProofBeginOutcome::Miss { pending, .. } => {
                        pending_proof = pending;
                        proof_suite = Some(suite);
                    }
                }
            }
            let started = std::time::Instant::now();
            let out = run_batch_subcmd(argv, &extra, "docs_verify", timeout).await?;
            if let (Some(pol), Some(pending), Some(suite)) = (policy, pending_proof, proof_suite) {
                let elapsed = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                let outcome = ProofRunOutcome::passed_suite(&suite, elapsed, Vec::new());
                if let Err(reason) = pol.commit_async(*pending, outcome).await {
                    eprintln!("[flywheel] skipping docs_verify proof receipt write: {reason}");
                }
            }
            Ok(parse_json_or_summary(&out))
        })
    }

    fn promote_ui<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        min_binary_cl: u64,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.max(1));
            let Some(argv) = cfg.promotion.ui_promote_cmd.as_ref() else {
                return Err(PromoteCmdError::TempFail(
                    "flywheel.promotion.ui_promote_cmd is not configured".to_string(),
                ));
            };
            let extra = build_batch_env(
                from_rev,
                to_rev,
                min_binary_cl,
                batch_cls,
                Some(BatchTier::UiOnly),
            );
            let out = run_batch_subcmd(argv, &extra, "ui_promote", timeout).await?;
            Ok(parse_json_or_summary(&out))
        })
    }

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        tip_task: &'a Node,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            let Some(argv) = cfg.promotion.stage_dev_cmd.as_ref() else {
                return Ok(json!({ "skipped": true, "reason": "stage_dev_cmd unset", "rev": rev }));
            };
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.max(1));
            let mut extra = build_batch_env(0, rev, min_binary_cl, batch_cls, Some(tier));
            if tasks_in_proof_scope(cfg, &[tip_task]) {
                extra.extend(proof_cache_env_from_config(cfg));
            }
            let out =
                run_task_subcmd_with_extra(argv, tip_task, &extra, "stage_dev", timeout).await?;
            Ok(parse_json_or_summary(&out))
        })
    }

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        tip_task: &'a Node,
        batch_cls: &'a [u64],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            let Some(argv) = cfg.promotion.promote_main_cmd.as_ref() else {
                return Ok(
                    json!({ "skipped": true, "reason": "promote_main_cmd unset", "rev": rev }),
                );
            };
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.max(1));
            let extra = build_batch_env(0, rev, min_binary_cl, batch_cls, Some(tier));
            let out =
                run_task_subcmd_with_extra(argv, tip_task, &extra, "promote_main", timeout).await?;
            Ok(parse_json_or_summary(&out))
        })
    }

    fn rollback_main<'a>(&'a self, cfg: &'a FlywheelConfig) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(argv) = cfg.promotion.rollback_cmd.as_ref() else {
                return Ok(());
            };
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.clamp(5, 300));
            let env = [("FLYWHEEL_PROMOTER_ISOLATED", "1".to_string())];
            run_batch_subcmd(argv, &env, "rollback", timeout)
                .await
                .map(|_| ())
                .map_err(|e| e.message().to_string())
        })
    }

    fn latest_rev<'a>(
        &'a self,
        after_rev: u64,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<u64>, String>> {
        Box::pin(async move {
            if after_rev == 0 || cfg.promotion.diff_range_cmd.is_none() {
                return Ok(None);
            }
            let diff = self.diff_range(after_rev, 0, &[], cfg).await?;
            Ok(diff
                .per_rev
                .keys()
                .next_back()
                .copied()
                .filter(|&rev| rev > after_rev))
        })
    }

    fn probe_serving_rev<'a>(
        &'a self,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<ServingRevProbe>, String>> {
        Box::pin(async move {
            let Some(argv) = cfg.promotion.serving_rev_cmd.as_ref() else {
                return Ok(None);
            };
            let timeout = Duration::from_secs(cfg.promotion.canary_timeout_secs.clamp(
                MIN_SERVING_REV_PROBE_CMD_TIMEOUT_SECS,
                MAX_SERVING_REV_PROBE_CMD_TIMEOUT_SECS,
            ));
            let env = [("FLYWHEEL_PROMOTER_ISOLATED", "1".to_string())];
            let out = run_batch_subcmd(argv, &env, "serving_rev", timeout)
                .await
                .map_err(|e| e.message().to_string())?;
            parse_serving_rev_probe(&out).map(Some)
        })
    }
}

fn parse_git_name_status(raw: &str) -> Vec<RepoChangedFile> {
    raw.lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let status = cols.next()?.trim();
            let path = cols.next_back()?.trim();
            if path.is_empty() {
                return None;
            }
            Some(RepoChangedFile {
                path: path.to_string(),
                is_deletion: status.starts_with('D'),
            })
        })
        .collect()
}

fn build_batch_env(
    from_rev: u64,
    to_rev: u64,
    min_binary_cl: u64,
    batch_cls: &[u64],
    tier: Option<BatchTier>,
) -> Vec<(&'static str, String)> {
    let cls = batch_cls
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut env = vec![
        ("FLYWHEEL_FROM_REV", from_rev.to_string()),
        ("FLYWHEEL_TO_REV", to_rev.to_string()),
        ("FLYWHEEL_TARGET_REV", to_rev.to_string()),
        ("FLYWHEEL_MIN_BINARY_CL", min_binary_cl.to_string()),
        ("FLYWHEEL_BATCH_CLS", cls),
        ("FLYWHEEL_PROMOTER_ISOLATED", "1".to_string()),
    ];
    if let Some(t) = tier {
        env.push(("FLYWHEEL_BATCH_TIER", t.as_str().to_string()));
    }
    env
}

pub(crate) fn parse_json_or_summary(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({ "summary": raw }))
}

fn parse_submitted_cl_from_output(raw: &str, pending_cl: &str) -> Result<(u64, Value), String> {
    let trimmed = raw.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if let Some((_, sub_v)) = select_change_field(&val, "submitted_change", "submitted_cl") {
            if let Some(cl) = extract_change_value_token(sub_v).and_then(|s| parse_cl_number(&s)) {
                return Ok((cl, val));
            }
        }
    }
    for tok in trimmed.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | '(')) {
        if let Some(cl) = parse_cl_number(tok) {
            return Ok((cl, json!({ "submitted_cl": cl, "summary": trimmed })));
        }
    }
    if let Some(cl) = parse_cl_number(pending_cl) {
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ok") {
            return Ok((cl, json!({ "submitted_cl": cl, "summary": trimmed })));
        }
    }
    Err(format!(
        "could not parse positive integer submitted_cl from '{trimmed}'"
    ))
}

async fn run_task_subcmd(
    argv: &[String],
    task: &Node,
    stage: &str,
    timeout: Duration,
) -> Result<String, PromoteCmdError> {
    run_task_subcmd_with_extra(argv, task, &[], stage, timeout).await
}

pub(crate) async fn run_task_subcmd_with_extra(
    argv: &[String],
    task: &Node,
    extra_env: &[(&str, String)],
    stage: &str,
    timeout: Duration,
) -> Result<String, PromoteCmdError> {
    run_task_subcmd_cancellable(argv, task, extra_env, stage, timeout, None)
        .await
        .map_err(Into::into)
}

pub(crate) async fn run_task_subcmd_cancellable(
    argv: &[String],
    task: &Node,
    extra_env: &[(&str, String)],
    stage: &str,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<String, SubcmdError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(SubcmdError::Fatal(format!("{stage}_cmd is empty")));
    };
    let task_json = serde_json::to_vec(task).unwrap_or_else(|_| b"{}".to_vec());
    let mut cmd = Command::new(prog);
    cmd.args(args);
    scrub_flywheel_child_env(&mut cmd);
    cmd.env_remove(ENV_PROOF_CACHE_DIR)
        .env_remove(ENV_PROOF_MAX_AGE_SECS);
    cmd.env("FLYWHEEL_TASK_ID", &task.id);
    if let Some(title) = task.body.get("title").and_then(Value::as_str) {
        cmd.env("FLYWHEEL_TASK_TITLE", title);
    }
    if let Some(status) = task_status(task) {
        cmd.env("FLYWHEEL_TASK_STATUS", status);
    }
    if let Some(pending) = task_pending_cl_str(task) {
        cmd.env("FLYWHEEL_PENDING_CL", &pending);
    }
    if let Some(sub) = extract_submitted_token(&task.body) {
        let env_sub = parse_cl_number(&sub).map_or(sub, |n| n.to_string());
        cmd.env("FLYWHEEL_SUBMITTED_CL", env_sub);
    }
    if let Some(ws) = opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str)) {
        cmd.env("FLYWHEEL_WORKSPACE_ID", ws);
    }
    if let Some(wsp) = opt_trimmed_str(task.body.get("workspace_path").and_then(Value::as_str)) {
        cmd.env("FLYWHEEL_WORKSPACE_PATH", wsp);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    exec_pgid_outcome(cmd, Some(&task_json), stage, prog, timeout, cancel).await
}

pub(crate) async fn run_batch_subcmd(
    argv: &[String],
    extra_env: &[(&str, String)],
    stage: &str,
    timeout: Duration,
) -> Result<String, PromoteCmdError> {
    run_batch_subcmd_cancellable(argv, extra_env, stage, timeout, None)
        .await
        .map_err(Into::into)
}

pub(crate) async fn run_batch_subcmd_cancellable(
    argv: &[String],
    extra_env: &[(&str, String)],
    stage: &str,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<String, SubcmdError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(SubcmdError::Fatal(format!("{stage}_cmd is empty")));
    };
    let mut cmd = Command::new(prog);
    cmd.args(args);
    scrub_flywheel_child_env(&mut cmd);
    cmd.env_remove(ENV_PROOF_CACHE_DIR)
        .env_remove(ENV_PROOF_MAX_AGE_SECS);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    exec_pgid_outcome(cmd, None, stage, prog, timeout, cancel).await
}

async fn exec_pgid_outcome(
    cmd: Command,
    stdin_bytes: Option<&[u8]>,
    stage: &str,
    prog: &str,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<String, SubcmdError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(SubcmdError::TempFail(format!("{stage} cancelled")));
    }
    let outcome = run_command_pgid(cmd, stdin_bytes, timeout, cancel)
        .await
        .map_err(|e| SubcmdError::Fatal(format!("{stage} failed to run '{prog}': {e}")))?;
    match outcome {
        CommandRunOutcome::Exited {
            code: 0, stdout, ..
        } => Ok(String::from_utf8_lossy(&stdout).trim().to_string()),
        CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        } => {
            let err = String::from_utf8_lossy(&stderr).trim().to_string();
            let out = String::from_utf8_lossy(&stdout).trim().to_string();
            let detail = if err.is_empty() { out } else { err };
            if code == GATE_TEMPFAIL_EXIT_CODE || matches!(code, 129 | 130 | 143) {
                Err(SubcmdError::TempFail(format!(
                    "{stage} deferred (exit {code}): {detail}"
                )))
            } else {
                Err(SubcmdError::Fatal(format!(
                    "{stage} exited {code}: {detail}"
                )))
            }
        }
        CommandRunOutcome::TimedOut => {
            let secs = if timeout.subsec_nanos() >= 500_000_000 {
                timeout.as_secs().saturating_add(1)
            } else {
                timeout.as_secs().max(u64::from(!timeout.is_zero()))
            };
            Err(SubcmdError::TimedOut(format!(
                "{stage} timed out after {secs}s"
            )))
        }
        CommandRunOutcome::Cancelled => Err(SubcmdError::TempFail(format!("{stage} cancelled"))),
    }
}

struct BinaryCutoverGuard {
    depth: Arc<AtomicUsize>,
    submit_wake: Arc<Notify>,
}

impl BinaryCutoverGuard {
    fn acquire(depth: &Arc<AtomicUsize>, submit_wake: &Arc<Notify>) -> Self {
        depth.fetch_add(1, Ordering::AcqRel);
        Self {
            depth: Arc::clone(depth),
            submit_wake: Arc::clone(submit_wake),
        }
    }
}

impl Drop for BinaryCutoverGuard {
    fn drop(&mut self) {
        let prev = self.depth.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev > 0);
        if prev == 1 {
            self.submit_wake.notify_one();
        }
    }
}

/// Pipelined submit + coalesced promote train coordinating flywheel-scoped `status:approved` tasks.
#[derive(Clone)]
pub struct PromoteTrain {
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    config: Arc<RwLock<FlywheelConfig>>,
    submit_runner: Arc<dyn SubmitRunner>,
    promote_runner: Arc<dyn PromoteRunner>,
    integration_ops: Option<Arc<dyn IntegrationWorkspaceOps>>,
    ui_lane_ops: Arc<dyn crate::ui_lane::UiLaneOps>,
    submit_wake: Arc<Notify>,
    promote_wake: Arc<Notify>,
    ui_wake: Arc<Notify>,
    submit_lock: Arc<Mutex<()>>,
    promote_lock: Arc<Mutex<()>>,
    ui_lane_lock: Arc<Mutex<()>>,
    active_promote: Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
    binary_cutover_depth: Arc<AtomicUsize>,
    last_promote_ended_at_ms: Arc<AtomicI64>,
    boot_recovered: Arc<AtomicBool>,
    batch_seq: Arc<AtomicU64>,
    candidate_cooldowns: Arc<std::sync::Mutex<BTreeMap<String, i64>>>,
    tempfail_streaks: Arc<std::sync::Mutex<BTreeMap<String, u32>>>,
    deferred_binary_cooldown: Arc<std::sync::Mutex<Option<DeferredBinaryCacheEntry>>>,
    serving_rev_cache: Arc<std::sync::Mutex<ServingRevProbeCache>>,
    stop_token: CancellationToken,
    health_recheck: crate::health::PostFixRecheckScheduler,
}

impl PromoteTrain {
    pub fn new(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: Arc<RwLock<FlywheelConfig>>,
    ) -> Self {
        Self::with_runners(
            store,
            caller,
            config,
            Arc::new(CmdSubmitRunner),
            Arc::new(CmdPromoteRunner),
        )
    }

    pub fn with_runners(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: Arc<RwLock<FlywheelConfig>>,
        submit_runner: Arc<dyn SubmitRunner>,
        promote_runner: Arc<dyn PromoteRunner>,
    ) -> Self {
        let store = store.into();
        let health_recheck = crate::health::PostFixRecheckScheduler::new(
            Arc::clone(&store),
            caller.clone(),
            Arc::clone(&config),
        );
        Self {
            store,
            caller,
            config,
            submit_runner,
            promote_runner,
            integration_ops: None,
            ui_lane_ops: Arc::new(crate::ui_lane::DefaultUiLaneOps),
            submit_wake: Arc::new(Notify::new()),
            promote_wake: Arc::new(Notify::new()),
            ui_wake: Arc::new(Notify::new()),
            submit_lock: Arc::new(Mutex::new(())),
            promote_lock: Arc::new(Mutex::new(())),
            ui_lane_lock: Arc::new(Mutex::new(())),
            active_promote: Arc::new(std::sync::Mutex::new(None)),
            binary_cutover_depth: Arc::new(AtomicUsize::new(0)),
            last_promote_ended_at_ms: Arc::new(AtomicI64::new(0)),
            boot_recovered: Arc::new(AtomicBool::new(false)),
            batch_seq: Arc::new(AtomicU64::new(0)),
            candidate_cooldowns: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            tempfail_streaks: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            deferred_binary_cooldown: Arc::new(std::sync::Mutex::new(None)),
            serving_rev_cache: Arc::new(std::sync::Mutex::new(ServingRevProbeCache::default())),
            stop_token: CancellationToken::new(),
            health_recheck,
        }
    }

    pub fn with_health_recheck_scheduler(
        mut self,
        scheduler: crate::health::PostFixRecheckScheduler,
    ) -> Self {
        self.health_recheck.cancel();
        self.health_recheck = scheduler;
        self
    }

    pub fn health_recheck_scheduler(&self) -> &crate::health::PostFixRecheckScheduler {
        &self.health_recheck
    }

    /// Attaches a custom [`IntegrationWorkspaceOps`] implementation for the speculative Batch K+1
    /// merge-train coordinator on Lane 1 (`submit_lock`).
    pub fn with_integration_ops(mut self, ops: Arc<dyn IntegrationWorkspaceOps>) -> Self {
        self.integration_ops = Some(ops);
        self
    }

    /// Attaches custom [`crate::ui_lane::UiLaneOps`] for the isolated Lane 3 UI fast-deploy and
    /// pre-warmed workspace loop (`ui_lane_lock`).
    pub fn with_ui_lane_ops(mut self, ops: Arc<dyn crate::ui_lane::UiLaneOps>) -> Self {
        self.ui_lane_ops = ops;
        self
    }

    /// Attaches a shutdown [`CancellationToken`] honored by pre-cutover drain loops.
    pub fn with_stop_token(mut self, stop_token: CancellationToken) -> Self {
        self.stop_token = stop_token;
        self
    }

    /// Returns `true` while a post-canary `BatchTier::Binary` cutover drain/promote window is
    /// actively held (signaling `MergeTrain` to defer starting brand-new `assembling` batches
    /// without touching any already-active batch).
    pub fn is_binary_cutover_pending(&self) -> bool {
        self.binary_cutover_depth.load(Ordering::Acquire) > 0
    }

    pub(crate) fn store_ref(&self) -> &dyn StoreBackend {
        self.store.as_ref()
    }

    pub(crate) fn caller_ref(&self) -> &Caller {
        &self.caller
    }

    pub(crate) fn submit_runner_arc(&self) -> Arc<dyn SubmitRunner> {
        Arc::clone(&self.submit_runner)
    }

    pub(crate) fn active_promote_snapshot(&self) -> Option<ActivePromoteBatch> {
        self.active_promote.lock().ok().and_then(|g| g.clone())
    }

    pub(crate) fn is_boot_recovered(&self) -> bool {
        self.boot_recovered.load(Ordering::Acquire)
    }

    pub(crate) fn mark_boot_recovered(&self, persisted_seq: u64) {
        self.sync_batch_seq_floor(persisted_seq);
        self.boot_recovered.store(true, Ordering::Release);
    }

    pub(crate) fn sync_batch_seq_floor(&self, persisted_seq: u64) {
        let _ = self.batch_seq.fetch_max(persisted_seq, Ordering::AcqRel);
    }

    /// Raises the shared in-memory `batch_seq` floor to the highest batch ID persisted across both
    /// `PromoteTrainState` and `MergeTrainState` (including any `human:owner` mirror) so neither
    /// lane resets to `1` or duplicates a prior batch ID after a restart.
    pub(crate) fn sync_batch_seq_from_store(&self) {
        let mut floor = 0u64;
        if let Ok((st, _)) = self.load_state() {
            floor = floor.max(st.next_batch_seq);
        }
        if let Ok(Some(st)) = self.load_owner_promote_train_state() {
            floor = floor.max(st.next_batch_seq);
        }
        if let Ok((st, _)) = self.load_merge_train_state() {
            floor = floor
                .max(st.next_batch_seq)
                .max(st.active_prep.as_ref().map_or(0, |p| p.batch_id));
        }
        if let Ok(Some(st)) = self.load_owner_merge_train_state() {
            floor = floor
                .max(st.next_batch_seq)
                .max(st.active_prep.as_ref().map_or(0, |p| p.batch_id));
        }
        if floor > 0 {
            self.sync_batch_seq_floor(floor);
        }
    }

    pub(crate) fn alloc_next_batch_seq(&self) -> u64 {
        self.sync_batch_seq_from_store();
        self.batch_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn current_batch_seq(&self) -> u64 {
        self.batch_seq.load(Ordering::Acquire)
    }

    pub(crate) fn last_promote_ended_at_ms(&self) -> i64 {
        self.last_promote_ended_at_ms.load(Ordering::Acquire)
    }

    pub(crate) fn merge_train_state_node_id(&self) -> String {
        format_state_node_id(&self.caller.principal, STATE_MERGE_TRAIN_KEY).unwrap_or_else(|_| {
            format!("state:{}:{STATE_MERGE_TRAIN_KEY}", self.caller.principal)
        })
    }

    pub fn load_merge_train_state(&self) -> Result<(MergeTrainState, u64), String> {
        let id = self.merge_train_state_node_id();
        match self.store.node_get(&id)? {
            Some(node) if !node.deleted => {
                let parsed: MergeTrainState =
                    serde_json::from_value(node.body).unwrap_or_default();
                Ok((parsed, node.version))
            }
            Some(_) | None => Ok((MergeTrainState::default(), 0)),
        }
    }

    pub fn save_merge_train_state(
        &self,
        state: &MergeTrainState,
        expected_version: u64,
    ) -> Result<u64, String> {
        let id = self.merge_train_state_node_id();
        let mut merged = state.clone();
        if let Some(err) = merged.last_error.as_deref() {
            if err.len() > MAX_CACHED_FAILURE_ERROR_BYTES {
                merged.last_error = Some(truncate_cached_failure_error(err));
            }
        }
        merged.next_batch_seq = merged.next_batch_seq.max(self.current_batch_seq());
        if let Some(owner_st) = self.load_owner_merge_train_state()? {
            merged.merge_control_from(&owner_st);
            merged.next_batch_seq = merged.next_batch_seq.max(owner_st.next_batch_seq);
        }
        let (prev_st, prev_v) = self.load_merge_train_state()?;
        merged.sync_episode_starts((prev_v > 0).then_some(&prev_st), self.store.now_ms());
        let mut expected = expected_version;
        for attempt in 0..4 {
            let tags = normalize_tags(["state", "flywheel"])?;
            let body = serde_json::to_value(&merged)
                .map_err(|e| format!("encode merge_train state: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected,
                }],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags,
                    owner: self.caller.principal.clone(),
                    body,
                }],
            ) {
                Ok(_) => {
                    return Ok(self
                        .store
                        .node_get(&id)?
                        .map_or(expected + 1, |n| n.version));
                }
                Err(CommitError::PreconditionFailed(_)) if attempt < 3 => {
                    if let Some(owner_st) = self.load_owner_merge_train_state()? {
                        merged.merge_control_from(&owner_st);
                        merged.next_batch_seq = merged.next_batch_seq.max(owner_st.next_batch_seq);
                    }
                    let (latest, v) = self.load_merge_train_state()?;
                    merged.merge_control_from(&latest);
                    merged.sync_episode_starts((v > 0).then_some(&latest), self.store.now_ms());
                    merged.next_batch_seq = merged
                        .next_batch_seq
                        .max(latest.next_batch_seq)
                        .max(self.current_batch_seq());
                    expected = v;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!("CAS contention saving merge_train state '{id}'"))
    }

    fn load_owner_merge_train_state(&self) -> Result<Option<MergeTrainState>, String> {
        if self.caller.principal == "human:owner" {
            return Ok(None);
        }
        let Ok(owner_id) = format_state_node_id("human:owner", STATE_MERGE_TRAIN_KEY) else {
            return Ok(None);
        };
        let Some(node) = self.store.node_get(&owner_id)? else {
            return Ok(None);
        };
        if node.deleted {
            return Ok(None);
        }
        Ok(serde_json::from_value::<MergeTrainState>(node.body).ok())
    }

    fn load_owner_promote_train_state(&self) -> Result<Option<PromoteTrainState>, String> {
        if self.caller.principal == "human:owner" {
            return Ok(None);
        }
        let Ok(owner_id) = format_state_node_id("human:owner", STATE_PROMOTE_TRAIN_KEY) else {
            return Ok(None);
        };
        let Some(node) = self.store.node_get(&owner_id)? else {
            return Ok(None);
        };
        if node.deleted {
            return Ok(None);
        }
        Ok(serde_json::from_value::<PromoteTrainState>(node.body).ok())
    }

    /// Loads this `PromoteTrain`'s [`MergeTrainState`] merged with any newer operator control
    /// checkpoint (or genuinely newer active preparation lease when primary is absent or behind)
    /// on canonical `state:human:owner:flywheel.merge_train.state`.
    pub fn effective_merge_train_state(&self) -> Result<MergeTrainState, String> {
        let (mut eff, ver) = self.load_merge_train_state()?;
        if let Some(owner_st) = self.load_owner_merge_train_state()? {
            eff.merge_control_from(&owner_st);
            if eff.active_prep.is_none() {
                if let Some(owner_prep) = owner_st.active_prep {
                    let owner_prep_is_newer = ver == 0
                        || owner_prep.started_at_ms > eff.updated_at_ms
                        || (owner_prep.batch_id > eff.next_batch_seq
                            && owner_st.updated_at_ms >= eff.updated_at_ms);
                    if owner_prep_is_newer {
                        eff.active_prep = Some(owner_prep);
                        eff.updated_at_ms = eff.updated_at_ms.max(owner_st.updated_at_ms);
                    }
                }
            }
        }
        Ok(eff)
    }

    /// Returns `true` when the submit lane has an active operator `pause_train` hold.
    pub fn is_submit_paused(&self) -> Result<bool, String> {
        Ok(self.effective_merge_train_state()?.paused)
    }

    /// Returns `true` when the promote lane has an active operator `pause_train` hold.
    pub fn is_promote_paused(&self) -> Result<bool, String> {
        let (mut eff, _) = self.load_state()?;
        if let Some(owner_st) = self.load_owner_promote_train_state()? {
            eff.merge_control_from(&owner_st);
        }
        Ok(eff.paused)
    }

    pub fn wake_submit_lane(&self) {
        self.submit_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn submit_wake_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.submit_wake)
    }

    pub fn wake_promote_lane(&self) {
        self.promote_wake.notify_one();
    }

    pub(crate) fn wake_ui_lane(&self) {
        self.ui_wake.notify_one();
    }

    pub fn clear_all_candidate_cooldowns(&self) {
        if let Ok(mut m) = self.candidate_cooldowns.lock() {
            m.clear();
        }
        if let Ok(mut m) = self.tempfail_streaks.lock() {
            m.clear();
        }
    }

    pub(crate) fn load_approved_flywheel_tasks_pub(
        &self,
        cfg: &FlywheelConfig,
    ) -> Result<Vec<Node>, String> {
        self.load_approved_flywheel_tasks(cfg)
    }

    pub(crate) fn post_task_note_best_effort_pub(&self, task: &Node, text: &str, now_ms: i64) {
        self.post_task_note_best_effort(task, text, now_ms);
    }

    pub(crate) fn is_candidate_cooled_down(&self, task_id: &str, now_ms: i64) -> bool {
        self.candidate_cooldowns
            .lock()
            .ok()
            .and_then(|m| m.get(task_id).copied())
            .is_some_and(|until| now_ms < until)
    }

    pub(crate) fn record_candidate_cooldown(&self, task_id: &str, now_ms: i64, cfg: &FlywheelConfig) {
        let base_ms = if cfg.landing.retry_backoff_ms > 0 {
            cfg.landing.retry_backoff_ms.min(MAX_MERGE_TRAIN_BACKOFF_MS)
        } else {
            cfg.promotion.poll_interval_ms.clamp(1_000, 30_000)
        };
        let delta = i64::try_from(base_ms).unwrap_or(30_000);
        let until = now_ms.saturating_add(delta);
        if let Ok(mut m) = self.candidate_cooldowns.lock() {
            m.retain(|_, &mut exp| exp > now_ms);
            m.insert(task_id.to_string(), until);
        }
    }

    pub(crate) fn clear_candidate_cooldown(&self, task_id: &str) {
        if let Ok(mut m) = self.candidate_cooldowns.lock() {
            m.remove(task_id);
        }
    }

    pub(crate) fn tempfail_streak(&self, task_id: &str) -> u32 {
        self.tempfail_streaks
            .lock()
            .ok()
            .and_then(|m| m.get(task_id).copied())
            .unwrap_or(0)
    }

    fn had_prior_tempfail_marker(&self, task: &Node) -> bool {
        task.body
            .get("submit_next_retry_at_ms")
            .and_then(Value::as_i64)
            .is_some_and(|t| t > 0)
            && task
                .body
                .get("last_submit_error")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            && task
                .body
                .get("submit_consecutive_failures")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                == 0
    }

    pub(crate) fn record_tempfail_streak(&self, task_id: &str, had_prior_persisted_tempfail: bool) {
        if let Ok(mut m) = self.tempfail_streaks.lock() {
            let next = match m.get(task_id).copied() {
                Some(prev) => prev.saturating_add(1),
                None if had_prior_persisted_tempfail => 2,
                None => 1,
            };
            m.insert(task_id.to_string(), next);
        }
    }

    pub(crate) fn clear_tempfail_streak(&self, task_id: &str) {
        if let Ok(mut m) = self.tempfail_streaks.lock() {
            m.remove(task_id);
        }
    }

    pub(crate) fn emit_flywheel_event_pub(
        &self,
        kind: &str,
        target: &str,
        mut payload: Value,
    ) -> Result<(), String> {
        if let Some(obj) = payload.as_object_mut() {
            for key in ["error", "reason"] {
                if let Some(val) = obj.get_mut(key) {
                    if let Some(s) = val.as_str() {
                        if s.len() > MAX_CACHED_FAILURE_ERROR_BYTES {
                            *val = Value::String(truncate_cached_failure_error(s));
                        }
                    }
                }
            }
        }
        self.store
            .commit_as(
                &self.caller,
                &[],
                &[CommitOp::EmitEvent {
                    kind: kind.to_string(),
                    actor: self.caller.principal.clone(),
                    target: target.to_string(),
                    payload,
                }],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn notify_wake(&self) {
        self.submit_wake.notify_one();
        self.promote_wake.notify_one();
        self.ui_wake.notify_one();
    }

    pub(crate) fn current_config(&self) -> FlywheelConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn state_node_id(&self) -> String {
        format_state_node_id(&self.caller.principal, STATE_PROMOTE_TRAIN_KEY).unwrap_or_else(|_| {
            format!("state:{}:{STATE_PROMOTE_TRAIN_KEY}", self.caller.principal)
        })
    }

    pub fn load_state(&self) -> Result<(PromoteTrainState, u64), String> {
        let id = self.state_node_id();
        match self.store.node_get(&id)? {
            Some(node) if !node.deleted => {
                let parsed: PromoteTrainState =
                    serde_json::from_value(node.body).unwrap_or_default();
                Ok((parsed, node.version))
            }
            Some(_) | None => Ok((PromoteTrainState::default(), 0)),
        }
    }

    pub fn save_state(
        &self,
        state: &PromoteTrainState,
        expected_version: u64,
    ) -> Result<u64, String> {
        let mut copy = state.clone();
        self.save_state_in_place(&mut copy, expected_version)
    }

    pub(crate) fn save_state_in_place(
        &self,
        state: &mut PromoteTrainState,
        expected_version: u64,
    ) -> Result<u64, String> {
        let id = self.state_node_id();
        let mut merged = state.clone();
        if let Some(err) = merged.last_error.as_deref() {
            if err.len() > MAX_CACHED_FAILURE_ERROR_BYTES {
                merged.last_error = Some(truncate_cached_failure_error(err));
            }
        }
        merged.next_batch_seq = merged.next_batch_seq.max(self.current_batch_seq());
        if let Some(owner_st) = self.load_owner_promote_train_state()? {
            merged.merge_control_from(&owner_st);
            merged.next_batch_seq = merged.next_batch_seq.max(owner_st.next_batch_seq);
            merged.last_binary_promoted_at_ms = merged
                .last_binary_promoted_at_ms
                .max(owner_st.last_binary_promoted_at_ms);
        }
        let mut expected = expected_version;
        for attempt in 0..4 {
            let tags = normalize_tags(["state", "flywheel"])?;
            let body =
                serde_json::to_value(&merged).map_err(|e| format!("encode train state: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected,
                }],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags,
                    owner: self.caller.principal.clone(),
                    body,
                }],
            ) {
                Ok(committed) => {
                    let next_ver = committed
                        .nodes
                        .iter()
                        .find(|n| n.id == id)
                        .map_or(expected + 1, |n| n.version);
                    *state = merged;
                    return Ok(next_ver);
                }
                Err(CommitError::PreconditionFailed(_)) if attempt < 3 => {
                    if let Some(owner_st) = self.load_owner_promote_train_state()? {
                        merged.merge_control_from(&owner_st);
                        merged.next_batch_seq = merged.next_batch_seq.max(owner_st.next_batch_seq);
                        merged.last_binary_promoted_at_ms = merged
                            .last_binary_promoted_at_ms
                            .max(owner_st.last_binary_promoted_at_ms);
                    }
                    let (latest, v) = self.load_state()?;
                    merged.merge_control_from(&latest);
                    merged.next_batch_seq = merged
                        .next_batch_seq
                        .max(latest.next_batch_seq)
                        .max(self.current_batch_seq());
                    merged.last_binary_promoted_at_ms = merged
                        .last_binary_promoted_at_ms
                        .max(latest.last_binary_promoted_at_ms);
                    expected = v;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!("CAS contention saving promote_train state '{id}'"))
    }

    pub(crate) fn load_approved_flywheel_tasks(&self, cfg: &FlywheelConfig) -> Result<Vec<Node>, String> {
        let mut all = BTreeMap::new();
        collect_nodes_by_tag_with_exclusion(
            self.store.as_ref(),
            "task",
            impromptu_core::state::TagExclusion {
                exclude_tags: vec!["status:done".to_string(), "status:resolved".to_string()],
                ..Default::default()
            },
            &mut all,
        )?;
        let mut approved: Vec<Node> = all
            .into_values()
            .filter(|n| {
                !n.deleted
                    && cfg.is_task_in_scope(&n.tags, &n.body)
                    && matches!(task_status(n).as_deref(), Some("approved" | "submitted"))
                    && !is_done_status(&n.tags, &n.body)
            })
            .collect();
        approved.sort_by(|a, b| {
            let pa = a.body.get("priority").and_then(Value::as_i64).unwrap_or(2);
            let pb = b.body.get("priority").and_then(Value::as_i64).unwrap_or(2);
            let ca = task_created_timestamp_ms(a);
            let cb = task_created_timestamp_ms(b);
            pa.cmp(&pb)
                .then_with(|| ca.cmp(&cb))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(approved)
    }

    /// Runs one concurrent submit pass across all `status:approved` flywheel tasks with `pending_cl`
    /// and no `submitted_cl`, parallelizing disjoint `file_scopes` and serializing overlapping ones.
    ///
    /// Never acquires [`Self::promote_lock`], so Batch K+1 submits run concurrently while Batch K is
    /// building/verifying/promoting.
    pub async fn run_submit_once(&self) -> Result<SubmitRunReport, String> {
        let _guard = self.submit_lock.lock().await;
        let cfg = self.current_config();
        if !cfg.enabled
            || cfg.landing.submit_cmd.is_none()
            || self.is_binary_cutover_pending()
            || self.is_submit_paused()?
        {
            return Ok(SubmitRunReport::default());
        }

        if cfg.landing.merge_train_enabled
            && (self.integration_ops.is_some() || cfg.landing.has_integration_commands())
        {
            let ops = self
                .integration_ops
                .clone()
                .unwrap_or_else(|| Arc::new(ShellIntegrationWorkspaceOps));
            return MergeTrainCoordinator::new(self, ops)
                .run_submit_once(&cfg)
                .await;
        }

        let now_ms = self.store.now_ms();
        let tasks = self.load_approved_flywheel_tasks(&cfg)?;
        let pending_queue: Vec<Node> = tasks
            .into_iter()
            .filter(|t| {
                if task_status(t).as_deref() != Some("approved")
                    || task_has_submitted_field(t)
                    || is_exempt_from_landing_gate(&t.tags, &t.body)
                    || task_pending_cl_str(t).is_none()
                    || self.is_candidate_cooled_down(&t.id, now_ms)
                    || crate::ui_lane::is_ui_express_submit_candidate(&cfg, t)
                {
                    return false;
                }
                let next_retry = t
                    .body
                    .get("submit_next_retry_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                next_retry <= now_ms
            })
            .collect();

        if pending_queue.is_empty() {
            return Ok(SubmitRunReport::default());
        }

        let max_conc = cfg.landing.max_concurrent_submits.clamp(1, 32) as usize;
        let sem = Arc::new(Semaphore::new(max_conc));
        let mut active_scopes: Vec<(String, Vec<String>)> = Vec::new();
        let mut remaining = pending_queue;
        let mut join_set: JoinSet<(Node, SubmitOutcome)> = JoinSet::new();
        let mut report = SubmitRunReport::default();

        let mut first_err: Option<String> = None;
        loop {
            // Safe mid-batch pause checkpoint: stop launching unstarted submits while letting every
            // already-in-flight submit finish cleanly and persist its `submitted_cl` receipt.
            if !remaining.is_empty() && self.is_submit_paused().unwrap_or(true) {
                remaining.clear();
            }
            // Schedule as many non-overlapping tasks as semaphore permits allow.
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
                let latest = match check_fresh_submit_eligibility(self.store.as_ref(), &remaining[idx]) {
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
                let runner = Arc::clone(&self.submit_runner);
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
                    // Continue draining remaining in-flight submits so landed receipts are not lost.
                    remaining.clear();
                    continue;
                }
            };
            active_scopes.retain(|(id, _)| id != &task.id);
            if let Err(err) = self.apply_submit_outcome(&task, outcome, &cfg, &mut report) {
                self.record_candidate_cooldown(&task.id, self.store.now_ms(), &cfg);
                if !report.failed.iter().any(|id| id == &task.id) {
                    report.failed.push(task.id.clone());
                }
                if first_err.is_none() {
                    first_err = Some(err);
                }
            } else {
                self.clear_candidate_cooldown(&task.id);
            }
        }

        if !report.submitted.is_empty() {
            self.promote_wake.notify_one();
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(report)
    }

    pub(crate) fn apply_submit_outcome(
        &self,
        task: &Node,
        outcome: SubmitOutcome,
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
    ) -> Result<(), String> {
        const MAX_PRECONDITION_RETRIES: usize = 5;
        let mut last_conflict: Option<String> = None;
        for _attempt in 0..MAX_PRECONDITION_RETRIES {
            let now_ms = self.store.now_ms();
            let Some(latest) = self.store.node_get(&task.id)? else {
                if let SubmitOutcome::Submitted { submitted_cl, .. } = &outcome {
                    let _ = self.emit_flywheel_event_pub(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        &task.id,
                        json!({
                            "action": ACTION_SUBMIT_RECEIPT_SKIPPED,
                            "task_id": task.id,
                            "submitted_cl": submitted_cl,
                            "reason": "missing",
                        }),
                    );
                }
                return Ok(());
            };
            if let SubmitOutcome::Submitted { submitted_cl, .. } = &outcome {
                let skip_reason = if latest.deleted {
                    Some("deleted")
                } else if is_done_status(&latest.tags, &latest.body) {
                    Some("done_status")
                } else if task_has_submitted_field(&latest) {
                    Some("already_submitted")
                } else if task_pending_cl_str(&latest) != task_pending_cl_str(task) {
                    Some("pending_change_mismatch")
                } else {
                    None
                };
                if let Some(reason) = skip_reason {
                    let _ = self.emit_flywheel_event_pub(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        &latest.id,
                        json!({
                            "action": ACTION_SUBMIT_RECEIPT_SKIPPED,
                            "task_id": latest.id,
                            "submitted_cl": submitted_cl,
                            "reason": reason,
                        }),
                    );
                    return Ok(());
                }
            } else if latest.deleted
                || !matches!(
                    task_status(&latest).as_deref(),
                    Some("approved" | "submitted")
                )
            {
                return Ok(());
            }
            let mut pending_note: Option<String> = None;
            let res = match &outcome {
                SubmitOutcome::Submitted {
                    submitted_cl,
                    receipt,
                } => {
                    let patch = json!({
                        "pending_change": null,
                        "pending_cl": null,
                        "needs_redispatch": null,
                        "submitted": true,
                        "submitted_change": *submitted_cl,
                        "submitted_cl": *submitted_cl,
                        "submit_receipt": receipt,
                        "submitted_at_ms": now_ms,
                        "submit_next_retry_at_ms": null,
                        "submit_consecutive_failures": 0,
                        "last_submit_error": null,
                    });
                    self.store.commit_as(
                        &self.caller,
                        &[Precondition::NodeVersion {
                            id: latest.id.clone(),
                            expected: latest.version,
                        }],
                        &[CommitOp::PatchNode {
                            id: latest.id.clone(),
                            patch,
                            actor: self.caller.principal.clone(),
                        }],
                    )
                }
                SubmitOutcome::AlreadyExempt { .. } => return Ok(()),
                SubmitOutcome::Conflict { error } => {
                    let mut patch = build_submit_rebound_patch(&latest, error, 0, now_ms);
                    let ops = vec![
                        CommitOp::RemoveTags {
                            id: latest.id.clone(),
                            tags: vec!["status:approved".to_string()],
                            actor: self.caller.principal.clone(),
                        },
                        CommitOp::AddTags {
                            id: latest.id.clone(),
                            tags: vec!["status:in_progress".to_string()],
                            actor: self.caller.principal.clone(),
                        },
                        CommitOp::PatchNode {
                            id: latest.id.clone(),
                            patch: std::mem::take(&mut patch),
                            actor: self.caller.principal.clone(),
                        },
                    ];
                    pending_note = Some(format!(
                        "[flywheel] submit conflict on {}: {error} (returned to in_progress)",
                        latest.id
                    ));
                    self.store.commit_as(
                        &self.caller,
                        &[Precondition::NodeVersion {
                            id: latest.id.clone(),
                            expected: latest.version,
                        }],
                        &ops,
                    )
                }
                SubmitOutcome::TempFail { error } => {
                    let had_prior = self.had_prior_tempfail_marker(&latest);
                    let next_streak = self
                        .tempfail_streak(&latest.id)
                        .max(u32::from(had_prior))
                        .saturating_add(1);
                    let delay_ms = compute_merge_train_backoff_ms(
                        cfg.landing.retry_backoff_ms,
                        next_streak,
                    );
                    let retry_at = now_ms.saturating_add(delay_ms);
                    let patch = json!({
                        "last_submit_error": truncate_cached_failure_error(error),
                        "submit_next_retry_at_ms": retry_at,
                    });
                    self.store.commit_as(
                        &self.caller,
                        &[Precondition::NodeVersion {
                            id: latest.id.clone(),
                            expected: latest.version,
                        }],
                        &[CommitOp::PatchNode {
                            id: latest.id.clone(),
                            patch,
                            actor: self.caller.principal.clone(),
                        }],
                    )
                }
                SubmitOutcome::Fatal { error } => {
                    let prev = latest
                        .body
                        .get("submit_consecutive_failures")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u32;
                    let next = prev.saturating_add(1);
                    if next >= cfg.landing.max_consecutive_failures.max(1) {
                        let patch = build_submit_rebound_patch(&latest, error, next, now_ms);
                        let ops = vec![
                            CommitOp::RemoveTags {
                                id: latest.id.clone(),
                                tags: vec!["status:approved".to_string()],
                                actor: self.caller.principal.clone(),
                            },
                            CommitOp::AddTags {
                                id: latest.id.clone(),
                                tags: vec!["status:in_progress".to_string()],
                                actor: self.caller.principal.clone(),
                            },
                            CommitOp::PatchNode {
                                id: latest.id.clone(),
                                patch,
                                actor: self.caller.principal.clone(),
                            },
                        ];
                        pending_note = Some(format!(
                            "[flywheel] submit failed {next}x for {}: {error} (returned to in_progress)",
                            latest.id
                        ));
                        self.store.commit_as(
                            &self.caller,
                            &[Precondition::NodeVersion {
                                id: latest.id.clone(),
                                expected: latest.version,
                            }],
                            &ops,
                        )
                    } else {
                        let retry_at =
                            now_ms + i64::try_from(cfg.landing.retry_backoff_ms).unwrap_or(30_000);
                        let patch = json!({
                            "last_submit_error": truncate_cached_failure_error(error),
                            "submit_next_retry_at_ms": retry_at,
                            "submit_consecutive_failures": next,
                        });
                        self.store.commit_as(
                            &self.caller,
                            &[Precondition::NodeVersion {
                                id: latest.id.clone(),
                                expected: latest.version,
                            }],
                            &[CommitOp::PatchNode {
                                id: latest.id.clone(),
                                patch,
                                actor: self.caller.principal.clone(),
                            }],
                        )
                    }
                }
            };
            match res {
                Ok(_) => {
                    self.clear_candidate_cooldown(&latest.id);
                    if let Some(note) = pending_note {
                        self.post_task_note_best_effort(&latest, &note, now_ms);
                    }
                    match outcome {
                        SubmitOutcome::Submitted { submitted_cl, .. } => {
                            self.clear_tempfail_streak(&latest.id);
                            report.submitted.push((latest.id, submitted_cl));
                        }
                        SubmitOutcome::AlreadyExempt { .. } => {
                            self.clear_tempfail_streak(&latest.id);
                        }
                        SubmitOutcome::Conflict { .. } => {
                            self.clear_tempfail_streak(&latest.id);
                            report.conflicts.push(latest.id);
                        }
                        SubmitOutcome::TempFail { .. } => {
                            let had_prior = self.had_prior_tempfail_marker(&latest);
                            self.record_tempfail_streak(&latest.id, had_prior);
                            report.tempfails.push(latest.id);
                        }
                        SubmitOutcome::Fatal { .. } => {
                            self.clear_tempfail_streak(&latest.id);
                            report.failed.push(latest.id);
                        }
                    }
                    return Ok(());
                }
                Err(CommitError::PreconditionFailed(msg)) => {
                    last_conflict = Some(msg);
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!(
            "precondition failed applying submit outcome to '{}': {}",
            task.id,
            last_conflict.unwrap_or_else(|| "version conflict".to_string())
        ))
    }

    /// Runs one coalesced promotion step on all currently `status:approved` flywheel tasks with
    /// `submitted_cl` (plus immediate closing of non-code/exempt and `<= last_promoted_rev` tasks).
    ///
    /// Never acquires [`Self::submit_lock`], so Batch K+1 can submit concurrently while Batch K runs.
    pub async fn run_promote_once(&self) -> Result<PromoteStepOutcome, String> {
        let _guard = self.promote_lock.lock().await;
        let cfg = self.current_config();
        if !cfg.enabled || self.is_promote_paused()? {
            return Ok(PromoteStepOutcome::Idle);
        }

        let (mut state, mut state_ver) = self.load_state()?;
        if self.caller.principal != "human:owner" {
            if let Ok(owner_id) = format_state_node_id("human:owner", STATE_PROMOTE_TRAIN_KEY) {
                if let Some(node) = self.store.node_get(&owner_id)? {
                    if !node.deleted {
                        if let Ok(owner_st) =
                            serde_json::from_value::<PromoteTrainState>(node.body)
                        {
                            let before = state.clone();
                            state.merge_control_from(&owner_st);
                            if state != before {
                                state_ver = self.save_state_in_place(&mut state, state_ver)?;
                            }
                        }
                    }
                }
            }
        }
        if state.pending_restart.is_some() {
            return self
                .reconcile_pending_restart(&mut state, &mut state_ver, &cfg)
                .await;
        }
        let approved = self.load_approved_flywheel_tasks(&cfg)?;
        if cfg.promotion.serving_rev_cmd.is_some() {
            self.reconcile_serving_rev_drift(
                &mut state,
                &mut state_ver,
                !approved.is_empty(),
                &cfg,
            )
            .await?;
        }
        if state.last_promoted_rev > 0 {
            state
                .failed_revs
                .retain(|&rev, _| rev > state.last_promoted_rev);
        }

        // 1. Immediately close exempt/non-code tasks and already-promoted tasks (submitted_cl <= last_promoted_rev).
        //    Isolate per-task closeout commit failures so one vetoed/malformed task never blocks
        //    sibling already-promoted tasks or newer submitted batches.
        let now_ms = self.store.now_ms();
        let mut already_closed = Vec::new();
        let mut first_close_err: Option<String> = None;
        let mut batch_tasks = Vec::new();
        for task in approved {
            if let Some(cl) = task_submitted_cl_num(&task) {
                if state.last_promoted_rev > 0 && cl <= state.last_promoted_rev {
                    if self.is_candidate_cooled_down(&task.id, now_ms) {
                        continue;
                    }
                    match self.close_task_promoted(
                        &task,
                        state.last_promoted_rev,
                        state.last_batch_tier.unwrap_or(BatchTier::Binary),
                        &json!({ "already_promoted": true, "promoted_rev": state.last_promoted_rev }),
                    ) {
                        Ok(true) => {
                            self.clear_candidate_cooldown(&task.id);
                            already_closed.push(task.id);
                        }
                        Ok(false) => self.clear_candidate_cooldown(&task.id),
                        Err(err) => {
                            self.record_promote_close_failure(
                                &mut state,
                                &mut state_ver,
                                &task.id,
                                &err,
                                now_ms,
                                &cfg,
                            );
                            if first_close_err.is_none() {
                                first_close_err = Some(err);
                            }
                        }
                    }
                } else {
                    batch_tasks.push((cl, task));
                }
            } else if !task_has_submitted_field(&task)
                && (has_exempt_resolution(&task.tags, &task.body)
                    || (!task_has_pending_field(&task)
                        && (is_exempt_from_landing_gate(&task.tags, &task.body)
                            || !task_touches_repo_code(&task.tags, &task.body, None, None))))
                && !self.is_candidate_cooled_down(&task.id, now_ms)
            {
                match self.close_task_exempt(&task) {
                    Ok(true) => {
                        self.clear_candidate_cooldown(&task.id);
                        already_closed.push(task.id);
                    }
                    Ok(false) => self.clear_candidate_cooldown(&task.id),
                    Err(err) => {
                        self.record_promote_close_failure(
                            &mut state,
                            &mut state_ver,
                            &task.id,
                            &err,
                            now_ms,
                            &cfg,
                        );
                        if first_close_err.is_none() {
                            first_close_err = Some(err);
                        }
                    }
                }
            }
        }

        if batch_tasks.is_empty() {
            if !already_closed.is_empty() {
                if first_close_err.is_none() && state.last_error.is_some() {
                    state.last_error = None;
                    state.updated_at_ms = now_ms;
                    let _ = self.save_state_in_place(&mut state, state_ver);
                }
                return Ok(PromoteStepOutcome::AlreadyPromotedClosed {
                    closed_tasks: already_closed,
                });
            }
            if let Some(err) = first_close_err {
                return Err(err);
            }
            return Ok(PromoteStepOutcome::Idle);
        }

        let has_promote_cmds = Self::has_promotion_commands(&cfg);
        let mut prior_blocked: Option<PriorBlockedCulprit> = None;
        let mut upstream_head: Option<u64> = None;
        if let Some(culprit_cl) = state.blocked_culprit_cl {
            let wait_tip = state.blocked_batch_tip.unwrap_or(culprit_cl);
            if state.last_promoted_rev >= culprit_cl {
                state.clear_blocked_culprit();
                state_ver = self.save_state_in_place(&mut state, state_ver)?;
            } else {
                let max_queue_rev = batch_tasks.iter().map(|(cl, _)| *cl).max().unwrap_or(0);
                let ext_head = if has_promote_cmds {
                    self.probe_upstream_head(wait_tip.max(max_queue_rev), &state, &cfg)
                        .await
                } else {
                    None
                };
                let latest_rev = max_queue_rev.max(ext_head.unwrap_or(0));
                if latest_rev > wait_tip {
                    // Keep `blocked_culprit_cl` intact until `latest_rev` (or a newer passing
                    // prefix above `wait_tip`) actually promotes: if `latest_rev` still fails, we
                    // advance `blocked_batch_tip` without rebuilding or falsely blaming innocent
                    // commits already deferred in `(culprit_cl, wait_tip]`.
                    prior_blocked = Some(PriorBlockedCulprit::from_state(&state, culprit_cl));
                    upstream_head = ext_head.filter(|&h| h > max_queue_rev);
                } else {
                    batch_tasks.retain(|(cl, _)| *cl < culprit_cl);
                    if batch_tasks.is_empty() {
                        if !already_closed.is_empty() {
                            return Ok(PromoteStepOutcome::AlreadyPromotedClosed {
                                closed_tasks: already_closed,
                            });
                        }
                        return Ok(PromoteStepOutcome::DeferredBehindCulprit {
                            culprit_cl,
                            blocked_batch_tip: wait_tip,
                        });
                    }
                }
            }
        }

        // Do not run promotion train when no promote/verify commands are configured (manual closing).
        if !has_promote_cmds {
            if already_closed.is_empty() {
                return Ok(PromoteStepOutcome::Idle);
            }
            return Ok(PromoteStepOutcome::AlreadyPromotedClosed {
                closed_tasks: already_closed,
            });
        }

        batch_tasks.sort_by_key(|(cl, _)| *cl);
        let max_queue_rev = batch_tasks.last().expect("batch_tasks non-empty").0;
        let promoting_below_culprit =
            prior_blocked.is_none() && state.blocked_culprit_cl.is_some();
        let in_failure_window = prior_blocked.is_some()
            || !state.failed_revs.is_empty()
            || state.consecutive_canary_failures > 0;
        if upstream_head.is_none() && !promoting_below_culprit && in_failure_window {
            upstream_head = self.probe_upstream_head(max_queue_rev, &state, &cfg).await;
        }

        let mut culprit_floor =
            prior_blocked.and_then(|p| p.culprit_tier.map(|t| (p.culprit_cl, t)));
        let mut batch_cls = unique_batch_revs(&batch_tasks, upstream_head);
        let mut target_rev = *batch_cls.last().expect("batch_cls non-empty");
        let mut tip_task = batch_tasks.last().expect("batch_tasks non-empty").1.clone();

        let cooldown_now_ms = self.store.now_ms();
        let cooldown_until_ms = binary_cooldown_until_ms(&state, &cfg, cooldown_now_ms);
        let defer_key: DeferredBinaryKey = (state.last_promoted_rev, target_rev, culprit_floor);
        if let Some(until_ms) = cooldown_until_ms {
            if self.is_deferred_binary_cached(defer_key, until_ms, cooldown_now_ms) {
                return Ok(deferred_cooldown_outcome(
                    already_closed,
                    target_rev,
                    until_ms,
                ));
            }
        } else {
            self.set_deferred_binary_cache(None);
        }

        let (mut tier, mut max_binary_cl, diff_ok) = self
            .classify_batch_with_floor_status(
                state.last_promoted_rev,
                target_rev,
                state.last_promoted_binary_rev,
                &batch_cls,
                culprit_floor,
                &cfg,
            )
            .await?;

        if tier == BatchTier::Binary {
            let defer_now_ms = self.store.now_ms();
            if let Some(until_ms) = binary_cooldown_until_ms(&state, &cfg, defer_now_ms) {
                // Full-cooldown cache on `diff_ok == true`; bounded retry backoff on
                // `diff_ok == false` so transient `diff_range` errors cannot pin a
                // `UiOnly`/`DocsOnly` batch for the full cooldown while persistent errors
                // (e.g. range overflow) avoid per-tick `diff_range` and trace-event churn.
                let retry_after_ms = (!diff_ok).then(|| {
                    defer_now_ms
                        .saturating_add(DIFF_RANGE_ERROR_RETRY_BACKOFF_MS)
                        .min(until_ms)
                });
                let already_emitted = self.record_deferred_binary_cache(DeferredBinaryCacheEntry {
                    key: defer_key,
                    cooldown_until_ms: until_ms,
                    retry_after_ms,
                });
                if !already_emitted {
                    let _ = self.emit_flywheel_event_pub(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        &format!("rev:{target_rev}"),
                        json!({
                            "action": ACTION_BINARY_COOLDOWN_DEFERRED,
                            "from_rev": state.last_promoted_rev,
                            "target_rev": target_rev,
                            "last_binary_promoted_at_ms": state.last_binary_promoted_at_ms,
                            "cooldown_until_ms": until_ms,
                            "cooldown_secs": cfg.promotion.binary_promote_cooldown_secs,
                            "batch_cls": batch_cls,
                        }),
                    );
                }
                return Ok(deferred_cooldown_outcome(
                    already_closed,
                    target_rev,
                    until_ms,
                ));
            }
        }
        self.set_deferred_binary_cache(None);

        // Even on a clean window, check upstream `HEAD` before starting a full binary build so an
        // already-landed upstream forward-fix skips building superseded intermediate revisions.
        if upstream_head.is_none()
            && !promoting_below_culprit
            && !in_failure_window
            && tier == BatchTier::Binary
        {
            if let Some(ext_head) = self.probe_upstream_head(target_rev, &state, &cfg).await {
                upstream_head = Some(ext_head);
                batch_cls = unique_batch_revs(&batch_tasks, upstream_head);
                target_rev = ext_head;
                (tier, max_binary_cl) = self
                    .classify_batch_with_floor(
                        state.last_promoted_rev,
                        target_rev,
                        state.last_promoted_binary_rev,
                        &batch_cls,
                        culprit_floor,
                        &cfg,
                    )
                    .await?;
            }
        }

        let promote_batch_id = self.alloc_next_batch_seq();
        let promote_started_ms = self.store.now_ms();
        let _active_guard = ActivePromoteGuard::set(
            &self.active_promote,
            &self.last_promote_ended_at_ms,
            &self.store,
            ActivePromoteBatch {
                batch_id: promote_batch_id,
                target_rev,
                started_at_ms: promote_started_ms,
            },
        );

        let mut head_probes_remaining = MAX_HEAD_PROBES_PER_STEP;
        let mut had_in_step_head_advance = false;
        let mut used_upstream_head = upstream_head.is_some();
        let mut failed_step_revs: BTreeSet<u64> = BTreeSet::new();

        loop {
            match self
                .execute_batch_promotion(
                    BatchPromoteTarget {
                        batch_id: promote_batch_id,
                        from_rev: state.last_promoted_rev,
                        to_rev: target_rev,
                        tier,
                        min_binary_cl: max_binary_cl,
                        tip_task: &tip_task,
                        batch_cls: &batch_cls,
                    },
                    &cfg,
                )
                .await
            {
                Ok(receipt) => {
                    return self.finalize_promoted_batch(
                        &mut state,
                        &mut state_ver,
                        PromotedBatchCommit {
                            batch_id: promote_batch_id,
                            started_ms: promote_started_ms,
                            target_rev,
                            max_binary_cl,
                            tier,
                            batch_cls: &batch_cls,
                            receipt: &receipt,
                            already_closed,
                            prior_blocked,
                            force_fast_forward_trace: had_in_step_head_advance
                                || used_upstream_head,
                        },
                        &cfg,
                    );
                }
                Err(BatchPromoteErr::Paused) => {
                    if !already_closed.is_empty() {
                        return Ok(PromoteStepOutcome::AlreadyPromotedClosed {
                            closed_tasks: already_closed,
                        });
                    }
                    return Ok(PromoteStepOutcome::Idle);
                }
                Err(BatchPromoteErr::TempFail(error)) => {
                    self.record_tempfail_diagnostic(&mut state, state_ver, &error);
                    return Ok(PromoteStepOutcome::TempFail { error });
                }
                Err(BatchPromoteErr::Fatal { error, rolled_back }) => {
                    record_failed_rev(&mut state, target_rev, &error);
                    failed_step_revs.insert(target_rev);
                    state.last_error = Some(error.clone());
                    state.updated_at_ms = self.store.now_ms();
                    state_ver = self.save_state_in_place(&mut state, state_ver)?;
                    let paused_mid_step = self.is_promote_paused().unwrap_or(false);

                    // HEAD-first fast-forward: if a newer revision landed while `target_rev` was
                    // staging/verifying, probe `latest_rev` (`HEAD`) before spending builds
                    // bisecting superseded older revisions (skipped if paused mid-batch).
                    if !paused_mid_step && head_probes_remaining > 0 {
                        if let Some((new_head, refreshed_tasks, is_ext)) = self
                            .discover_newer_head_rev(&state, target_rev, &cfg)
                            .await?
                        {
                            head_probes_remaining -= 1;
                            had_in_step_head_advance = true;
                            used_upstream_head = is_ext;
                            if prior_blocked.is_none() {
                                if let Some(c) =
                                    state.blocked_culprit_cl.filter(|&c| new_head >= c)
                                {
                                    prior_blocked =
                                        Some(PriorBlockedCulprit::from_state(&state, c));
                                    culprit_floor =
                                        state.blocked_culprit_tier.map(|t| (c, t));
                                }
                            }
                            batch_tasks = refreshed_tasks;
                            batch_cls =
                                unique_batch_revs(&batch_tasks, is_ext.then_some(new_head));
                            target_rev = new_head;
                            tip_task = batch_tasks.last().expect("batch_tasks non-empty").1.clone();
                            (tier, max_binary_cl) = self
                                .classify_batch_with_floor(
                                    state.last_promoted_rev,
                                    target_rev,
                                    state.last_promoted_binary_rev,
                                    &batch_cls,
                                    culprit_floor,
                                    &cfg,
                                )
                                .await?;
                            self.update_active_promote_target(target_rev);
                            continue;
                        }
                    }

                    let prior_overridden =
                        prior_blocked.is_some_and(|p| p.is_overridden_in(&state));
                    let bisect_lo = prior_blocked
                        .map_or(0, |p| batch_cls.partition_point(|&rev| rev <= p.wait_tip));
                    if !paused_mid_step
                        && !prior_overridden
                        && cfg.promotion.auto_bisect
                        && bisect_lo + 1 < batch_cls.len()
                    {
                        // Retain earlier failed in-step revisions (including upstream `HEAD`
                        // probes) strictly inside `BisectBatch` so bisection can clamp `hi` to the
                        // earliest known failure without inflating `diff_range` `batch_cls` on
                        // newer `HEAD` advances.
                        let mut bisect_cls: BTreeSet<u64> = batch_cls.into_iter().collect();
                        let bisect_floor = prior_blocked
                            .map_or(state.last_promoted_rev, |p| {
                                p.wait_tip.max(state.last_promoted_rev)
                            });
                        bisect_cls.extend(failed_step_revs.into_iter().filter(|&rev| {
                            rev > bisect_floor
                                && rev <= target_rev
                                && state.failed_revs.contains_key(&rev)
                        }));
                        let bisect_ctx = BisectBatch {
                            batch_id: promote_batch_id,
                            started_ms: promote_started_ms,
                            batch_cls: bisect_cls.into_iter().collect(),
                            batch_tasks,
                            tier,
                            rolled_back,
                            orig_error: error,
                            closed_tasks: already_closed,
                            prior_blocked,
                            head_probes_remaining,
                        };
                        return self
                            .handle_batch_bisect(&mut state, &mut state_ver, bisect_ctx, &cfg)
                            .await;
                    }

                    if let Some(prior) = prior_blocked {
                        return self.defer_behind_prior_culprit(
                            &mut state,
                            &mut state_ver,
                            DeferredTailFailure {
                                batch_id: promote_batch_id,
                                prior,
                                target_rev,
                                tier,
                                rolled_back,
                                error,
                                batch_tasks: &batch_tasks,
                            },
                        );
                    }

                    state.consecutive_canary_failures =
                        state.consecutive_canary_failures.saturating_add(1);
                    state.last_error = Some(error.clone());
                    state.updated_at_ms = self.store.now_ms();
                    let threshold = cfg.promotion.max_canary_failures.max(1);
                    if state.consecutive_canary_failures >= threshold {
                        state.consecutive_canary_failures = 0;
                        self.save_state_in_place(&mut state, state_ver)?;
                        for (_, task) in &batch_tasks {
                            self.mark_task_blocked_promote(task, &error, false)?;
                        }
                    } else {
                        self.save_state_in_place(&mut state, state_ver)?;
                    }
                    let batch_refs: Vec<&Node> = batch_tasks.iter().map(|(_, n)| n).collect();
                    let (task_ids, fast_track_task_ids) =
                        collect_batch_task_attribution(&batch_refs);
                    let outcome = if rolled_back {
                        PromoteTraceOutcome::Rollback
                    } else {
                        PromoteTraceOutcome::CanaryFailed
                    };
                    let failure = classify_promote_failure(&error);
                    let _ = self.emit_flywheel_event_pub(
                        EVENT_TRACE_PROMOTE_TRAIN,
                        &format!("batch:{promote_batch_id}"),
                        json!({
                            "batch_id": promote_batch_id,
                            "outcome": outcome.as_str(),
                            "rollback": rolled_back,
                            "canary_failed": !rolled_back,
                            "tier": tier.as_str(),
                            "culprit_class": failure.culprit_class,
                            "failed_targets": failure.failed_targets,
                            "target_rev": target_rev,
                            "task_id": task_ids.first().cloned(),
                            "task_ids": task_ids,
                            "fast_track_task_ids": fast_track_task_ids,
                            "error": error,
                        }),
                    );
                    return Ok(PromoteStepOutcome::Failed { error });
                }
            }
        }
    }

    fn has_promotion_commands(cfg: &FlywheelConfig) -> bool {
        cfg.promotion.stage_dev_cmd.is_some()
            || cfg.promotion.promote_main_cmd.is_some()
            || cfg.promotion.ui_promote_cmd.is_some()
            || cfg.promotion.docs_verify_cmd.is_some()
    }

    fn update_active_promote_target(&self, target_rev: u64) {
        if let Ok(mut slot) = self.active_promote.lock() {
            if let Some(active) = slot.as_mut() {
                active.target_rev = target_rev;
            }
        }
    }

    async fn probe_upstream_head(
        &self,
        after_rev: u64,
        state: &PromoteTrainState,
        cfg: &FlywheelConfig,
    ) -> Option<u64> {
        let blocked_tip = state
            .blocked_culprit_cl
            .map_or(0, |c| state.blocked_batch_tip.unwrap_or(c));
        let floor = after_rev.max(state.last_promoted_rev).max(blocked_tip);
        self.promote_runner
            .latest_rev(floor, cfg)
            .await
            .ok()
            .flatten()
            .filter(|&rev| rev > floor && !state.failed_revs.contains_key(&rev))
    }

    async fn discover_newer_head_rev(
        &self,
        state: &PromoteTrainState,
        after_rev: u64,
        cfg: &FlywheelConfig,
    ) -> Result<Option<(u64, Vec<(u64, Node)>, bool)>, String> {
        let mut refreshed: Vec<(u64, Node)> = self
            .load_approved_flywheel_tasks(cfg)?
            .into_iter()
            .filter_map(|task| {
                let cl = task_submitted_cl_num(&task)?;
                (state.last_promoted_rev == 0 || cl > state.last_promoted_rev)
                    .then_some((cl, task))
            })
            .collect();
        if refreshed.is_empty() {
            return Ok(None);
        }
        refreshed.sort_by_key(|(cl, _)| *cl);
        let max_queue_rev = refreshed.last().expect("refreshed non-empty").0;
        if let Some(culprit_cl) = state.blocked_culprit_cl {
            let wait_tip = state.blocked_batch_tip.unwrap_or(culprit_cl);
            if let Some(ext_head) = self
                .probe_upstream_head(after_rev.max(max_queue_rev).max(wait_tip), state, cfg)
                .await
            {
                return Ok(Some((ext_head, refreshed, true)));
            }
            if max_queue_rev > wait_tip
                && max_queue_rev > after_rev
                && !state.failed_revs.contains_key(&max_queue_rev)
            {
                return Ok(Some((max_queue_rev, refreshed, false)));
            }
            if after_rev < culprit_cl {
                refreshed.retain(|(cl, _)| *cl < culprit_cl);
                if let Some(&(below_max, _)) = refreshed.last() {
                    if below_max > after_rev && !state.failed_revs.contains_key(&below_max) {
                        return Ok(Some((below_max, refreshed, false)));
                    }
                }
            }
            return Ok(None);
        }
        if let Some(ext_head) = self
            .probe_upstream_head(after_rev.max(max_queue_rev), state, cfg)
            .await
        {
            return Ok(Some((ext_head, refreshed, true)));
        }
        if max_queue_rev > after_rev && !state.failed_revs.contains_key(&max_queue_rev) {
            return Ok(Some((max_queue_rev, refreshed, false)));
        }
        Ok(None)
    }

    fn collect_skipped_revs(
        state: &PromoteTrainState,
        from_rev: u64,
        target_rev: u64,
        batch_cls: &[u64],
        prior_blocked: Option<PriorBlockedCulprit>,
    ) -> (Vec<u64>, Vec<u64>) {
        let mut failed_set = BTreeSet::new();
        for &rev in state.failed_revs.keys() {
            if rev > from_rev && rev < target_rev {
                failed_set.insert(rev);
            }
        }
        if let Some(prior) = prior_blocked {
            if prior.culprit_cl > from_rev && prior.culprit_cl < target_rev {
                failed_set.insert(prior.culprit_cl);
            }
        }
        let mut skipped_set = failed_set.clone();
        for &rev in batch_cls {
            if rev > from_rev && rev < target_rev {
                skipped_set.insert(rev);
            }
        }
        (
            skipped_set.into_iter().collect(),
            failed_set.into_iter().collect(),
        )
    }

    fn finalize_promoted_batch(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        commit: PromotedBatchCommit<'_>,
        cfg: &FlywheelConfig,
    ) -> Result<PromoteStepOutcome, String> {
        if commit.tier == BatchTier::Binary && receipt_restart_pending(commit.receipt) {
            if cfg.promotion.serving_rev_cmd.is_some() {
                return self.defer_pending_restart(state, state_ver, commit);
            }
            eprintln!(
                "[flywheel.promote_lane] promote_main_cmd returned restart_pending=true for rev/{} without flywheel.promotion.serving_rev_cmd configured; committing synchronously",
                commit.target_rev
            );
        }
        self.commit_promoted_batch(state, state_ver, commit, cfg)
    }

    fn defer_pending_restart(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        commit: PromotedBatchCommit<'_>,
    ) -> Result<PromoteStepOutcome, String> {
        let now_ms = self.store.now_ms();
        let from_rev = state.last_promoted_rev;
        let pre_restart_boot_id = receipt_pre_restart_boot_id(commit.receipt)
            .or_else(|| self.cached_serving_boot_id());
        let pending = PendingRestartPromotion {
            target_rev: commit.target_rev,
            max_binary_cl: commit.max_binary_cl,
            from_rev,
            batch_id: commit.batch_id,
            batch_cls: commit.batch_cls.to_vec(),
            started_ms: commit.started_ms,
            requested_at_ms: now_ms,
            pre_restart_boot_id: pre_restart_boot_id.clone(),
            receipt: commit.receipt.clone(),
            prior_blocked_culprit_cl: commit.prior_blocked.map(|p| p.culprit_cl),
            prior_blocked_wait_tip: commit.prior_blocked.map(|p| p.wait_tip),
            prior_blocked_tier: commit.prior_blocked.and_then(|p| p.culprit_tier),
            force_fast_forward_trace: commit.force_fast_forward_trace,
        };
        state.next_batch_seq = state.next_batch_seq.max(commit.batch_id);
        state.pending_restart = Some(pending);
        state.updated_at_ms = now_ms;
        *state_ver = self.save_state_in_place(state, *state_ver)?;

        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("batch:{}", commit.batch_id),
            json!({
                "action": ACTION_RESTART_VERIFICATION_PENDING,
                "batch_id": commit.batch_id,
                "from_rev": from_rev,
                "target_rev": commit.target_rev,
                "max_binary_cl": commit.max_binary_cl,
                "batch_cls": commit.batch_cls,
                "pre_restart_boot_id": pre_restart_boot_id,
                "tier": BatchTier::Binary.as_str(),
            }),
        );
        Ok(PromoteStepOutcome::PendingRestartVerification {
            batch_id: commit.batch_id,
            target_rev: commit.target_rev,
            from_rev,
            elapsed_ms: 0,
        })
    }

    async fn reconcile_pending_restart(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        cfg: &FlywheelConfig,
    ) -> Result<PromoteStepOutcome, String> {
        let Some(pending) = state.pending_restart.clone() else {
            return Ok(PromoteStepOutcome::Idle);
        };
        let now_ms = self.store.now_ms();
        let timeout_ms = restart_verify_timeout_ms(cfg.promotion.canary_timeout_secs);
        let probe_outcome = if cfg.promotion.serving_rev_cmd.is_some() {
            self.promote_runner.probe_serving_rev(cfg).await
        } else {
            Ok(None)
        };
        match &probe_outcome {
            Ok(Some(p)) => self.record_serving_rev_probe(now_ms, Some(p.clone())),
            Ok(None) | Err(_) => self.record_serving_rev_probe(now_ms, None),
        }
        let decision = match &probe_outcome {
            Ok(opt) => evaluate_pending_restart(&pending, Ok(opt.as_ref()), now_ms, timeout_ms),
            Err(err) => evaluate_pending_restart(&pending, Err(err.as_str()), now_ms, timeout_ms),
        };
        match decision {
            RestartVerifyDecision::StillPending { elapsed_ms, .. } => {
                Ok(PromoteStepOutcome::PendingRestartVerification {
                    batch_id: pending.batch_id,
                    target_rev: pending.target_rev,
                    from_rev: pending.from_rev,
                    elapsed_ms,
                })
            }
            RestartVerifyDecision::Confirmed {
                serving_rev,
                boot_id,
            } => {
                state.pending_restart = None;
                let mut verified_receipt = pending.receipt.clone();
                if let Some(obj) = verified_receipt.as_object_mut() {
                    obj.insert("restart_verified".to_string(), json!(true));
                    obj.insert("verified_serving_rev".to_string(), json!(serving_rev));
                    if let Some(ref bid) = boot_id {
                        obj.insert("verified_boot_id".to_string(), json!(bid));
                    }
                    obj.insert("verified_at_ms".to_string(), json!(now_ms));
                }
                let prior_blocked = pending.prior_blocked_culprit_cl.map(|culprit_cl| {
                    PriorBlockedCulprit {
                        culprit_cl,
                        wait_tip: pending.prior_blocked_wait_tip.unwrap_or(culprit_cl),
                        culprit_tier: pending.prior_blocked_tier,
                        override_seq_at_capture: state.override_culprit_seq,
                    }
                });
                self.commit_promoted_batch(
                    state,
                    state_ver,
                    PromotedBatchCommit {
                        batch_id: pending.batch_id,
                        started_ms: pending.started_ms,
                        target_rev: pending.target_rev,
                        max_binary_cl: pending.max_binary_cl,
                        tier: BatchTier::Binary,
                        batch_cls: &pending.batch_cls,
                        receipt: &verified_receipt,
                        already_closed: Vec::new(),
                        prior_blocked,
                        force_fast_forward_trace: pending.force_fast_forward_trace,
                    },
                    cfg,
                )
            }
            RestartVerifyDecision::Rollback {
                kind,
                reason,
                serving_rev,
                boot_id,
            } => {
                state.pending_restart = None;
                match serving_rev.filter(|&r| r > 0) {
                    Some(srev)
                        if state.last_promoted_binary_rev > 0
                            && srev < state.last_promoted_binary_rev =>
                    {
                        state.last_promoted_binary_rev = srev;
                        state.last_promoted_rev = pending.from_rev.min(srev);
                    }
                    Some(srev) if state.last_promoted_binary_rev == 0 => {
                        state.last_promoted_rev = pending.from_rev.min(srev);
                    }
                    _ => {
                        state.last_promoted_rev = pending.from_rev;
                    }
                }
                record_failed_rev(state, pending.target_rev, &reason);
                state.consecutive_canary_failures =
                    state.consecutive_canary_failures.saturating_add(1);
                let culprit_cl = rollback_culprit_cl(&pending, state.last_promoted_rev);
                let wait_tip = pending
                    .prior_blocked_wait_tip
                    .unwrap_or(culprit_cl)
                    .max(pending.target_rev);
                let merged_tier = state
                    .blocked_culprit_tier
                    .map_or(BatchTier::Binary, |t| t.max(BatchTier::Binary));
                state.set_blocked_culprit(culprit_cl, wait_tip, merged_tier, now_ms);
                state.last_error = Some(truncate_cached_failure_error(&reason));
                state.updated_at_ms = now_ms;
                *state_ver = self.save_state_in_place(state, *state_ver)?;
                self.set_deferred_binary_cache(None);

                let approved = self.load_approved_flywheel_tasks(cfg).unwrap_or_default();
                let batch_refs: Vec<&Node> = approved
                    .iter()
                    .filter(|task| {
                        task_submitted_cl_num(task).is_some_and(|cl| {
                            cl > state.last_promoted_rev && cl <= pending.target_rev
                        })
                    })
                    .collect();
                let (task_ids, fast_track_task_ids) =
                    collect_batch_task_attribution(&batch_refs);
                let failure = classify_promote_failure(&reason);
                let culprit_class = failure
                    .culprit_class
                    .unwrap_or_else(|| kind.default_culprit_class().to_string());
                let _ = self.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("batch:{}", pending.batch_id),
                    json!({
                        "action": ACTION_RESTART_ROLLBACK_DETECTED,
                        "batch_id": pending.batch_id,
                        "outcome": PromoteTraceOutcome::Rollback.as_str(),
                        "rollback": true,
                        "canary_failed": false,
                        "rollback_kind": kind.as_str(),
                        "tier": BatchTier::Binary.as_str(),
                        "culprit_class": culprit_class,
                        "failed_targets": failure.failed_targets,
                        "from_rev": pending.from_rev,
                        "target_rev": pending.target_rev,
                        "serving_rev": serving_rev,
                        "boot_id": boot_id,
                        "pre_restart_boot_id": pending.pre_restart_boot_id,
                        "blocked_culprit_cl": culprit_cl,
                        "blocked_batch_tip": wait_tip,
                        "consecutive_canary_failures": state.consecutive_canary_failures,
                        "task_id": task_ids.first().cloned(),
                        "task_ids": task_ids,
                        "fast_track_task_ids": fast_track_task_ids,
                        "error": reason,
                    }),
                );

                let alert_id = rollback_alert_node_id(pending.batch_id, pending.target_rev);
                let alert_text = format!(
                    "[flywheel] detached-restart promotion rollback for batch {} (rev/{} -> target rev/{}, serving_rev={:?}): {}. Holding culprit rev/{} (tip rev/{}) until a newer fix lands; tasks remain status:approved.",
                    pending.batch_id,
                    pending.from_rev,
                    pending.target_rev,
                    serving_rev,
                    reason,
                    culprit_cl,
                    wait_tip,
                );
                let _ = emit_deduped_lead_alert(
                    self.store.as_ref(),
                    &self.caller,
                    &alert_id,
                    ACTION_RESTART_ROLLBACK_DETECTED,
                    &alert_text,
                    json!({
                        "batch_id": pending.batch_id,
                        "from_rev": pending.from_rev,
                        "target_rev": pending.target_rev,
                        "serving_rev": serving_rev,
                        "rollback_kind": kind.as_str(),
                        "blocked_culprit_cl": culprit_cl,
                        "blocked_batch_tip": wait_tip,
                    }),
                    now_ms,
                );
                Ok(PromoteStepOutcome::Failed { error: reason })
            }
        }
    }

    async fn reconcile_serving_rev_drift(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        has_work: bool,
        cfg: &FlywheelConfig,
    ) -> Result<(), String> {
        let now_ms = self.store.now_ms();
        let should_probe = self
            .serving_rev_cache
            .lock()
            .map_or(true, |cache| cache.should_probe(now_ms, has_work));
        let probe_opt = if should_probe {
            match self.promote_runner.probe_serving_rev(cfg).await {
                Ok(Some(probe)) => {
                    self.record_serving_rev_probe(now_ms, Some(probe.clone()));
                    Some(probe)
                }
                Ok(None) => {
                    self.record_serving_rev_probe(now_ms, None);
                    None
                }
                Err(err) => {
                    eprintln!(
                        "[flywheel.promote_lane] serving_rev_cmd probe failed (skipping drift clamp): {err}"
                    );
                    self.record_serving_rev_probe(now_ms, None);
                    None
                }
            }
        } else {
            self.serving_rev_cache
                .lock()
                .ok()
                .and_then(|cache| cache.cached_ready_probe().cloned())
        };
        let Some(probe) = probe_opt else {
            return Ok(());
        };
        if let Some(advance) = evaluate_serving_rev_advance(state, &probe) {
            state.last_promoted_binary_rev = advance.serving_rev;
            state.last_promoted_rev = advance.next_promoted_rev;
            if advance.serving_rev >= advance.previous_promoted_rev {
                state.last_batch_tier = Some(BatchTier::Binary);
            }
            state.consecutive_canary_failures = 0;
            if state
                .blocked_culprit_cl
                .is_some_and(|c| advance.next_promoted_rev >= c)
            {
                state.clear_blocked_culprit();
            }
            state
                .failed_revs
                .retain(|&rev, _| rev > advance.next_promoted_rev);
            if state.blocked_culprit_cl.is_none() {
                state.last_error = None;
            }
            state.updated_at_ms = now_ms;
            *state_ver = self.save_state_in_place(state, *state_ver)?;
            self.set_deferred_binary_cache(None);

            let _ = self.emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                &format!("rev:{}", advance.serving_rev),
                json!({
                    "action": ACTION_SERVING_REV_ADVANCED,
                    "rollback": false,
                    "serving_rev": advance.serving_rev,
                    "previous_promoted_rev": advance.previous_promoted_rev,
                    "previous_promoted_binary_rev": advance.previous_promoted_binary_rev,
                    "next_promoted_rev": advance.next_promoted_rev,
                    "boot_id": advance.boot_id,
                }),
            );
            return Ok(());
        }
        let Some(drift) = evaluate_serving_rev_drift(state, &probe) else {
            return Ok(());
        };

        let msg = format!(
            "serving revision drift detected: live serving_rev={} < last_promoted_binary_rev={} (clamped last_promoted_rev {} -> {})",
            drift.serving_rev,
            drift.previous_promoted_binary_rev,
            drift.previous_promoted_rev,
            drift.clamped_promoted_rev,
        );
        state.last_promoted_binary_rev = drift.serving_rev;
        state.last_promoted_rev = drift.clamped_promoted_rev;
        state.last_error = Some(truncate_cached_failure_error(&msg));
        state.updated_at_ms = now_ms;
        *state_ver = self.save_state_in_place(state, *state_ver)?;
        self.set_deferred_binary_cache(None);

        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("rev:{}", drift.serving_rev),
            json!({
                "action": ACTION_SERVING_REV_DRIFT_CLAMPED,
                "rollback": false,
                "serving_rev": drift.serving_rev,
                "previous_promoted_rev": drift.previous_promoted_rev,
                "previous_promoted_binary_rev": drift.previous_promoted_binary_rev,
                "clamped_promoted_rev": drift.clamped_promoted_rev,
                "boot_id": drift.boot_id,
                "error": msg,
            }),
        );

        let alert_id = drift_alert_node_id(drift.serving_rev, drift.previous_promoted_binary_rev);
        let alert_text = format!(
            "[flywheel] {msg}. Watermarks clamped before task closeout to prevent false status:done transitions."
        );
        let _ = emit_deduped_lead_alert(
            self.store.as_ref(),
            &self.caller,
            &alert_id,
            ACTION_SERVING_REV_DRIFT_CLAMPED,
            &alert_text,
            json!({
                "serving_rev": drift.serving_rev,
                "previous_promoted_rev": drift.previous_promoted_rev,
                "previous_promoted_binary_rev": drift.previous_promoted_binary_rev,
                "clamped_promoted_rev": drift.clamped_promoted_rev,
                "boot_id": drift.boot_id,
            }),
            now_ms,
        );
        Ok(())
    }

    fn record_serving_rev_probe(&self, now_ms: i64, probe: Option<ServingRevProbe>) {
        if let Ok(mut cache) = self.serving_rev_cache.lock() {
            cache.record_probe(now_ms, probe);
        }
    }

    fn cached_serving_boot_id(&self) -> Option<String> {
        self.serving_rev_cache
            .lock()
            .ok()
            .and_then(|cache| cache.cached_boot_id())
    }

    fn invalidate_serving_rev_cache_below(&self, min_binary_rev: u64) {
        if let Ok(mut cache) = self.serving_rev_cache.lock() {
            cache.invalidate_below(min_binary_rev);
        }
    }

    fn commit_promoted_batch(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        commit: PromotedBatchCommit<'_>,
        cfg: &FlywheelConfig,
    ) -> Result<PromoteStepOutcome, String> {
        let PromotedBatchCommit {
            batch_id,
            started_ms,
            target_rev,
            max_binary_cl,
            tier,
            batch_cls,
            receipt,
            already_closed,
            prior_blocked,
            force_fast_forward_trace,
        } = commit;
        let from_rev = state.last_promoted_rev;
        let (skipped_revs, skipped_failed_revs) =
            Self::collect_skipped_revs(state, from_rev, target_rev, batch_cls, prior_blocked);
        let emit_fast_forward = force_fast_forward_trace
            || prior_blocked.is_some()
            || !skipped_failed_revs.is_empty();

        let now_ms = self.store.now_ms();
        let promote_ms = (now_ms - started_ms).max(0) as u64;
        state.last_promoted_rev = target_rev;
        state.last_promoted_binary_rev = state.last_promoted_binary_rev.max(max_binary_cl);
        if tier == BatchTier::Binary {
            state.last_binary_promoted_at_ms = Some(now_ms);
            self.invalidate_serving_rev_cache_below(state.last_promoted_binary_rev);
        }
        state.next_batch_seq = state.next_batch_seq.max(batch_id);
        state.consecutive_canary_failures = 0;
        if state.blocked_culprit_cl.is_some_and(|c| target_rev >= c) {
            state.clear_blocked_culprit();
        }
        state.failed_revs.retain(|&rev, _| rev > target_rev);
        state.last_batch_tier = Some(tier);
        state.last_error = None;
        state.updated_at_ms = self.store.now_ms();
        *state_ver = self.save_state_in_place(state, *state_ver)?;

        let mut closed = already_closed;
        let batch_closed = self.close_tasks_up_to(target_rev, tier, receipt, cfg)?;
        let _ = self.emit_flywheel_event_pub(
            EVENT_BATCH_PROMOTED,
            &format!("batch:{batch_id}"),
            json!({
                "batch_id": batch_id,
                "rev": target_rev,
                "max_binary_cl": state.last_promoted_binary_rev,
                "tier": tier.as_str(),
                "tasks": batch_closed,
                "promote_ms": promote_ms,
            }),
        );
        if emit_fast_forward {
            let _ = self.emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                &format!("batch:{batch_id}"),
                json!({
                    "batch_id": batch_id,
                    "outcome": PromoteTraceOutcome::HeadFastForward.as_str(),
                    "rollback": false,
                    "canary_failed": false,
                    "tier": tier.as_str(),
                    "from_rev": from_rev,
                    "target_rev": target_rev,
                    "last_promoted_rev": target_rev,
                    "max_binary_cl": state.last_promoted_binary_rev,
                    "skipped_revs": skipped_revs,
                    "skipped_failed_revs": skipped_failed_revs,
                    "task_ids": batch_closed,
                    "promote_ms": promote_ms,
                }),
            );
        }
        closed.extend(batch_closed);
        Ok(PromoteStepOutcome::Promoted {
            target_rev,
            max_binary_cl: state.last_promoted_binary_rev,
            tier,
            closed_tasks: closed,
        })
    }

    fn defer_behind_prior_culprit(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        failure_ctx: DeferredTailFailure<'_>,
    ) -> Result<PromoteStepOutcome, String> {
        let DeferredTailFailure {
            batch_id,
            prior,
            target_rev,
            tier,
            rolled_back,
            error,
            batch_tasks,
        } = failure_ctx;
        let new_tip = prior.wait_tip.max(target_rev);
        let now_ms = self.store.now_ms();
        state.consecutive_canary_failures = 0;
        if !prior.is_overridden_in(state) {
            let merged_tier = prior.culprit_tier.map_or(tier, |t| t.max(tier));
            state.set_blocked_culprit(prior.culprit_cl, new_tip, merged_tier, now_ms);
        }
        state.last_error = Some(error.clone());
        state.updated_at_ms = now_ms;
        *state_ver = self.save_state_in_place(state, *state_ver)?;
        let overridden = prior.is_overridden_in(state);

        let tail_refs: Vec<&Node> = batch_tasks
            .iter()
            .filter(|(cl, _)| *cl > prior.wait_tip && *cl <= new_tip)
            .map(|(_, n)| n)
            .collect();
        let (task_ids, fast_track_task_ids) = collect_batch_task_attribution(&tail_refs);
        let outcome = if rolled_back {
            PromoteTraceOutcome::Rollback
        } else {
            PromoteTraceOutcome::CanaryFailed
        };
        let failure = classify_promote_failure(&error);
        let mut payload = json!({
            "batch_id": batch_id,
            "outcome": outcome.as_str(),
            "rollback": rolled_back,
            "canary_failed": !rolled_back,
            "tier": tier.as_str(),
            "culprit_class": failure.culprit_class,
            "failed_targets": failure.failed_targets,
            "target_rev": new_tip,
            "task_id": task_ids.first().cloned(),
            "task_ids": task_ids,
            "fast_track_task_ids": fast_track_task_ids,
            "error": error,
        });
        if !overridden {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("blocked_culprit_cl".into(), json!(prior.culprit_cl));
            }
        }
        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("batch:{batch_id}"),
            payload,
        );
        if overridden {
            return Ok(PromoteStepOutcome::Failed { error });
        }
        Ok(PromoteStepOutcome::DeferredBehindCulprit {
            culprit_cl: prior.culprit_cl,
            blocked_batch_tip: new_tip,
        })
    }

    async fn classify_batch_with_floor(
        &self,
        from_rev: u64,
        to_rev: u64,
        fallback_binary_rev: u64,
        batch_cls: &[u64],
        culprit_floor: Option<(u64, BatchTier)>,
        cfg: &FlywheelConfig,
    ) -> Result<(BatchTier, u64), String> {
        let (tier, max_binary_cl, _) = self
            .classify_batch_with_floor_status(
                from_rev,
                to_rev,
                fallback_binary_rev,
                batch_cls,
                culprit_floor,
                cfg,
            )
            .await?;
        Ok((tier, max_binary_cl))
    }

    async fn classify_batch_with_floor_status(
        &self,
        from_rev: u64,
        to_rev: u64,
        fallback_binary_rev: u64,
        batch_cls: &[u64],
        culprit_floor: Option<(u64, BatchTier)>,
        cfg: &FlywheelConfig,
    ) -> Result<(BatchTier, u64, bool), String> {
        let (diff, diff_ok) = match self
            .promote_runner
            .diff_range(from_rev, to_rev, batch_cls, cfg)
            .await
        {
            Ok(diff) => (diff, true),
            Err(_) => (DiffRangeResult::default(), false),
        };
        let plugin_roots: Vec<&str> =
            cfg.promotion.plugin_roots.iter().map(String::as_str).collect();
        // `workspace_root` is still at `from_rev` prior to promotion commands syncing it to
        // `to_rev`, so classify purely from `diff.files` here to avoid `ENOENT` on newly added
        // files (`sync-docs` / `promote-ui` re-validate full on-disk regular-file invariants after
        // syncing to `to_rev`).
        let mut tier = classify_batch_tier(None, &diff.files, &plugin_roots);
        if tier == BatchTier::UiOnly && cfg.promotion.ui_promote_cmd.is_none() {
            tier = BatchTier::Binary;
        }
        let mut forced_binary_floor = None;
        if let Some((culprit_cl, floor_tier)) = culprit_floor {
            if to_rev >= culprit_cl && floor_tier > tier {
                let upgraded = if floor_tier == BatchTier::UiOnly
                    && cfg.promotion.ui_promote_cmd.is_none()
                {
                    BatchTier::Binary
                } else {
                    floor_tier
                };
                if upgraded == BatchTier::Binary && tier != BatchTier::Binary {
                    // Keep the Binary canary floor whenever a culprit failed a Binary probe,
                    // but do not advance `min_binary_cl` / `last_promoted_binary_rev` onto a
                    // culprit that `per_rev` explicitly proves is non-binary (along with every
                    // in-range batch revision), e.g. a docs-only culprit probed inside a mixed
                    // batch whose binary prefix already promoted.
                    let all_known_non_binary = std::iter::once(&culprit_cl)
                        .chain(batch_cls.iter())
                        .filter(|&&rev| rev > from_rev && rev <= to_rev)
                        .all(|rev| {
                            diff.per_rev.get(rev).is_some_and(|files| {
                                !files.is_empty()
                                    && classify_batch_tier(None, files, &plugin_roots)
                                        != BatchTier::Binary
                            })
                        });
                    if !all_known_non_binary {
                        forced_binary_floor = Some(culprit_cl);
                    }
                }
                tier = upgraded;
            }
        }
        let computed_binary_cl =
            compute_max_binary_cl(&diff.per_rev, fallback_binary_rev, None, &plugin_roots);
        let max_binary_cl = if tier == BatchTier::Binary {
            if let Some(floor_cl) = forced_binary_floor {
                computed_binary_cl.max(floor_cl)
            } else if computed_binary_cl > fallback_binary_rev
                || (!diff.per_rev.is_empty() && !diff.files.is_empty())
            {
                computed_binary_cl
            } else {
                to_rev
            }
        } else {
            computed_binary_cl
        };
        Ok((tier, max_binary_cl, diff_ok))
    }

    fn record_tempfail_diagnostic(
        &self,
        state: &mut PromoteTrainState,
        state_ver: u64,
        error: &str,
    ) {
        let bounded = truncate_cached_failure_error(error);
        if state.last_error.as_deref() == Some(bounded.as_str()) {
            return;
        }
        state.last_error = Some(bounded);
        state.updated_at_ms = self.store.now_ms();
        let _ = self.save_state_in_place(state, state_ver);
    }

    fn is_deferred_binary_cached(
        &self,
        key: DeferredBinaryKey,
        cooldown_until_ms: i64,
        now_ms: i64,
    ) -> bool {
        self.deferred_binary_cooldown
            .lock()
            .ok()
            .is_some_and(|g| {
                g.is_some_and(|entry| {
                    entry.key == key
                        && entry.cooldown_until_ms == cooldown_until_ms
                        && entry.retry_after_ms.is_none_or(|retry_at| now_ms < retry_at)
                })
            })
    }

    fn record_deferred_binary_cache(&self, entry: DeferredBinaryCacheEntry) -> bool {
        let Ok(mut g) = self.deferred_binary_cooldown.lock() else {
            return false;
        };
        let already_emitted = g.is_some_and(|prev| {
            prev.key == entry.key && prev.cooldown_until_ms == entry.cooldown_until_ms
        });
        *g = Some(entry);
        already_emitted
    }

    fn set_deferred_binary_cache(&self, entry: Option<DeferredBinaryCacheEntry>) {
        if let Ok(mut g) = self.deferred_binary_cooldown.lock() {
            *g = entry;
        }
    }

    fn active_lead_turn_actors(&self) -> Option<Vec<String>> {
        let mut actors = BTreeMap::new();
        if let Err(err) = collect_nodes_by_tag_with_exclusion(
            self.store.as_ref(),
            "actor",
            impromptu_core::state::TagExclusion {
                exclude_tags: vec![
                    crate::cleanup::TAG_RETIRED.to_string(),
                    crate::cleanup::TAG_OFFLINE.to_string(),
                ],
                ..Default::default()
            },
            &mut actors,
        ) {
            eprintln!(
                "[flywheel.promote_lane] failed querying active actors for lead drain check: {err}"
            );
            return None;
        }
        Some(
            actors
                .into_values()
                .filter(|node| {
                    (node.id == LEAD_ACTOR_NODE_ID
                        || node.id.starts_with(LEAD_FORK_ACTOR_PREFIX)
                        || has_tag(&node.tags, LEAD_FORK_OF_TAG))
                        && crate::cleanup::actor_has_live_active_turn(node)
                })
                .map(|node| node.id)
                .collect(),
        )
    }

    fn merge_train_drain_grace_secs(cfg: &FlywheelConfig, active: &ActivePrepState) -> u64 {
        let submit_s = cfg.landing.submit_timeout_secs.max(1);
        let scale = active.candidate_task_ids.len().clamp(1, 2) as u64;
        submit_s
            .saturating_mul(scale)
            .min(MAX_MERGE_TRAIN_DRAIN_GRACE_SECS)
    }

    /// Waits strictly after `verify_canary_rev` (and before `drain_active_lead_turn` /
    /// `drain_pre_promote`) for a single live, non-expired `MergeTrainState.active_prep` batch
    /// already in `rebasing` or `submitting` to finish before binary restart cutover.
    async fn drain_active_merge_train(
        &self,
        target_rev: u64,
        cfg: &FlywheelConfig,
    ) -> Result<(), BatchPromoteErr> {
        let mt_state = match self.effective_merge_train_state() {
            Ok(st) => st,
            Err(err) => {
                eprintln!(
                    "[flywheel.promote_lane] failed reading merge_train state for cutover drain: {err}"
                );
                return Ok(());
            }
        };
        let Some(initial) = mt_state.active_prep.as_ref() else {
            return Ok(());
        };
        if !crate::merge_train::is_drainable_merge_train_phase(&initial.phase) {
            return Ok(());
        }
        let initial_eval = crate::merge_train::eval_active_prep_lease(
            initial,
            mt_state.updated_at_ms,
            self.store.now_ms(),
            cfg,
        );
        if !initial_eval.is_live() {
            return Ok(());
        }
        if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
            return Err(BatchPromoteErr::Paused);
        }

        let pinned_batch_id = initial.batch_id;
        let mut last_phase = initial.phase.clone();
        let candidate_count = initial.candidate_task_ids.len();
        let grace_secs = Self::merge_train_drain_grace_secs(cfg, initial);
        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_secs(grace_secs);
        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("rev:{target_rev}"),
            json!({
                "action": ACTION_MERGE_TRAIN_DRAIN_STARTED,
                "batch_id": pinned_batch_id,
                "phase": last_phase,
                "candidates": candidate_count,
                "target_rev": target_rev,
                "grace_secs": grace_secs,
            }),
        );

        loop {
            if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
                return Err(BatchPromoteErr::Paused);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let waited_ms = now.saturating_duration_since(started).as_millis() as u64;
                let _ = self.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("rev:{target_rev}"),
                    json!({
                        "action": ACTION_MERGE_TRAIN_DRAIN_EXPIRED,
                        "batch_id": pinned_batch_id,
                        "phase": last_phase,
                        "target_rev": target_rev,
                        "grace_secs": grace_secs,
                        "waited_ms": waited_ms,
                    }),
                );
                return Ok(());
            }
            let step = (deadline - now).min(MERGE_TRAIN_DRAIN_POLL_INTERVAL);
            tokio::select! {
                () = self.stop_token.cancelled() => return Err(BatchPromoteErr::Paused),
                () = tokio::time::sleep(step) => {}
            }
            if self.is_promote_paused().unwrap_or(false) {
                return Err(BatchPromoteErr::Paused);
            }
            let exit_reason = match self.effective_merge_train_state() {
                Err(err) => {
                    eprintln!(
                        "[flywheel.promote_lane] transient merge_train state read error during drain: {err}"
                    );
                    Some("state_unreadable")
                }
                Ok(cur_state) => match cur_state.active_prep.as_ref() {
                    None => Some("cleared"),
                    Some(cur) if cur.batch_id != pinned_batch_id => Some("batch_changed"),
                    Some(cur) if !crate::merge_train::is_drainable_merge_train_phase(&cur.phase) => {
                        last_phase = cur.phase.clone();
                        Some("phase_exited")
                    }
                    Some(cur) => {
                        last_phase = cur.phase.clone();
                        crate::merge_train::eval_active_prep_lease(
                            cur,
                            cur_state.updated_at_ms,
                            self.store.now_ms(),
                            cfg,
                        )
                        .stale_reason()
                    }
                },
            };
            if let Some(reason) = exit_reason {
                let waited_ms = started.elapsed().as_millis() as u64;
                let _ = self.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("rev:{target_rev}"),
                    json!({
                        "action": ACTION_MERGE_TRAIN_DRAINED,
                        "batch_id": pinned_batch_id,
                        "phase": last_phase,
                        "reason": reason,
                        "target_rev": target_rev,
                        "waited_ms": waited_ms,
                    }),
                );
                return Ok(());
            }
        }
    }

    /// Waits right before binary cutover for any active live `agent:lead` or `agent:lead-f-*`
    /// reply-fork turn to complete, bounded by `lead_turn_drain_grace_secs` so a stuck turn can
    /// never deadlock promotion.
    async fn drain_active_lead_turn(
        &self,
        target_rev: u64,
        cfg: &FlywheelConfig,
    ) -> Result<(), BatchPromoteErr> {
        let grace_secs = cfg.promotion.lead_turn_drain_grace_secs;
        if grace_secs == 0 {
            return Ok(());
        }
        let Some(mut active) = self.active_lead_turn_actors() else {
            return Ok(());
        };
        if active.is_empty() {
            return Ok(());
        }
        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_secs(grace_secs);
        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("rev:{target_rev}"),
            json!({
                "action": ACTION_LEAD_TURN_DRAIN_STARTED,
                "actor": active[0],
                "actors": active,
                "target_rev": target_rev,
                "grace_secs": grace_secs,
            }),
        );
        loop {
            if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
                return Err(BatchPromoteErr::Paused);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let waited_ms = now.saturating_duration_since(started).as_millis() as u64;
                let _ = self.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("rev:{target_rev}"),
                    json!({
                        "action": ACTION_LEAD_TURN_DRAIN_EXPIRED,
                        "actor": active[0],
                        "actors": active,
                        "target_rev": target_rev,
                        "grace_secs": grace_secs,
                        "waited_ms": waited_ms,
                    }),
                );
                return Ok(());
            }
            let step = (deadline - now).min(LEAD_TURN_DRAIN_POLL_INTERVAL);
            tokio::select! {
                () = self.stop_token.cancelled() => return Err(BatchPromoteErr::Paused),
                () = tokio::time::sleep(step) => {}
            }
            if self.is_promote_paused().unwrap_or(false) {
                return Err(BatchPromoteErr::Paused);
            }
            if let Some(next) = self.active_lead_turn_actors() {
                active = next;
            }
            if active.is_empty() {
                let waited_ms = started.elapsed().as_millis() as u64;
                let _ = self.emit_flywheel_event_pub(
                    EVENT_TRACE_PROMOTE_TRAIN,
                    &format!("rev:{target_rev}"),
                    json!({
                        "action": ACTION_LEAD_TURN_DRAINED,
                        "target_rev": target_rev,
                        "waited_ms": waited_ms,
                    }),
                );
                return Ok(());
            }
        }
    }

    async fn execute_batch_promotion(
        &self,
        target: BatchPromoteTarget<'_>,
        cfg: &FlywheelConfig,
    ) -> Result<Value, BatchPromoteErr> {
        let BatchPromoteTarget {
            batch_id,
            from_rev,
            to_rev,
            tier,
            min_binary_cl,
            tip_task,
            batch_cls,
        } = target;
        let map_cmd_err = |e: PromoteCmdError| match e {
            PromoteCmdError::TempFail(msg) => BatchPromoteErr::TempFail(msg),
            PromoteCmdError::Fatal(msg) => BatchPromoteErr::Fatal {
                error: msg,
                rolled_back: false,
            },
        };
        match tier {
            BatchTier::DocsOnly => self
                .promote_runner
                .verify_docs(from_rev, to_rev, batch_cls, cfg)
                .await
                .map_err(map_cmd_err),
            BatchTier::UiOnly => self
                .promote_runner
                .promote_ui(from_rev, to_rev, min_binary_cl, batch_cls, cfg)
                .await
                .map_err(map_cmd_err),
            BatchTier::Binary => {
                let canary = self
                    .promote_runner
                    .verify_canary_rev(to_rev, tier, min_binary_cl, tip_task, batch_cls, cfg)
                    .await
                    .map_err(map_cmd_err)?;
                let _cutover_guard = cfg.promotion.promote_main_cmd.is_some().then(|| {
                    BinaryCutoverGuard::acquire(&self.binary_cutover_depth, &self.submit_wake)
                });
                if cfg.promotion.promote_main_cmd.is_some() {
                    self.drain_active_merge_train(to_rev, cfg).await?;
                }
                self.drain_active_lead_turn(to_rev, cfg).await?;
                if cfg.promotion.promote_main_cmd.is_some() {
                    // Persist batch_id before emitting flywheel.pre_promote when live active
                    // agents are present (avoiding promote_train.state version churn on idle-swarm
                    // repeated TempFails), so a restart after pause, repeated-error TempFail, or
                    // crash mid-cutover allocates a fresh batch_id instead of colliding with
                    // surviving agents' recent_acked history.
                    if !self.stop_token.is_cancelled()
                        && crate::pre_promote::collect_live_active_agents(self.store.as_ref())
                            .is_ok_and(|a| !a.is_empty())
                    {
                        if let Ok((mut st, ver)) = self.load_state() {
                            if st.next_batch_seq < batch_id {
                                st.next_batch_seq = batch_id;
                                if let Err(err) = self.save_state_in_place(&mut st, ver) {
                                    eprintln!(
                                        "[flywheel.pre_promote] failed persisting next_batch_seq={batch_id}: {err}"
                                    );
                                }
                            }
                        }
                    }
                    let drain_report = crate::pre_promote::drain_pre_promote(
                        crate::pre_promote::PrePromoteDrainRequest {
                            store: Arc::clone(&self.store),
                            caller: &self.caller,
                            batch_id,
                            target_rev: to_rev,
                            grace: Duration::from_secs(cfg.promotion.pre_promote_drain_grace_secs),
                            poll_interval: crate::pre_promote::DEFAULT_PRE_PROMOTE_POLL_INTERVAL,
                            stop: Some(&self.stop_token),
                        },
                        || self.is_promote_paused().unwrap_or(false),
                    )
                    .await;
                    if drain_report.outcome == crate::pre_promote::PrePromoteDrainOutcome::Cancelled
                    {
                        return Err(BatchPromoteErr::Paused);
                    }
                }
                if self.stop_token.is_cancelled() {
                    return Err(BatchPromoteErr::Paused);
                }
                if cfg.promotion.serving_rev_cmd.is_some()
                    && self.cached_serving_boot_id().is_none()
                {
                    if let Ok(Some(probe)) = self.promote_runner.probe_serving_rev(cfg).await {
                        self.record_serving_rev_probe(self.store.now_ms(), Some(probe));
                    }
                }
                match self
                    .promote_runner
                    .promote_main_rev(to_rev, tier, min_binary_cl, tip_task, batch_cls, cfg)
                    .await
                {
                    Ok(prom) => Ok(json!({
                        "tier": tier.as_str(),
                        "target_rev": to_rev,
                        "min_binary_cl": min_binary_cl,
                        "canary": canary,
                        "promote": prom,
                    })),
                    Err(PromoteCmdError::TempFail(msg)) => Err(BatchPromoteErr::TempFail(msg)),
                    Err(PromoteCmdError::Fatal(msg))
                        if is_preswap_receipt_preflight_rejection(&msg) =>
                    {
                        Err(BatchPromoteErr::TempFail(msg))
                    }
                    Err(PromoteCmdError::Fatal(msg)) => {
                        let rb_note = match self.promote_runner.rollback_main(cfg).await {
                            Ok(()) => "rollback ok".to_string(),
                            Err(e) => format!("rollback err: {e}"),
                        };
                        Err(BatchPromoteErr::Fatal {
                            error: format!("{msg}; {rb_note}"),
                            rolled_back: true,
                        })
                    }
                }
            }
        }
    }

    async fn handle_batch_bisect(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        batch: BisectBatch,
        cfg: &FlywheelConfig,
    ) -> Result<PromoteStepOutcome, String> {
        let BisectBatch {
            batch_id,
            started_ms,
            mut batch_cls,
            mut batch_tasks,
            tier: initial_tier,
            rolled_back: mut initial_rolled_back,
            orig_error,
            mut closed_tasks,
            prior_blocked,
            mut head_probes_remaining,
        } = batch;
        let culprit_floor =
            prior_blocked.and_then(|p| p.culprit_tier.map(|t| (p.culprit_cl, t)));
        let mut lo: usize =
            prior_blocked.map_or(0, |p| batch_cls.partition_point(|&rev| rev <= p.wait_tip));
        let mut hi: usize = batch_cls.len() - 1;
        let mut batch_tip_rev = batch_cls[hi];
        let mut tip_error = orig_error.clone();
        let mut last_good_idx: Option<usize> = None;
        let mut first_bad_idx: usize = hi;
        let mut culprit_tier = initial_tier;
        let mut culprit_error = orig_error;
        // Clamp the initial upper bound to the earliest already-failed revision in `[lo, hi)` so
        // bisection never spends builds probing revisions above a cached failure (including
        // earlier failed upstream revisions retained across in-step `HEAD` advances).
        if let Some((idx, cached_err)) = (lo..hi)
            .find_map(|idx| state.failed_revs.get(&batch_cls[idx]).map(|e| (idx, e.clone())))
        {
            hi = idx;
            first_bad_idx = idx;
            culprit_error = cached_err;
        }
        let mut midpoint_probed = false;

        while lo < hi {
            if let Some(outcome) = self
                .probe_newer_head_during_bisect(
                    state,
                    state_ver,
                    &mut BisectCursor {
                        batch_id,
                        started_ms,
                        batch_cls: &mut batch_cls,
                        batch_tasks: &mut batch_tasks,
                        closed_tasks: &closed_tasks,
                        prior_blocked,
                        culprit_floor,
                        head_probes_remaining: &mut head_probes_remaining,
                        batch_tip_rev: &mut batch_tip_rev,
                        tip_error: &mut tip_error,
                        rolled_back: &mut initial_rolled_back,
                        lo: &mut lo,
                        hi: &mut hi,
                        last_good_idx: &mut last_good_idx,
                        first_bad_idx: &mut first_bad_idx,
                    },
                    cfg,
                )
                .await?
            {
                return Ok(outcome);
            }

            if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
                return Ok(paused_promote_outcome(closed_tasks));
            }
            let mid = lo + (hi - lo) / 2;
            let mid_rev = batch_cls[mid];
            if let Some(cached_err) = state.failed_revs.get(&mid_rev).cloned() {
                first_bad_idx = mid;
                culprit_error = cached_err;
                hi = mid;
                continue;
            }
            let sub_cls = &batch_cls[..=mid];
            // Guard against a retained upstream revision with no queued task at or below `mid_rev`
            // (e.g. if `failed_revs` was cleared concurrently).
            let Some(mid_tip) = batch_tasks
                .iter()
                .rev()
                .find(|(cl, _)| *cl <= mid_rev)
                .map(|(_, n)| n)
            else {
                lo = mid + 1;
                continue;
            };
            let (tier, min_bin) = self
                .classify_batch_with_floor(
                    state.last_promoted_rev,
                    mid_rev,
                    state.last_promoted_binary_rev,
                    sub_cls,
                    culprit_floor,
                    cfg,
                )
                .await?;
            self.update_active_promote_target(mid_rev);
            midpoint_probed = true;
            let probe = match tier {
                BatchTier::DocsOnly => {
                    self.promote_runner
                        .verify_docs(state.last_promoted_rev, mid_rev, sub_cls, cfg)
                        .await
                }
                BatchTier::UiOnly => {
                    self.promote_runner
                        .promote_ui(state.last_promoted_rev, mid_rev, min_bin, sub_cls, cfg)
                        .await
                }
                BatchTier::Binary => {
                    self.promote_runner
                        .verify_canary_rev(mid_rev, tier, min_bin, mid_tip, sub_cls, cfg)
                        .await
                }
            };
            match probe {
                Ok(_) => {
                    last_good_idx = Some(mid);
                    lo = mid + 1;
                }
                Err(PromoteCmdError::TempFail(e)) => {
                    state.last_error = Some(e.clone());
                    state.updated_at_ms = self.store.now_ms();
                    let _ = self.save_state_in_place(state, *state_ver);
                    return Ok(PromoteStepOutcome::TempFail { error: e });
                }
                Err(PromoteCmdError::Fatal(e)) => {
                    record_failed_rev(state, mid_rev, &e);
                    state.last_error = Some(e.clone());
                    state.updated_at_ms = self.store.now_ms();
                    *state_ver = self.save_state_in_place(state, *state_ver)?;
                    first_bad_idx = mid;
                    culprit_tier = tier;
                    culprit_error = e;
                    hi = mid;
                }
            }
        }

        // Check one final time in case a forward-fix landed during the midpoint probes before we
        // mark a culprit blocked or finalize a partial-prefix promote (which restarts the binary
        // cooldown). Reserve at most one probe when bisection actually ran a midpoint probe even
        // if pre-bisect advances already exhausted `MAX_HEAD_PROBES_PER_STEP`.
        if midpoint_probed && head_probes_remaining == 0 {
            head_probes_remaining = 1;
        }
        if let Some(outcome) = self
            .probe_newer_head_during_bisect(
                state,
                state_ver,
                &mut BisectCursor {
                    batch_id,
                    started_ms,
                    batch_cls: &mut batch_cls,
                    batch_tasks: &mut batch_tasks,
                    closed_tasks: &closed_tasks,
                    prior_blocked,
                    culprit_floor,
                    head_probes_remaining: &mut head_probes_remaining,
                    batch_tip_rev: &mut batch_tip_rev,
                    tip_error: &mut tip_error,
                    rolled_back: &mut initial_rolled_back,
                    lo: &mut lo,
                    hi: &mut hi,
                    last_good_idx: &mut last_good_idx,
                    first_bad_idx: &mut first_bad_idx,
                },
                cfg,
            )
            .await?
        {
            return Ok(outcome);
        }

        if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
            return Ok(paused_promote_outcome(closed_tasks));
        }

        if last_good_idx.is_none() {
            if let Some(prior) = prior_blocked {
                return self.defer_behind_prior_culprit(
                    state,
                    state_ver,
                    DeferredTailFailure {
                        batch_id,
                        prior,
                        target_rev: batch_tip_rev,
                        tier: initial_tier,
                        rolled_back: initial_rolled_back,
                        error: tip_error,
                        batch_tasks: &batch_tasks,
                    },
                );
            }
        }

        let mut promoted_rev = None;
        let mut prefix_skipped_failed_revs: Vec<u64> = Vec::new();
        if let Some(good_idx) = last_good_idx {
            let good_rev = batch_cls[good_idx];
            let sub_cls = &batch_cls[..=good_idx];
            let good_tip = batch_tasks
                .iter()
                .rev()
                .find(|(cl, _)| *cl <= good_rev)
                .map(|(_, n)| n)
                .expect("good_tip exists");
            let (tier, min_bin) = self
                .classify_batch_with_floor(
                    state.last_promoted_rev,
                    good_rev,
                    state.last_promoted_binary_rev,
                    sub_cls,
                    culprit_floor,
                    cfg,
                )
                .await?;
            self.update_active_promote_target(good_rev);
            match self
                .execute_batch_promotion(
                    BatchPromoteTarget {
                        batch_id,
                        from_rev: state.last_promoted_rev,
                        to_rev: good_rev,
                        tier,
                        min_binary_cl: min_bin,
                        tip_task: good_tip,
                        batch_cls: sub_cls,
                    },
                    cfg,
                )
                .await
            {
                Ok(receipt) => {
                    if tier == BatchTier::Binary && receipt_restart_pending(&receipt) {
                        if cfg.promotion.serving_rev_cmd.is_some() {
                            return self.defer_pending_restart(
                                state,
                                state_ver,
                                PromotedBatchCommit {
                                    batch_id,
                                    started_ms,
                                    target_rev: good_rev,
                                    max_binary_cl: min_bin,
                                    tier,
                                    batch_cls: sub_cls,
                                    receipt: &receipt,
                                    already_closed: closed_tasks,
                                    prior_blocked,
                                    force_fast_forward_trace: false,
                                },
                            );
                        }
                        eprintln!(
                            "[flywheel.promote_lane] promote_main_cmd returned restart_pending=true for rev/{good_rev} without flywheel.promotion.serving_rev_cmd configured; committing synchronously"
                        );
                    }
                    let prev_from = state.last_promoted_rev;
                    let (_, skipped_failed) = Self::collect_skipped_revs(
                        state,
                        prev_from,
                        good_rev,
                        sub_cls,
                        prior_blocked,
                    );
                    prefix_skipped_failed_revs = skipped_failed;
                    state.last_promoted_rev = good_rev;
                    state.last_promoted_binary_rev =
                        state.last_promoted_binary_rev.max(min_bin);
                    if tier == BatchTier::Binary {
                        state.last_binary_promoted_at_ms = Some(self.store.now_ms());
                        self.invalidate_serving_rev_cache_below(state.last_promoted_binary_rev);
                    }
                    state.next_batch_seq = state.next_batch_seq.max(batch_id);
                    state.last_batch_tier = Some(tier);
                    if state.blocked_culprit_cl.is_some_and(|c| good_rev >= c) {
                        state.clear_blocked_culprit();
                    }
                    state.failed_revs.retain(|&rev, _| rev > good_rev);
                    let prefix_closed = self.close_tasks_up_to(good_rev, tier, &receipt, cfg)?;
                    closed_tasks.extend(prefix_closed);
                    promoted_rev = Some(good_rev);
                }
                Err(BatchPromoteErr::Paused) => {
                    return Ok(paused_promote_outcome(closed_tasks));
                }
                Err(BatchPromoteErr::TempFail(e)) => {
                    state.last_error = Some(e.clone());
                    state.updated_at_ms = self.store.now_ms();
                    let _ = self.save_state_in_place(state, *state_ver);
                    return Ok(PromoteStepOutcome::TempFail { error: e });
                }
                Err(BatchPromoteErr::Fatal {
                    error: e,
                    rolled_back,
                }) => {
                    record_failed_rev(state, good_rev, &e);
                    initial_rolled_back |= rolled_back;
                    if let Some(prior) = prior_blocked {
                        return self.defer_behind_prior_culprit(
                            state,
                            state_ver,
                            DeferredTailFailure {
                                batch_id,
                                prior,
                                target_rev: batch_tip_rev,
                                tier: initial_tier,
                                rolled_back: initial_rolled_back,
                                error: e,
                                batch_tasks: &batch_tasks,
                            },
                        );
                    }
                    culprit_error = e;
                }
            }
        }

        let culprit_cl = batch_cls[first_bad_idx];
        let mut culprit_task_refs = Vec::new();
        for (cl, task) in &batch_tasks {
            if *cl == culprit_cl {
                self.mark_task_blocked_promote(
                    task,
                    &format!("isolated by batch bisection at cl/{culprit_cl}: {culprit_error}"),
                    true,
                )?;
                culprit_task_refs.push(task);
            }
        }
        let (culprit_tasks, fast_track_task_ids) =
            collect_batch_task_attribution(&culprit_task_refs);

        state.consecutive_canary_failures = 0;
        let existing_tip = state
            .blocked_culprit_cl
            .map_or(0, |c| state.blocked_batch_tip.unwrap_or(c));
        let max_seen_tip = batch_cls
            .last()
            .copied()
            .unwrap_or(batch_tip_rev)
            .max(batch_tip_rev)
            .max(existing_tip);
        let now_ms = self.store.now_ms();
        if max_seen_tip > culprit_cl {
            let merged_tier = state
                .blocked_culprit_tier
                .map_or(culprit_tier, |t| t.max(culprit_tier));
            state.set_blocked_culprit(culprit_cl, max_seen_tip, merged_tier, now_ms);
        } else {
            state.clear_blocked_culprit();
        }
        state.last_error = Some(culprit_error.clone());
        state.updated_at_ms = now_ms;
        *state_ver = self.save_state_in_place(state, *state_ver)?;

        let failure = classify_promote_failure(&culprit_error);
        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            &format!("cl:{culprit_cl}"),
            json!({
                "batch_id": batch_id,
                "outcome": PromoteTraceOutcome::BisectCulprit.as_str(),
                "rollback": initial_rolled_back,
                "canary_failed": true,
                "tier": culprit_tier.as_str(),
                "culprit_class": failure.culprit_class,
                "failed_targets": failure.failed_targets,
                "culprit_cl": culprit_cl,
                "batch_tip_rev": max_seen_tip,
                "promoted_rev": promoted_rev,
                "skipped_failed_revs": prefix_skipped_failed_revs,
                "culprit_task_id": culprit_tasks.first().cloned(),
                "task_id": culprit_tasks.first().cloned(),
                "task_ids": culprit_tasks,
                "fast_track_task_ids": fast_track_task_ids,
                "error": culprit_error,
            }),
        );

        Ok(PromoteStepOutcome::Bisected {
            promoted_rev,
            closed_tasks,
            culprit_cl,
            culprit_tasks,
            error: culprit_error,
        })
    }

    async fn probe_newer_head_during_bisect(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        cursor: &mut BisectCursor<'_>,
        cfg: &FlywheelConfig,
    ) -> Result<Option<PromoteStepOutcome>, String> {
        while *cursor.head_probes_remaining > 0 {
            if self.stop_token.is_cancelled() || self.is_promote_paused().unwrap_or(false) {
                return Ok(Some(paused_promote_outcome(cursor.closed_tasks.to_vec())));
            }
            let Some((new_head, refreshed_tasks, is_ext)) = self
                .discover_newer_head_rev(state, *cursor.batch_tip_rev, cfg)
                .await?
            else {
                break;
            };
            *cursor.head_probes_remaining -= 1;
            let new_cls = unique_batch_revs(&refreshed_tasks, is_ext.then_some(new_head));
            let new_tip = refreshed_tasks
                .last()
                .expect("refreshed_tasks non-empty")
                .1
                .clone();
            let active_prior = cursor.prior_blocked.or_else(|| {
                state
                    .blocked_culprit_cl
                    .filter(|&c| new_head >= c)
                    .map(|c| PriorBlockedCulprit::from_state(state, c))
            });
            let active_floor = cursor
                .culprit_floor
                .or_else(|| active_prior.and_then(|p| p.culprit_tier.map(|t| (p.culprit_cl, t))));
            let (new_tier, new_max_bin) = self
                .classify_batch_with_floor(
                    state.last_promoted_rev,
                    new_head,
                    state.last_promoted_binary_rev,
                    &new_cls,
                    active_floor,
                    cfg,
                )
                .await?;
            self.update_active_promote_target(new_head);
            match self
                .execute_batch_promotion(
                    BatchPromoteTarget {
                        batch_id: cursor.batch_id,
                        from_rev: state.last_promoted_rev,
                        to_rev: new_head,
                        tier: new_tier,
                        min_binary_cl: new_max_bin,
                        tip_task: &new_tip,
                        batch_cls: &new_cls,
                    },
                    cfg,
                )
                .await
            {
                Ok(receipt) => {
                    return self
                        .finalize_promoted_batch(
                            state,
                            state_ver,
                            PromotedBatchCommit {
                                batch_id: cursor.batch_id,
                                started_ms: cursor.started_ms,
                                target_rev: new_head,
                                max_binary_cl: new_max_bin,
                                tier: new_tier,
                                batch_cls: &new_cls,
                                receipt: &receipt,
                                already_closed: cursor.closed_tasks.to_vec(),
                                prior_blocked: active_prior,
                                force_fast_forward_trace: true,
                            },
                            cfg,
                        )
                        .map(Some);
                }
                Err(BatchPromoteErr::Paused) => {
                    return Ok(Some(paused_promote_outcome(cursor.closed_tasks.to_vec())));
                }
                Err(BatchPromoteErr::TempFail(e)) => {
                    state.last_error = Some(e.clone());
                    state.updated_at_ms = self.store.now_ms();
                    let _ = self.save_state_in_place(state, *state_ver);
                    return Ok(Some(PromoteStepOutcome::TempFail { error: e }));
                }
                Err(BatchPromoteErr::Fatal {
                    error: new_err,
                    rolled_back: new_rb,
                }) => {
                    record_failed_rev(state, new_head, &new_err);
                    state.last_error = Some(new_err.clone());
                    state.updated_at_ms = self.store.now_ms();
                    *state_ver = self.save_state_in_place(state, *state_ver)?;
                    *cursor.batch_tip_rev = new_head;
                    *cursor.tip_error = new_err;
                    *cursor.rolled_back |= new_rb;

                    let hi_rev = cursor.batch_cls[*cursor.hi];
                    let good_rev = cursor.last_good_idx.map(|i| cursor.batch_cls[i]);
                    let bad_rev = cursor.batch_cls[*cursor.first_bad_idx];

                    let mut seen_ids: BTreeSet<String> =
                        cursor.batch_tasks.iter().map(|(_, n)| n.id.clone()).collect();
                    for (cl, node) in refreshed_tasks {
                        if seen_ids.insert(node.id.clone()) {
                            cursor.batch_tasks.push((cl, node));
                        }
                    }
                    cursor.batch_tasks.sort_by_key(|(cl, _)| *cl);

                    let mut merged_revs: BTreeSet<u64> =
                        cursor.batch_cls.iter().copied().collect();
                    merged_revs.extend(new_cls);
                    *cursor.batch_cls = merged_revs.into_iter().collect();

                    *cursor.last_good_idx = good_rev.map(|r| {
                        cursor
                            .batch_cls
                            .binary_search(&r)
                            .expect("good_rev retained")
                    });
                    *cursor.lo = match (*cursor.last_good_idx, cursor.prior_blocked) {
                        (Some(good_idx), _) => good_idx + 1,
                        (None, Some(prior)) => {
                            cursor.batch_cls.partition_point(|&rev| rev <= prior.wait_tip)
                        }
                        (None, None) => 0,
                    };
                    *cursor.hi = cursor
                        .batch_cls
                        .binary_search(&hi_rev)
                        .expect("hi_rev retained");
                    *cursor.first_bad_idx = cursor
                        .batch_cls
                        .binary_search(&bad_rev)
                        .expect("bad_rev retained");
                }
            }
        }
        Ok(None)
    }

    fn close_tasks_up_to(
        &self,
        promoted_rev: u64,
        tier: BatchTier,
        receipt: &Value,
        cfg: &FlywheelConfig,
    ) -> Result<Vec<String>, String> {
        let mut closed = Vec::new();
        let mut first_err: Option<String> = None;
        for task in self.load_approved_flywheel_tasks(cfg)? {
            let Some(cl) = task_submitted_cl_num(&task) else {
                continue;
            };
            if cl > promoted_rev {
                continue;
            }
            match self.close_task_promoted(&task, promoted_rev, tier, receipt) {
                Ok(true) => {
                    self.clear_candidate_cooldown(&task.id);
                    self.clear_tempfail_streak(&task.id);
                    closed.push(task.id);
                }
                Ok(false) => {
                    self.clear_candidate_cooldown(&task.id);
                    self.clear_tempfail_streak(&task.id);
                }
                Err(err) => {
                    let now_ms = self.store.now_ms();
                    if let Ok((mut st, mut ver)) = self.load_state() {
                        self.record_promote_close_failure(
                            &mut st, &mut ver, &task.id, &err, now_ms, cfg,
                        );
                    }
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if closed.is_empty() {
            if let Some(err) = first_err {
                return Err(err);
            }
        }
        Ok(closed)
    }

    pub(crate) fn close_task_promoted(
        &self,
        task: &Node,
        promoted_rev: u64,
        tier: BatchTier,
        receipt: &Value,
    ) -> Result<bool, String> {
        let Some(latest) = self.store.node_get(&task.id)? else {
            return Ok(false);
        };
        if latest.deleted || is_done_status(&latest.tags, &latest.body) {
            return Ok(false);
        }
        let now_ms = self.store.now_ms();
        let dev_tag = format!("dev_verified:{promoted_rev}");
        let mut add_tags = vec!["status:done".to_string()];
        if promoted_rev > 0 && !has_tag(&latest.tags, &dev_tag) {
            add_tags.push(dev_tag);
        }
        let remove_tags: Vec<String> = [
            "status:approved",
            "status:submitted",
            "status:in_progress",
            "status:in_review",
            "status:todo",
        ]
        .into_iter()
        .filter(|t| has_tag(&latest.tags, t))
        .map(str::to_string)
        .collect();
        let submitted_num = task_submitted_cl_num(&latest);
        let mut patch = json!({
            "status": "done",
            "promoted": true,
            "pending_change": null,
            "pending_cl": null,
            "needs_redispatch": null,
            "cl_verified": true,
            "dev_verified_cl": promoted_rev,
            "dev_verified": {
                "ok": true,
                "gate_passed": true,
                "build_cl": promoted_rev,
                "tier": tier.as_str(),
            },
            "promotion_receipt": receipt,
            "promoted_at_ms": now_ms,
            "last_promote_error": null,
            "last_submit_error": null,
            "last_canary_error": null,
            "last_canary_deferred": null,
            "next_canary_retry_at_ms": null,
            "submit_next_retry_at_ms": null,
        });
        if let (Some(sub_cl), Some(obj)) = (submitted_num, patch.as_object_mut()) {
            for field in ["submitted_change", "submitted_cl"] {
                if latest.body.get(field).is_none_or(|v| {
                    v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty())
                }) {
                    obj.insert(field.to_string(), json!(sub_cl));
                }
            }
        }
        let mut ops = Vec::new();
        if !remove_tags.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: latest.id.clone(),
                tags: remove_tags,
                actor: self.caller.principal.clone(),
            });
        }
        ops.push(CommitOp::AddTags {
            id: latest.id.clone(),
            tags: add_tags,
            actor: self.caller.principal.clone(),
        });
        ops.push(CommitOp::PatchNode {
            id: latest.id.clone(),
            patch,
            actor: self.caller.principal.clone(),
        });
        let mut promoted_payload = json!({
            "task_id": latest.id,
            "promoted_rev": promoted_rev,
            "tier": tier.as_str(),
        });
        if let (Some(sub_tok), Some(obj)) = (
            extract_submitted_token(&latest.body),
            promoted_payload.as_object_mut(),
        ) {
            obj.insert("submitted_change".to_string(), json!(sub_tok));
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_PROMOTED.to_string(),
            actor: self.caller.principal.clone(),
            target: latest.id.clone(),
            payload: promoted_payload,
        });
        let sub_label = submitted_num
            .map(|c| format!("cl/{c}"))
            .unwrap_or_else(|| format!("rev/{promoted_rev}"));
        let note = format!(
            "[flywheel] promoted {sub_label} at rev/{promoted_rev} (tier={}); closed status:done",
            tier.as_str()
        );
        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: latest.id.clone(),
                    expected: latest.version,
                }],
                &ops,
            )
            .map_err(|e| e.to_string())?;
        self.post_task_note_best_effort(&latest, &note, now_ms);
        self.health_recheck.notify_tasks_promoted(
            std::slice::from_ref(&latest.id),
            promoted_rev,
            now_ms,
        );
        Ok(true)
    }

    fn close_task_exempt(&self, task: &Node) -> Result<bool, String> {
        let Some(latest) = self.store.node_get(&task.id)? else {
            return Ok(false);
        };
        let still_exempt = has_exempt_resolution(&latest.tags, &latest.body)
            || (!task_has_pending_field(&latest)
                && (is_exempt_from_landing_gate(&latest.tags, &latest.body)
                    || !task_touches_repo_code(&latest.tags, &latest.body, None, None)));
        if latest.deleted
            || is_done_status(&latest.tags, &latest.body)
            || task_status(&latest).as_deref() != Some("approved")
            || task_has_submitted_field(&latest)
            || !still_exempt
        {
            return Ok(false);
        }
        let now_ms = self.store.now_ms();
        let has_parked = has_tag(&latest.tags, "parked");
        let has_circuit = has_tag(&latest.tags, "circuit-open");
        let (parked_pinned, circuit_pinned) =
            if (has_parked || has_circuit) && !is_human_principal(&self.caller.principal) {
                let is_store = is_store_principal(&self.caller.principal);
                match node_tag_entries_backend(self.store.as_ref(), Some(&latest.id), None, None) {
                    Ok(entries) => {
                        let pinned = |tag: &str| {
                            entries.iter().any(|e| {
                                e.tag.eq_ignore_ascii_case(tag)
                                    && (is_human_principal(&e.source)
                                        || (!is_store && is_store_principal(&e.source)))
                            })
                        };
                        (
                            has_parked && pinned("parked"),
                            has_circuit && pinned("circuit-open"),
                        )
                    }
                    Err(_) => (has_parked, has_circuit),
                }
            } else {
                (false, false)
            };
        let mut remove_tags: Vec<String> = [
            "status:approved",
            "status:in_progress",
            "status:in_review",
            "status:todo",
            "status:blocked",
        ]
        .into_iter()
        .filter(|t| has_tag(&latest.tags, t))
        .map(str::to_string)
        .collect();
        if has_parked && !parked_pinned {
            remove_tags.push("parked".to_string());
        }
        if has_circuit && !circuit_pinned {
            remove_tags.push("circuit-open".to_string());
        }
        let mut add_tags = vec!["status:done".to_string()];
        let exempt_res = extract_exempt_resolution(&latest.tags, &latest.body);
        let has_superseded_by =
            opt_trimmed_str(latest.body.get("superseded_by").and_then(Value::as_str)).is_some();
        if (exempt_res == Some("superseded") || has_superseded_by)
            && !has_tag(&latest.tags, "superseded")
        {
            add_tags.push("superseded".to_string());
        }
        let mut patch = serde_json::Map::new();
        patch.insert("status".to_string(), json!("done"));
        patch.insert("completed_at_ms".to_string(), json!(now_ms));
        for key in [
            "needs_redispatch",
            "active_form",
            "blocked_kind",
            "blocked_reason",
            "last_submit_error",
            "last_promote_error",
            "last_canary_deferred",
            "next_canary_retry_at_ms",
        ] {
            if latest.body.get(key).is_some() {
                patch.insert(key.to_string(), Value::Null);
            }
        }
        if !parked_pinned {
            for key in ["parked_reason", "parked_stage"] {
                if latest.body.get(key).is_some() {
                    patch.insert(key.to_string(), Value::Null);
                }
            }
        }
        if !circuit_pinned && latest.body.get("circuit_open").is_some() {
            patch.insert("circuit_open".to_string(), Value::Null);
        }
        let mut ops = Vec::new();
        if !remove_tags.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: latest.id.clone(),
                tags: remove_tags,
                actor: self.caller.principal.clone(),
            });
        }
        ops.push(CommitOp::AddTags {
            id: latest.id.clone(),
            tags: add_tags,
            actor: self.caller.principal.clone(),
        });
        ops.push(CommitOp::PatchNode {
            id: latest.id.clone(),
            patch: Value::Object(patch),
            actor: self.caller.principal.clone(),
        });
        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: latest.id.clone(),
                    expected: latest.version,
                }],
                &ops,
            )
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    fn mark_task_blocked_promote(
        &self,
        task: &Node,
        error: &str,
        is_bisect_culprit: bool,
    ) -> Result<(), String> {
        let Some(latest) = self.store.node_get(&task.id)? else {
            return Ok(());
        };
        if latest.deleted || is_done_status(&latest.tags, &latest.body) {
            return Ok(());
        }
        let now_ms = self.store.now_ms();
        let mut patch = serde_json::Map::new();
        patch.insert("status".to_string(), json!("blocked"));
        patch.insert(
            "last_promote_error".to_string(),
            json!(truncate_cached_failure_error(error)),
        );
        if is_bisect_culprit {
            patch.insert("bisect_culprit".to_string(), json!(true));
        }
        let ops = vec![
            CommitOp::RemoveTags {
                id: latest.id.clone(),
                tags: vec!["status:approved".to_string()],
                actor: self.caller.principal.clone(),
            },
            CommitOp::AddTags {
                id: latest.id.clone(),
                tags: vec!["status:blocked".to_string()],
                actor: self.caller.principal.clone(),
            },
            CommitOp::PatchNode {
                id: latest.id.clone(),
                patch: Value::Object(patch),
                actor: self.caller.principal.clone(),
            },
        ];
        let note = format!(
            "[flywheel] promote failed for {}: {error} (marked status:blocked)",
            latest.id
        );
        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: latest.id.clone(),
                    expected: latest.version,
                }],
                &ops,
            )
            .map_err(|e| e.to_string())?;
        self.post_task_note_best_effort(&latest, &note, now_ms);
        Ok(())
    }

    fn record_promote_close_failure(
        &self,
        state: &mut PromoteTrainState,
        state_ver: &mut u64,
        task_id: &str,
        error: &str,
        now_ms: i64,
        cfg: &FlywheelConfig,
    ) {
        self.record_candidate_cooldown(task_id, now_ms, cfg);
        let bounded = truncate_cached_failure_error(error);
        state.last_error = Some(bounded.clone());
        state.updated_at_ms = now_ms;
        if let Ok(v) = self.save_state_in_place(state, *state_ver) {
            *state_ver = v;
        }
        let _ = self.emit_flywheel_event_pub(
            EVENT_TRACE_PROMOTE_TRAIN,
            task_id,
            json!({
                "action": "promote_close_failed",
                "task_id": task_id,
                "error": bounded,
            }),
        );
    }

    /// Appends a thread audit note in its own best-effort commit AFTER a task lifecycle
    /// transition has already committed, so a thread/edge policy veto or missing thread node
    /// can never roll back `peel_candidate`, `apply_submit_outcome`, or `close_task_promoted`.
    fn post_task_note_best_effort(&self, task: &Node, text: &str, now_ms: i64) {
        let mut note_ops = Vec::new();
        let res = self
            .append_task_note_ops(task, text, now_ms, &mut note_ops)
            .and_then(|()| {
                if note_ops.is_empty() {
                    return Ok(());
                }
                self.store
                    .commit_as(&self.caller, &[], &note_ops)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            });
        if let Err(err) = res {
            let _ = self.emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                &task.id,
                json!({
                    "action": "task_note_failed",
                    "task_id": task.id,
                    "error": truncate_cached_failure_error(&err),
                }),
            );
        }
    }

    fn append_task_note_ops(
        &self,
        task: &Node,
        text: &str,
        now_ms: i64,
        ops: &mut Vec<CommitOp>,
    ) -> Result<(), String> {
        let Some(tid) = opt_trimmed_str(task.body.get("thread_id").and_then(Value::as_str)) else {
            return Ok(());
        };
        let parent_id = tid.strip_prefix("node:").unwrap_or(tid).trim();
        if parent_id.is_empty() {
            return Ok(());
        }
        // Verify the reply target node exists and is not deleted before emitting `replies_to`.
        // Tasks whose originating message was deleted or imported with a dangling `thread_id`
        // must never hit `edge replies_to endpoint not found` or drop stray unthreaded posts.
        let parent_live = self
            .store
            .node_get(parent_id)?
            .is_some_and(|n| !n.deleted);
        if !parent_live {
            let _ = self.emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                &task.id,
                json!({
                    "action": "task_note_skipped_missing_thread",
                    "task_id": task.id,
                    "thread_id": parent_id,
                }),
            );
            return Ok(());
        }
        let msg_id = next_node_id(now_ms);
        let channel = opt_trimmed_str(task.body.get("channel").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| {
                task.tags
                    .iter()
                    .find_map(|t| t.strip_prefix("channel:").map(str::trim).filter(|s| !s.is_empty()))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "imp::flywheel".to_string());
        let ch_tag = if channel == "imp::flywheel" {
            FLYWHEEL_CHANNEL_TAG.to_string()
        } else {
            format!("channel:{channel}")
        };
        let tags = normalize_tags(["message", ch_tag.as_str()])?;
        ops.push(CommitOp::PutNode {
            id: Some(msg_id.clone()),
            tags,
            owner: self.caller.principal.clone(),
            body: json!({
                "body": truncate_cached_failure_error(text),
                "author": "flywheel",
                "thread_id": parent_id,
                "channel": channel,
                "created_at": now_ms,
            }),
        });
        let dst = Handle::Node(parent_id.to_string());
        ops.push(CommitOp::PutEdge {
            actor: self.caller.principal.clone(),
            src: msg_id.clone(),
            dst,
            kind: Some(EDGE_REPLIES_TO.to_string()),
        });
        ops.push(CommitOp::PutEdge {
            actor: self.caller.principal.clone(),
            src: msg_id,
            dst: Handle::Node(task.id.clone()),
            kind: Some(EDGE_ABOUT.to_string()),
        });
        Ok(())
    }

    /// Loads the durable Lane 3 UI fast-deploy state node.
    pub fn load_ui_lane_state(&self) -> Result<(crate::ui_lane::UiLaneState, u64), String> {
        crate::ui_lane::load_ui_lane_state(self)
    }

    /// Runs one isolated Lane 3 UI fast-deploy / pre-warmed workspace iteration.
    ///
    /// Never acquires [`Self::submit_lock`] or [`Self::promote_lock`], so Option A/B UI landing
    /// runs concurrently with both Lane 1 (`Batch K+1`) and Lane 2 (`Batch K`).
    pub async fn run_ui_lane_once(&self) -> Result<crate::ui_lane::UiLaneStepReport, String> {
        let _guard = self.ui_lane_lock.lock().await;
        let cfg = self.current_config();
        crate::ui_lane::run_ui_lane_step(self, &cfg, &self.ui_lane_ops).await
    }

    /// Spawns the background loop running `SubmitLane`, `PromoteLane`, and the isolated Lane 3
    /// UI fast-deploy loop on dedicated Tokio runtime threads so synchronous `Store` RPCs never
    /// block the host Store daemon's Tokio workers (or trap `RpcPeer` tasks in a worker's
    /// non-stealable `lifo_slot`), while draining remaining batches without poll lag.
    pub fn spawn_loop(mut self, stop: CancellationToken) -> tokio::task::JoinHandle<()> {
        self.stop_token = stop.clone();
        let submit_train = self.clone();
        let promote_train = self.clone();
        let ui_train = self.clone();
        let submit_wake = Arc::clone(&self.submit_wake);
        let promote_wake = Arc::clone(&self.promote_wake);
        let ui_wake = Arc::clone(&self.ui_wake);
        let stop_sub = stop.clone();
        let stop_ui = stop.clone();
        let stop_prom = stop;

        let sub_done = crate::run_on_isolated_runtime("imp-fw-submit", async move {
            loop {
                if stop_sub.is_cancelled() {
                    break;
                }
                let mut had_err = false;
                let step_budget =
                    crate::merge_train::submit_step_watchdog_budget(&submit_train.current_config());
                match tokio::time::timeout(step_budget, submit_train.run_submit_once()).await {
                    Ok(Ok(rep)) => {
                        if let Some(diag) = rep.baseline_red {
                            eprintln!(
                                "[flywheel.submit_lane] {}",
                                truncate_cached_failure_error(&diag.summary())
                            );
                        }
                    }
                    Ok(Err(e)) => {
                        eprintln!("[flywheel.submit_lane] error: {e}");
                        had_err = true;
                    }
                    Err(_) => {
                        eprintln!(
                            "[flywheel.submit_lane] run_submit_once exceeded {}s watchdog budget; aborted and queued stale_prep recovery",
                            step_budget.as_secs().max(1)
                        );
                        had_err = true;
                    }
                }
                if let Err(e) = crate::triage::reconcile_lane_stop_escalations(
                    submit_train.store.as_ref(),
                    &submit_train.caller,
                    impromptu_core::state::epoch_now_ms(),
                ) {
                    eprintln!("[flywheel.submit_lane] lane-stop escalation error: {e}");
                }
                let poll_ms = submit_train.current_config().promotion.poll_interval_ms;
                if !wait_lane_tick(&stop_sub, &submit_wake, poll_ms, had_err).await {
                    break;
                }
            }
        });

        let prom_done = crate::run_on_isolated_runtime("imp-fw-promote", async move {
            loop {
                if stop_prom.is_cancelled() {
                    break;
                }
                let mut had_err = false;
                loop {
                    if stop_prom.is_cancelled() {
                        break;
                    }
                    match promote_train.run_promote_once().await {
                        Ok(
                            PromoteStepOutcome::Promoted { .. }
                            | PromoteStepOutcome::AlreadyPromotedClosed { .. }
                            | PromoteStepOutcome::Bisected { .. },
                        ) => {
                            promote_train.wake_ui_lane();
                            continue;
                        }
                        Ok(PromoteStepOutcome::TempFail { .. }) => {
                            had_err = true;
                            break;
                        }
                        Ok(_) => break,
                        Err(e) => {
                            eprintln!("[flywheel.promote_lane] error: {e}");
                            had_err = true;
                            break;
                        }
                    }
                }
                if let Err(e) = crate::triage::reconcile_lane_stop_escalations(
                    promote_train.store.as_ref(),
                    &promote_train.caller,
                    impromptu_core::state::epoch_now_ms(),
                ) {
                    eprintln!("[flywheel.promote_lane] lane-stop escalation error: {e}");
                }
                let poll_ms = promote_train.current_config().promotion.poll_interval_ms;
                if !wait_lane_tick(&stop_prom, &promote_wake, poll_ms, had_err).await {
                    break;
                }
            }
            promote_train.health_recheck.cancel();
        });

        let ui_done = crate::run_on_isolated_runtime("imp-fw-ui-fast", async move {
            loop {
                if stop_ui.is_cancelled() {
                    break;
                }
                let mut had_err = false;
                if let Err(e) = ui_train.run_ui_lane_once().await {
                    eprintln!("[flywheel.ui_lane] error: {e}");
                    had_err = true;
                }
                let poll_ms = ui_train.current_config().promotion.poll_interval_ms;
                if !wait_lane_tick(&stop_ui, &ui_wake, poll_ms, had_err).await {
                    break;
                }
            }
        });

        tokio::spawn(async move {
            tokio::join!(sub_done, prom_done, ui_done);
        })
    }
}

/// Sleeps between background lane iterations. After an error, ignores already-armed `Notify`
/// permits so unrelated Store commits cannot spin either lane without backoff.
async fn wait_lane_tick(
    stop: &CancellationToken,
    wake: &Notify,
    poll_ms: u64,
    had_err: bool,
) -> bool {
    if had_err {
        let backoff = Duration::from_millis(poll_ms.clamp(200, 30_000));
        tokio::select! {
            _ = stop.cancelled() => false,
            _ = tokio::time::sleep(backoff) => true,
        }
    } else {
        let poll = Duration::from_millis(poll_ms.max(50));
        tokio::select! {
            _ = stop.cancelled() => false,
            _ = wake.notified() => true,
            _ = tokio::time::sleep(poll) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use impromptu_store::in_memory_store;

    fn put_task(store: &Store, caller: &Caller, id: &str, status: &str, body: Value) -> Node {
        let status_tag = format!("status:{status}");
        let tags = normalize_tags(["task", FLYWHEEL_CHANNEL_TAG, status_tag.as_str()]).unwrap();
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags,
                    owner: caller.principal.clone(),
                    body,
                }],
            )
            .unwrap();
        store.node_get(id).unwrap().unwrap()
    }

    fn wait_next_ms(store: &Store, after_ms: i64) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while store.now_ms() <= after_ms {
            assert!(
                std::time::Instant::now() < deadline,
                "store clock did not advance past {after_ms}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn load_approved_flywheel_tasks_orders_by_created_ms_across_updated_at_bumps() {
        let store = in_memory_store();
        let caller = Caller::new("agent:lead");
        let cfg = FlywheelConfig { enabled: true, ..FlywheelConfig::default() };

        // Older task has only canonical `created_ms` (no `created_at`) and a lexicographically
        // later ID, so falling back to `updated_at` after a peel would push it behind every peer.
        put_task(
            &store,
            &caller,
            "t-z-older",
            "approved",
            json!({ "status": "approved", "priority": 1, "created_ms": 1_000 }),
        );
        // Canonical `created_ms` takes precedence over a newer legacy `created_at`.
        put_task(
            &store,
            &caller,
            "t-ms-beats-at",
            "approved",
            json!({
                "status": "approved",
                "priority": 1,
                "created_ms": 1_500,
                "created_at": 9_000,
            }),
        );
        let newer = put_task(
            &store,
            &caller,
            "t-a-newer",
            "approved",
            json!({ "status": "approved", "priority": 1, "created_ms": 2_000 }),
        );
        put_task(
            &store,
            &caller,
            "t-legacy-zero-ms",
            "approved",
            json!({
                "status": "approved",
                "priority": 1,
                "created_ms": 0,
                "created_at": 3_000,
            }),
        );
        put_task(
            &store,
            &caller,
            "t-tie-b",
            "approved",
            json!({ "status": "approved", "priority": 1, "created_ms": 4_000 }),
        );
        put_task(
            &store,
            &caller,
            "t-tie-a",
            "approved",
            json!({ "status": "approved", "priority": 1, "created_ms": 4_000 }),
        );
        put_task(
            &store,
            &caller,
            "t-p0-latest",
            "approved",
            json!({ "status": "approved", "priority": 0, "created_ms": 9_000 }),
        );
        put_task(
            &store,
            &caller,
            "t-p2-oldest",
            "approved",
            json!({ "status": "approved", "priority": 2, "created_ms": 500 }),
        );

        // Non-integer / negative creation timestamps fall back to `updated_at`.
        let invalid_ts = put_task(
            &store,
            &caller,
            "t-z-invalid-ts",
            "approved",
            json!({
                "status": "approved",
                "priority": 1,
                "created_ms": "not-a-number",
                "created_at": -5,
            }),
        );
        assert!(invalid_ts.updated_at > 4_000);
        wait_next_ms(&store, invalid_ts.updated_at.max(newer.updated_at));
        let missing_ts = put_task(
            &store,
            &caller,
            "t-a-missing-ts",
            "approved",
            json!({ "status": "approved", "priority": 1 }),
        );
        assert!(missing_ts.updated_at > invalid_ts.updated_at);

        // Simulate peeling and re-approving `t-z-older`, bumping its `updated_at` past every peer.
        wait_next_ms(&store, missing_ts.updated_at);
        put_task(
            &store,
            &caller,
            "t-z-older",
            "in_progress",
            json!({ "status": "in_progress", "priority": 1, "created_ms": 1_000 }),
        );
        let reapproved_older = put_task(
            &store,
            &caller,
            "t-z-older",
            "approved",
            json!({
                "status": "approved",
                "priority": 1,
                "created_ms": 1_000,
                "updated_at_ms": store.now_ms(),
            }),
        );
        assert!(reapproved_older.updated_at > newer.updated_at);
        assert!(reapproved_older.updated_at > missing_ts.updated_at);

        let train = PromoteTrain::new(store.as_hooked_backend(), caller, Arc::new(RwLock::new(cfg.clone())));
        let ids: Vec<String> = train
            .load_approved_flywheel_tasks(&cfg)
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "t-p0-latest",
                "t-z-older",
                "t-ms-beats-at",
                "t-a-newer",
                "t-legacy-zero-ms",
                "t-tie-a",
                "t-tie-b",
                "t-z-invalid-ts",
                "t-a-missing-ts",
                "t-p2-oldest",
            ]
        );
    }

    #[test]
    fn apply_submit_outcome_preserves_submitted_receipt_across_status_change_and_skips_unsafe_cases() {
        let store = in_memory_store();
        let caller = Caller::new("human:owner");
        let cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        let train = PromoteTrain::new(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );

        // 1. Concurrent move to todo / in_progress / blocked with matching pending_change still
        //    persists submitted_change + submit_receipt without overwriting status tags or body.status.
        for (idx, moved_status) in ["todo", "in_progress", "blocked"].into_iter().enumerate() {
            let id = format!("t-moved-{moved_status}");
            let cl = 8100 + idx as u64;
            let snapshot = put_task(
                &store,
                &caller,
                &id,
                "approved",
                json!({
                    "status": "approved",
                    "pending_change": cl.to_string(),
                    "file_scopes": ["packages/flywheel/**"],
                }),
            );
            put_task(
                &store,
                &caller,
                &id,
                moved_status,
                json!({
                    "status": moved_status,
                    "pending_change": cl.to_string(),
                    "file_scopes": ["packages/flywheel/**"],
                }),
            );

            let mut rep = SubmitRunReport::default();
            train
                .apply_submit_outcome(
                    &snapshot,
                    SubmitOutcome::Submitted {
                        submitted_cl: cl,
                        receipt: json!({ "submitted_cl": cl, "ok": true }),
                    },
                    &cfg,
                    &mut rep,
                )
                .unwrap();

            assert_eq!(rep.submitted, vec![(id.clone(), cl)]);
            let after = store.node_get(&id).unwrap().unwrap();
            assert!(
                after.has_tag(&format!("status:{moved_status}")),
                "{id} must retain status:{moved_status}: {:?}",
                after.tags
            );
            assert!(!after.has_tag("status:approved"));
            assert_eq!(after.body["status"], json!(moved_status));
            assert_eq!(after.body["submitted_change"], json!(cl));
            assert_eq!(after.body["submitted_cl"], json!(cl));
            assert_eq!(
                after.body["submit_receipt"],
                json!({ "submitted_cl": cl, "ok": true })
            );
            assert!(after.body.get("pending_change").is_none() || after.body["pending_change"].is_null());
        }

        // 2. Unsafe Submitted cases must NOT patch latest and must emit a trace event:
        //    deleted, already done, already has submitted_change, swapped pending_change, cleared pending_change.
        let unsafe_cases: &[(&str, &str)] = &[
            ("t-del", "deleted"),
            ("t-done", "done_status"),
            ("t-already-sub", "already_submitted"),
            ("t-swapped", "pending_change_mismatch"),
            ("t-cleared", "pending_change_mismatch"),
        ];
        for (idx, (id, _label)) in unsafe_cases.iter().enumerate() {
            let cl = 8200 + idx as u64;
            let snapshot = put_task(
                &store,
                &caller,
                id,
                "approved",
                json!({
                    "status": "approved",
                    "pending_change": cl.to_string(),
                }),
            );
            match *id {
                "t-del" => {
                    store
                        .commit_as(
                            &caller,
                            &[],
                            &[CommitOp::DeleteNode {
                                id: (*id).to_string(),
                                actor: caller.principal.clone(),
                            }],
                        )
                        .unwrap();
                }
                "t-done" => {
                    put_task(
                        &store,
                        &caller,
                        id,
                        "done",
                        json!({ "status": "done", "pending_change": cl.to_string() }),
                    );
                }
                "t-already-sub" => {
                    put_task(
                        &store,
                        &caller,
                        id,
                        "approved",
                        json!({
                            "status": "approved",
                            "pending_change": cl.to_string(),
                            "submitted_change": 9999,
                        }),
                    );
                }
                "t-swapped" => {
                    put_task(
                        &store,
                        &caller,
                        id,
                        "approved",
                        json!({ "status": "approved", "pending_change": "9998" }),
                    );
                }
                "t-cleared" => {
                    put_task(
                        &store,
                        &caller,
                        id,
                        "todo",
                        json!({ "status": "todo" }),
                    );
                }
                _ => unreachable!(),
            }
            let version_before = store.node_get(id).unwrap().map(|n| n.version);
            let seq_before = store
                .events_since(0, None)
                .unwrap()
                .last()
                .map_or(0, |e| e.seq);

            let mut rep = SubmitRunReport::default();
            train
                .apply_submit_outcome(
                    &snapshot,
                    SubmitOutcome::Submitted {
                        submitted_cl: cl,
                        receipt: json!({ "submitted_cl": cl }),
                    },
                    &cfg,
                    &mut rep,
                )
                .unwrap();

            assert!(rep.submitted.is_empty(), "{id} must not report submitted");
            let after = store.node_get(id).unwrap();
            assert_eq!(
                after.as_ref().map(|n| n.version),
                version_before,
                "{id} must not be patched"
            );
            if *id == "t-already-sub" {
                assert_eq!(after.unwrap().body["submitted_change"], json!(9999));
            }
            let skipped_events: Vec<_> = store
                .events_since(seq_before, None)
                .unwrap()
                .into_iter()
                .filter(|e| {
                    e.kind == EVENT_TRACE_PROMOTE_TRAIN
                        && e.payload["action"] == "submit_receipt_skipped"
                        && e.payload["task_id"] == *id
                })
                .collect();
            assert_eq!(
                skipped_events.len(),
                1,
                "{id} must emit a submit_receipt_skipped trace event"
            );
        }

        // 3. Non-Submitted outcomes (Conflict / Fatal / TempFail) remain no-ops on non-approved tasks.
        for (id, outcome) in [
            (
                "t-noop-conflict",
                SubmitOutcome::Conflict {
                    error: "merge conflict".into(),
                },
            ),
            (
                "t-noop-fatal",
                SubmitOutcome::Fatal {
                    error: "submit failed".into(),
                },
            ),
            (
                "t-noop-tempfail",
                SubmitOutcome::TempFail {
                    error: "transient".into(),
                },
            ),
        ] {
            let snapshot = put_task(
                &store,
                &caller,
                id,
                "approved",
                json!({ "status": "approved", "pending_change": "8300" }),
            );
            let moved = put_task(
                &store,
                &caller,
                id,
                "todo",
                json!({ "status": "todo", "pending_change": "8300" }),
            );
            let mut rep = SubmitRunReport::default();
            train
                .apply_submit_outcome(&snapshot, outcome, &cfg, &mut rep)
                .unwrap();
            let after = store.node_get(id).unwrap().unwrap();
            assert_eq!(after.version, moved.version, "{id} must remain untouched");
            assert!(after.has_tag("status:todo"));
            assert!(after.body.get("last_submit_error").is_none());
            assert!(rep.conflicts.is_empty() && rep.failed.is_empty() && rep.tempfails.is_empty());
        }
    }

    #[tokio::test]
    async fn run_submit_once_fails_closed_on_store_read_and_pause_errors() {
        use impromptu_store::backend::{StoreRead, StoreReadResult};
        use impromptu_store::{CommitResult, MemoryBackend, StoreBackend, StoreSubscription, TableSchema};

        struct FaultyReadBackend {
            inner: Arc<MemoryBackend>,
            fail_node_id: Arc<RwLock<Option<String>>>,
            fail_edges_dst: Arc<RwLock<Option<String>>>,
            fail_pause_state: Arc<AtomicBool>,
        }

        impl StoreBackend for FaultyReadBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                match &req {
                    StoreRead::Node { id } => {
                        if self.fail_pause_state.load(Ordering::Acquire)
                            && id.ends_with(STATE_MERGE_TRAIN_KEY)
                        {
                            return Err("simulated pause state read error".into());
                        }
                        if self.fail_node_id.read().unwrap().as_deref() == Some(id.as_str()) {
                            return Err(format!("simulated node_get error for {id}"));
                        }
                    }
                    StoreRead::Edges { dst: Some(dst), .. }
                        if self.fail_edges_dst.read().unwrap().as_deref() == Some(dst.as_str()) =>
                    {
                        return Err(format!("simulated edge_list_kind error for {dst}"));
                    }
                    _ => {}
                }
                self.inner.read(req)
            }
            fn subscribe(&self, targets: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(targets)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        struct ScriptedBarrierRunner {
            calls: std::sync::Mutex<Vec<String>>,
            block_id: Option<String>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
        }

        impl SubmitRunner for ScriptedBarrierRunner {
            fn run_submit<'a>(
                &'a self,
                task: &'a Node,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, SubmitOutcome> {
                Box::pin(async move {
                    self.calls.lock().unwrap().push(task.id.clone());
                    if self.block_id.as_deref() == Some(task.id.as_str()) {
                        self.entered.notify_one();
                        self.release.notified().await;
                    }
                    let cl = task_pending_cl_str(task)
                        .and_then(|s| parse_cl_number(&s))
                        .unwrap_or(1);
                    SubmitOutcome::Submitted {
                        submitted_cl: cl,
                        receipt: json!({ "submitted_cl": cl }),
                    }
                })
            }
        }

        // (a) node_get / edge_list_kind Err skips submitting without mutating or leaking permits/scopes.
        let fail_node_id = Arc::new(RwLock::new(None));
        let fail_edges_dst = Arc::new(RwLock::new(None));
        let fail_pause_state = Arc::new(AtomicBool::new(false));
        let backend = Arc::new(FaultyReadBackend {
            inner: Arc::new(MemoryBackend::new()),
            fail_node_id: Arc::clone(&fail_node_id),
            fail_edges_dst: Arc::clone(&fail_edges_dst),
            fail_pause_state: Arc::clone(&fail_pause_state),
        });
        let store = Store::from_backend_unhooked(backend);
        let caller = Caller::new("human:owner");
        let mut cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        cfg.landing.submit_cmd = Some(vec!["mock-submit".into()]);
        cfg.landing.max_concurrent_submits = 1;
        cfg.landing.merge_train_enabled = false;

        put_task(
            &store,
            &caller,
            "t-node-err",
            "approved",
            json!({ "status": "approved", "created_ms": 1, "pending_change": "901", "file_scopes": ["same/**"] }),
        );
        put_task(
            &store,
            &caller,
            "t-edge-err",
            "approved",
            json!({ "status": "approved", "created_ms": 2, "pending_change": "902", "file_scopes": ["same/**"] }),
        );
        put_task(
            &store,
            &caller,
            "t-ok",
            "approved",
            json!({ "status": "approved", "created_ms": 3, "pending_change": "903", "file_scopes": ["same/**"] }),
        );
        *fail_node_id.write().unwrap() = Some("t-node-err".to_string());
        *fail_edges_dst.write().unwrap() = Some("node:t-edge-err".to_string());

        let runner = Arc::new(ScriptedBarrierRunner {
            calls: std::sync::Mutex::new(Vec::new()),
            block_id: None,
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        });
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(RwLock::new(cfg.clone())),
            runner.clone(),
            Arc::new(CmdPromoteRunner),
        );
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(runner.calls.lock().unwrap().as_slice(), &["t-ok"]);
        assert_eq!(rep.submitted, vec![("t-ok".to_string(), 903)]);

        // Clear fault injection and verify skipped tasks were never mutated.
        *fail_node_id.write().unwrap() = None;
        *fail_edges_dst.write().unwrap() = None;
        for id in ["t-node-err", "t-edge-err"] {
            let n = store.node_get(id).unwrap().unwrap();
            assert_eq!(n.version, 1, "{id} must not be mutated on read error");
            assert!(!task_has_submitted_field(&n));
        }

        // (b) Mid-batch is_submit_paused Err halts unstarted submits while letting in-flight drain.
        let store2_backend = Arc::new(FaultyReadBackend {
            inner: Arc::new(MemoryBackend::new()),
            fail_node_id: Arc::new(RwLock::new(None)),
            fail_edges_dst: Arc::new(RwLock::new(None)),
            fail_pause_state: Arc::clone(&fail_pause_state),
        });
        let store2 = Store::from_backend_unhooked(store2_backend);
        put_task(
            &store2,
            &caller,
            "t-inflight",
            "approved",
            json!({ "status": "approved", "created_ms": 1, "pending_change": "911", "file_scopes": ["same/**"] }),
        );
        put_task(
            &store2,
            &caller,
            "t-unstarted",
            "approved",
            json!({ "status": "approved", "created_ms": 2, "pending_change": "912", "file_scopes": ["same/**"] }),
        );
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let runner2 = Arc::new(ScriptedBarrierRunner {
            calls: std::sync::Mutex::new(Vec::new()),
            block_id: Some("t-inflight".to_string()),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let train2 = PromoteTrain::with_runners(
            store2.as_hooked_backend(),
            caller,
            Arc::new(RwLock::new(cfg)),
            runner2.clone(),
            Arc::new(CmdPromoteRunner),
        );
        let t2 = train2.clone();
        let handle = tokio::spawn(async move { t2.run_submit_once().await.unwrap() });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        fail_pause_state.store(true, Ordering::Release);
        release.notify_one();
        let rep2 = handle.await.unwrap();
        assert_eq!(runner2.calls.lock().unwrap().as_slice(), &["t-inflight"]);
        assert_eq!(rep2.submitted, vec![("t-inflight".to_string(), 911)]);
        let inflight = store2.node_get("t-inflight").unwrap().unwrap();
        assert_eq!(inflight.body["submitted_change"], json!(911));
        let unstarted = store2.node_get("t-unstarted").unwrap().unwrap();
        assert_eq!(unstarted.version, 1);
        assert!(!task_has_submitted_field(&unstarted));
    }

    #[test]
    fn double_save_after_concurrent_control_mutations_preserves_control_state() {
        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        let train = PromoteTrain::new(
            store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let empty_ledger = BTreeMap::new();

        // (a) Concurrent double kick_train + monotonic next_batch_seq / last_binary_promoted_at_ms.
        let mut initial = PromoteTrainState {
            last_promoted_rev: 90,
            last_binary_promoted_at_ms: Some(1_200),
            next_batch_seq: 3,
            blocked_culprit_cl: Some(100),
            blocked_batch_tip: Some(100),
            blocked_culprit_tier: Some(BatchTier::Binary),
            blocked_since_ms: Some(900),
            control_seq: 8,
            updated_at_ms: 1_000,
            ..Default::default()
        };
        initial.failed_revs.insert(100, "canary failed".into());
        let v1 = train.save_state(&initial, 0).unwrap();

        let (mut in_flight, ver_loaded) = train.load_state().unwrap();
        assert_eq!(ver_loaded, v1);

        let mut op_state = in_flight.clone();
        op_state.control_seq = 9;
        op_state.kick_requested_at_ms = Some(2_000);
        op_state.next_batch_seq = 5;
        op_state.last_binary_promoted_at_ms = Some(1_900);
        op_state.updated_at_ms = 2_000;
        let v2 = train.save_state(&op_state, v1).unwrap();
        op_state.control_seq = 10;
        op_state.kick_requested_at_ms = Some(2_500);
        op_state.updated_at_ms = 2_500;
        let _v3 = train.save_state(&op_state, v2).unwrap();

        in_flight.last_error = Some("probe 1 failed".into());
        in_flight.updated_at_ms = 3_000;
        let v4 = train.save_state_in_place(&mut in_flight, v1).unwrap();
        assert_eq!(in_flight.control_seq, 10);
        assert_eq!(in_flight.kick_requested_at_ms, Some(2_500));

        in_flight.last_error = Some("probe 2 failed".into());
        in_flight.updated_at_ms = 3_500;
        let v5 = train.save_state_in_place(&mut in_flight, v4).unwrap();
        assert!(v5 > v4);

        let (persisted, ver_after) = train.load_state().unwrap();
        assert_eq!(ver_after, v5);
        assert_eq!(persisted.control_seq, 10);
        assert_eq!(persisted.kick_requested_at_ms, Some(2_500));
        assert_eq!(persisted.next_batch_seq, 5);
        assert_eq!(persisted.last_binary_promoted_at_ms, Some(1_900));
        assert_eq!(persisted.blocked_culprit_cl, Some(100));
        assert_eq!(persisted.blocked_since_ms, Some(900));
        assert_eq!(persisted.last_error.as_deref(), Some("probe 2 failed"));

        // (b) Concurrent pause_train + resume_train across double save.
        let (mut pause_inflight, pv1) = train.load_state().unwrap();
        let pause_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "pause_train",
            "lane": "promote",
            "reason": "maintenance window",
        }))
        .unwrap();
        crate::control::handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &pause_req, &empty_ledger)
            .unwrap();

        pause_inflight.last_error = Some("mid-pause 1".into());
        pause_inflight.updated_at_ms = 4_000;
        let pv2 = train.save_state_in_place(&mut pause_inflight, pv1).unwrap();
        pause_inflight.last_error = Some("mid-pause 2".into());
        pause_inflight.updated_at_ms = 4_500;
        let pv3 = train.save_state_in_place(&mut pause_inflight, pv2).unwrap();
        let (paused_st, _) = train.load_state().unwrap();
        assert!(paused_st.paused);
        assert_eq!(paused_st.pause_reason.as_deref(), Some("maintenance window"));
        assert_eq!(paused_st.paused_by.as_deref(), Some("human:owner"));
        assert!(paused_st.paused_at_ms.is_some());
        assert_eq!(paused_st.control_seq, 11);
        assert_eq!(paused_st.blocked_since_ms, Some(900));

        let (mut resume_inflight, rv1) = (pause_inflight, pv3);
        let resume_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "resume_train",
            "lane": "promote",
        }))
        .unwrap();
        crate::control::handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &resume_req, &empty_ledger)
            .unwrap();
        resume_inflight.last_error = Some("mid-resume 1".into());
        let rv2 = train
            .save_state_in_place(&mut resume_inflight, rv1)
            .unwrap();
        resume_inflight.last_error = Some("mid-resume 2".into());
        let rv3 = train
            .save_state_in_place(&mut resume_inflight, rv2)
            .unwrap();
        let (resumed_st, _) = train.load_state().unwrap();
        assert!(!resumed_st.paused);
        assert!(resumed_st.pause_reason.is_none());
        assert!(resumed_st.paused_by.is_none());
        assert!(resumed_st.paused_at_ms.is_none());
        assert_eq!(resumed_st.control_seq, 12);

        // (c) Concurrent kick_train with override_culprit_rev = 100 across double save.
        let (mut ov_inflight, ov1) = (resume_inflight, rv3);
        let override_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 100,
            "reason": "suspected infra flake",
        }))
        .unwrap();
        crate::control::handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &owner,
            false,
            &cfg,
            &override_req,
            &empty_ledger,
        )
        .unwrap();

        ov_inflight.last_error = Some("stale pre-override 1".into());
        ov_inflight.updated_at_ms = 5_000;
        let ov2 = train.save_state_in_place(&mut ov_inflight, ov1).unwrap();
        ov_inflight.last_error = Some("stale pre-override 2".into());
        ov_inflight.updated_at_ms = 5_500;
        let _ov3 = train.save_state_in_place(&mut ov_inflight, ov2).unwrap();

        let (ov_saved, _) = train.load_state().unwrap();
        assert_eq!(ov_saved.control_seq, 13);
        assert_eq!(ov_saved.override_culprit_seq, 13);
        assert_eq!(ov_saved.overridden_culprit_rev, Some(100));
        assert!(ov_saved.kick_requested_at_ms.is_some());
        assert_eq!(ov_saved.blocked_culprit_cl, None);
        assert_eq!(ov_saved.blocked_batch_tip, None);
        assert_eq!(ov_saved.blocked_culprit_tier, None);
        assert_eq!(ov_saved.blocked_since_ms, None);
        assert!(!ov_saved.failed_revs.contains_key(&100));
        assert_eq!(ov_inflight, ov_saved);
    }

    #[test]
    fn save_state_in_place_merges_owner_state_on_attempt_zero_and_keeps_state_clean_on_err() {
        use impromptu_store::backend::{StoreRead, StoreReadResult};
        use impromptu_store::{
            CommitResult, Handle, MemoryBackend, StoreBackend, StoreSubscription, TableSchema,
        };

        // (a) Non-owner caller merges newer owner control state on attempt 0 (no PreconditionFailed).
        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        let owner_train = PromoteTrain::new(
            store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let owner_seed = PromoteTrainState {
            paused: true,
            pause_reason: Some("owner freeze".into()),
            paused_by: Some("human:owner".into()),
            paused_at_ms: Some(2_000),
            next_batch_seq: 12,
            last_binary_promoted_at_ms: Some(4_200),
            control_seq: 5,
            updated_at_ms: 2_000,
            ..Default::default()
        };
        owner_train.save_state(&owner_seed, 0).unwrap();

        let daemon_train = PromoteTrain::new(
            store.as_hooked_backend(),
            Caller::store(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let mut daemon_state = PromoteTrainState {
            last_promoted_rev: 50,
            updated_at_ms: 2_100,
            ..Default::default()
        };
        let v1 = daemon_train
            .save_state_in_place(&mut daemon_state, 0)
            .unwrap();
        assert_eq!(v1, 1);
        assert!(daemon_state.paused);
        assert_eq!(daemon_state.pause_reason.as_deref(), Some("owner freeze"));
        assert_eq!(daemon_state.control_seq, 5);
        assert_eq!(daemon_state.next_batch_seq, 12);
        assert_eq!(daemon_state.last_binary_promoted_at_ms, Some(4_200));

        // Second save at v1 preserves attempt-0 merged control fields.
        daemon_state.last_error = Some("transient".into());
        let v2 = daemon_train
            .save_state_in_place(&mut daemon_state, v1)
            .unwrap();
        assert_eq!(v2, 2);
        let (reloaded, _) = daemon_train.load_state().unwrap();
        assert!(reloaded.paused);
        assert_eq!(reloaded.control_seq, 5);
        assert_eq!(reloaded.next_batch_seq, 12);
        assert_eq!(reloaded.last_binary_promoted_at_ms, Some(4_200));

        // (b) Exhausted CAS retries return Err without mutating caller's in-memory state.
        struct AlwaysContendedBackend {
            inner: Arc<MemoryBackend>,
        }
        impl StoreBackend for AlwaysContendedBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn commit(
                &self,
                _preconditions: &[Precondition],
                _ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                Err(CommitError::PreconditionFailed("forced contention".into()))
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(req)
            }
            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let inner = Arc::new(MemoryBackend::new());
        let seed_store = Store::from_backend_unhooked(Arc::clone(&inner) as Arc<dyn StoreBackend>);
        let seed_train = PromoteTrain::new(
            seed_store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let newer = PromoteTrainState {
            paused: true,
            control_seq: 99,
            next_batch_seq: 77,
            updated_at_ms: 9_000,
            ..Default::default()
        };
        let seeded_v = seed_train.save_state(&newer, 0).unwrap();

        let contended_store = Store::from_backend_unhooked(Arc::new(AlwaysContendedBackend {
            inner: Arc::clone(&inner),
        }));
        let contended_train =
            PromoteTrain::new(contended_store.as_hooked_backend(), owner, Arc::new(RwLock::new(cfg)));
        let mut caller_state = PromoteTrainState {
            last_promoted_rev: 10,
            control_seq: 1,
            last_error: Some("local".into()),
            updated_at_ms: 1_000,
            ..Default::default()
        };
        let snapshot_before = caller_state.clone();
        let err = contended_train
            .save_state_in_place(&mut caller_state, seeded_v)
            .unwrap_err();
        assert!(err.contains("forced contention") || err.contains("CAS contention"), "{err}");
        assert_eq!(
            caller_state, snapshot_before,
            "failed save_state_in_place must not partially mutate caller state"
        );
    }

    #[tokio::test]
    async fn prior_blocked_probe_respects_concurrent_override_while_fresh_post_override_failure_reblocks() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BarrierPromoteRunner {
            fail_revs: std::sync::Mutex<BTreeSet<u64>>,
            block_rev: std::sync::Mutex<Option<u64>>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
            blocked_once: AtomicBool,
        }

        impl PromoteRunner for BarrierPromoteRunner {
            fn diff_range<'a>(
                &'a self,
                _from_rev: u64,
                to_rev: u64,
                _batch_cls: &'a [u64],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<DiffRangeResult, String>> {
                Box::pin(async move {
                    let file = RepoChangedFile::new(
                        "packages/flywheel/src/promote_train.rs",
                        false,
                    );
                    Ok(DiffRangeResult {
                        files: vec![file.clone()],
                        per_rev: BTreeMap::from([(to_rev, vec![file])]),
                    })
                })
            }

            fn verify_docs<'a>(
                &'a self,
                _from_rev: u64,
                _to_rev: u64,
                _batch_cls: &'a [u64],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }

            fn promote_ui<'a>(
                &'a self,
                _from_rev: u64,
                _to_rev: u64,
                _min_binary_cl: u64,
                _batch_cls: &'a [u64],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }

            fn verify_canary_rev<'a>(
                &'a self,
                rev: u64,
                _tier: BatchTier,
                _min_binary_cl: u64,
                _tip_task: &'a Node,
                _batch_cls: &'a [u64],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
                Box::pin(async move {
                    let should_block =
                        *self.block_rev.lock().unwrap() == Some(rev)
                            && !self.blocked_once.swap(true, Ordering::AcqRel);
                    if should_block {
                        self.entered.notify_one();
                        self.release.notified().await;
                    }
                    if self.fail_revs.lock().unwrap().contains(&rev) {
                        Err(PromoteCmdError::Fatal(format!("canary failed at rev {rev}")))
                    } else {
                        Ok(json!({ "rev": rev }))
                    }
                })
            }

            fn promote_main_rev<'a>(
                &'a self,
                rev: u64,
                _tier: BatchTier,
                _min_binary_cl: u64,
                _tip_task: &'a Node,
                _batch_cls: &'a [u64],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
                Box::pin(async move { Ok(json!({ "promoted": rev })) })
            }

            fn rollback_main<'a>(
                &'a self,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(async { Ok(()) })
            }
        }

        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let mut cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        cfg.promotion.stage_dev_cmd = Some(vec!["mock-stage".into()]);
        cfg.promotion.promote_main_cmd = Some(vec!["mock-promote".into()]);
        cfg.promotion.auto_bisect = true;
        cfg.promotion.binary_promote_cooldown_secs = 0;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let promote_runner = Arc::new(BarrierPromoteRunner {
            fail_revs: std::sync::Mutex::new(BTreeSet::from([100u64, 101u64])),
            block_rev: std::sync::Mutex::new(Some(101)),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            blocked_once: AtomicBool::new(false),
        });
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
            Arc::new(CmdSubmitRunner),
            promote_runner.clone(),
        );

        let mut initial = PromoteTrainState {
            last_promoted_rev: 90,
            control_seq: 8,
            updated_at_ms: 1_000,
            ..Default::default()
        };
        initial.set_blocked_culprit(100, 100, BatchTier::Binary, 1_000);
        initial.failed_revs.insert(100, "initial culprit failure".into());
        train.save_state(&initial, 0).unwrap();

        put_task(
            &store,
            &owner,
            "t-100",
            "approved",
            json!({ "status": "approved", "created_ms": 1, "submitted_change": "100" }),
        );
        put_task(
            &store,
            &owner,
            "t-101",
            "approved",
            json!({ "status": "approved", "created_ms": 2, "submitted_change": "101" }),
        );

        // Launch in-flight prior_blocked probe for rev 101 behind culprit 100.
        let train_bg = train.clone();
        let handle = tokio::spawn(async move { train_bg.run_promote_once().await.unwrap() });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();

        // Operator concurrently overrides culprit 100 while probe 101 is in flight.
        let override_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 100,
            "reason": "recheck after infra recovery",
        }))
        .unwrap();
        crate::control::handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &owner,
            false,
            &cfg,
            &override_req,
            &BTreeMap::new(),
        )
        .unwrap();

        release.notify_one();
        let outcome = handle.await.unwrap();
        assert!(
            matches!(outcome, PromoteStepOutcome::Failed { .. }),
            "overridden prior_blocked probe must not return DeferredBehindCulprit, got {outcome:?}"
        );

        let (after_probe, _) = train.load_state().unwrap();
        assert_eq!(after_probe.control_seq, 9);
        assert_eq!(after_probe.override_culprit_seq, 9);
        assert_eq!(after_probe.overridden_culprit_rev, Some(100));
        assert_eq!(
            after_probe.blocked_culprit_cl, None,
            "in-flight prior_blocked probe must not re-stamp overridden culprit 100"
        );
        assert_eq!(after_probe.blocked_batch_tip, None);
        assert_eq!(after_probe.blocked_culprit_tier, None);
        assert_eq!(after_probe.blocked_since_ms, None);
        assert!(!after_probe.failed_revs.contains_key(&100));
        assert!(after_probe.failed_revs.contains_key(&101));

        // Now a fresh post-override promotion pass runs without prior_blocked:
        // bisection re-isolates culprit 100 and records a fresh blocked_since_ms.
        wait_next_ms(&store, 1_000);
        let outcome2 = train.run_promote_once().await.unwrap();
        assert!(
            matches!(
                outcome2,
                PromoteStepOutcome::Bisected {
                    culprit_cl: 100,
                    ..
                }
            ),
            "fresh post-override bisection must re-isolate culprit 100, got {outcome2:?}"
        );
        let (after_bisect, _) = train.load_state().unwrap();
        assert_eq!(after_bisect.blocked_culprit_cl, Some(100));
        assert_eq!(after_bisect.blocked_batch_tip, Some(101));
        assert!(
            after_bisect
                .blocked_since_ms
                .is_some_and(|ts| ts > 1_000),
            "fresh post-override culprit must set a fresh blocked_since_ms, got {:?}",
            after_bisect.blocked_since_ms
        );
        assert_eq!(after_bisect.control_seq, 9);
        assert_eq!(after_bisect.override_culprit_seq, 9);
    }

    #[tokio::test]
    async fn blocked_since_ms_lifecycle_and_serde_backward_compatibility() {
        // 1. Legacy JSON without blocked_since_ms deserializes as None and stays omitted.
        let legacy: PromoteTrainState = serde_json::from_value(json!({
            "last_promoted_rev": 50,
            "blocked_culprit_cl": 100,
            "blocked_batch_tip": 100,
            "updated_at_ms": 1_000,
        }))
        .unwrap();
        assert_eq!(legacy.blocked_since_ms, None);
        let reserialized = serde_json::to_value(&legacy).unwrap();
        assert!(
            reserialized.get("blocked_since_ms").is_none(),
            "None blocked_since_ms must be omitted during serialization"
        );

        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let cfg = FlywheelConfig {
            enabled: true,
            ..FlywheelConfig::default()
        };
        let train = PromoteTrain::new(
            store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let empty_ledger = BTreeMap::new();

        // 2. Setting culprit 100 at t1 records Some(t1).
        let t1 = 10_000;
        let mut st = PromoteTrainState {
            last_promoted_rev: 50,
            updated_at_ms: t1,
            ..Default::default()
        };
        st.set_blocked_culprit(100, 100, BatchTier::Binary, t1);
        assert_eq!(st.blocked_since_ms, Some(t1));
        train.save_state(&st, 0).unwrap();

        // 3. Non-override kick_train at t2 updates updated_at_ms while keeping blocked_since_ms = Some(t1).
        let kick_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "kick_train",
            "lane": "promote",
        }))
        .unwrap();
        crate::control::handle_control_rpc(store.as_hooked_backend().as_ref(), &owner, false, &cfg, &kick_req, &empty_ledger)
            .unwrap();
        let (mut after_kick, kick_ver) = train.load_state().unwrap();
        assert!(after_kick.updated_at_ms > t1);
        assert_eq!(after_kick.blocked_culprit_cl, Some(100));
        assert_eq!(
            after_kick.blocked_since_ms,
            Some(t1),
            "non-override kick_train must preserve blocked_since_ms"
        );

        // 4. Advancing blocked_batch_tip for same culprit 100 at t3 keeps Some(t1).
        let t3 = after_kick.updated_at_ms + 500;
        after_kick.set_blocked_culprit(100, 105, BatchTier::Binary, t3);
        assert_eq!(after_kick.blocked_batch_tip, Some(105));
        assert_eq!(
            after_kick.blocked_since_ms,
            Some(t1),
            "advancing blocked_batch_tip for same culprit must preserve blocked_since_ms"
        );

        // 5. Switching to different culprit 200 at t4 sets Some(t4).
        let t4 = t3 + 500;
        after_kick.set_blocked_culprit(200, 205, BatchTier::Binary, t4);
        assert_eq!(after_kick.blocked_culprit_cl, Some(200));
        assert_eq!(after_kick.blocked_since_ms, Some(t4));
        train
            .save_state_in_place(&mut after_kick, kick_ver)
            .unwrap();

        // 6a. Clearing via control.rs override_culprit_rev sets None.
        let override_req: crate::control::ControlReq = serde_json::from_value(json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 200,
            "reason": "manual override",
        }))
        .unwrap();
        crate::control::handle_control_rpc(
            store.as_hooked_backend().as_ref(),
            &owner,
            false,
            &cfg,
            &override_req,
            &empty_ledger,
        )
        .unwrap();
        let (after_override, _) = train.load_state().unwrap();
        assert_eq!(after_override.blocked_culprit_cl, None);
        assert_eq!(after_override.blocked_since_ms, None);

        // 6b. Clearing via merge_control_from sets None.
        let mut stale_blocked = PromoteTrainState {
            control_seq: 1,
            updated_at_ms: 1_000,
            ..Default::default()
        };
        stale_blocked.set_blocked_culprit(100, 102, BatchTier::Binary, 900);
        stale_blocked.failed_revs.insert(100, "err".into());
        let latest_override = PromoteTrainState {
            control_seq: 2,
            override_culprit_seq: 2,
            overridden_culprit_rev: Some(100),
            updated_at_ms: 2_000,
            ..Default::default()
        };
        stale_blocked.merge_control_from(&latest_override);
        assert_eq!(stale_blocked.blocked_culprit_cl, None);
        assert_eq!(stale_blocked.blocked_since_ms, None);
        assert!(!stale_blocked.failed_revs.contains_key(&100));

        // 6c. Clearing when last_promoted_rev >= culprit_cl in run_promote_once sets None.
        let (mut st_promoted, ver_promoted) = train.load_state().unwrap();
        st_promoted.last_promoted_rev = 300;
        st_promoted.set_blocked_culprit(250, 260, BatchTier::Binary, 5_000);
        train
            .save_state_in_place(&mut st_promoted, ver_promoted)
            .unwrap();
        put_task(
            &store,
            &owner,
            "t-301",
            "approved",
            json!({ "status": "approved", "created_ms": 1, "submitted_change": "301" }),
        );
        let outcome = train.run_promote_once().await.unwrap();
        assert_eq!(outcome, PromoteStepOutcome::Idle);
        let (cleared_st, _) = train.load_state().unwrap();
        assert_eq!(cleared_st.blocked_culprit_cl, None);
        assert_eq!(cleared_st.blocked_since_ms, None);
    }

    fn build_oversized_utf8_error() -> String {
        let mut s = String::with_capacity(160 * 1024);
        s.push_str(&"A".repeat(490));
        s.push_str("https://build.example.invalid/results/inv-98765 ");
        let pad_to_head_cut = 1022usize.saturating_sub(s.len());
        s.push_str(&"B".repeat(pad_to_head_cut));
        // 4-byte UTF-8 char straddling HEAD_BYTES (1024): occupies bytes 1022..1026.
        s.push('🚀');
        s.push_str(&"C".repeat(148 * 1024));
        // Dense 4-byte UTF-8 chars around the tail cut so tail_start lands mid-codepoint.
        for _ in 0..1024 {
            s.push('🦀');
        }
        s.push_str("tail-context ");
        s.push_str(&"D".repeat(2900));
        s.push_str(" FAILED: //pkg:alpha_test\\nExecuted 452 out of 455 tests: 452 pass and 3 fail.");
        assert!(s.len() > 150 * 1024);
        assert!(!s.contains('\n'), "fixture must be a single line");
        s
    }

    fn put_thread_root(store: &Store, caller: &Caller, id: &str) {
        let tags = normalize_tags(["message", FLYWHEEL_CHANNEL_TAG]).unwrap();
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags,
                    owner: caller.principal.clone(),
                    body: json!({
                        "body": "root",
                        "author": "lead",
                        "channel": "imp::flywheel",
                    }),
                }],
            )
            .unwrap();
    }

    fn thread_note_bodies(store: &Store, task_id: &str) -> Vec<String> {
        let dst = Handle::Node(task_id.to_string()).to_string();
        let edges = store
            .edge_list_kind(None, Some(&dst), Some(EDGE_ABOUT))
            .unwrap();
        let mut msgs: Vec<(i64, String, String)> = edges
            .into_iter()
            .filter_map(|e| store.node_get(&e.src).ok().flatten())
            .filter(|n| !n.deleted && n.has_tag("message"))
            .filter_map(|n| {
                let ts = n.body.get("created_at").and_then(Value::as_i64).unwrap_or(0);
                let body = n.body.get("body").and_then(Value::as_str)?.to_string();
                Some((ts, n.id, body))
            })
            .collect();
        msgs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        msgs.into_iter().map(|(_, _, b)| b).collect()
    }

    #[test]
    fn persisted_submit_promote_errors_and_notes_are_bounded_utf8_safe() {
        let store = in_memory_store();
        let caller = Caller::new("agent:lead");
        let cfg = FlywheelConfig {
            enabled: true,
            landing: crate::config::LandingConfig {
                max_consecutive_failures: 2,
                retry_backoff_ms: 5_000,
                ..Default::default()
            },
            ..FlywheelConfig::default()
        };
        let train = PromoteTrain::new(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        put_thread_root(&store, &caller, "thread-ec1");
        let oversized = build_oversized_utf8_error();
        let url_needle = "https://build.example.invalid/results/inv-98765";
        let tail_needle = "FAILED: //pkg:alpha_test\\nExecuted 452 out of 455 tests: 452 pass and 3 fail.";

        // EC1a: build_submit_rebound_patch bounds last_submit_error and fast_track_invalidated.reason.
        let ft_task = put_task(
            &store,
            &caller,
            "t-rebound-ft",
            "approved",
            json!({
                "status": "approved",
                "thread_id": "thread-ec1",
                "pending_change": "700",
                "fast_track_approval": { "change_id": "700", "snapshot_hash": "snap-700" },
            }),
        );
        let patch = build_submit_rebound_patch(&ft_task, &oversized, 2, 10_000);
        for (label, val) in [
            ("last_submit_error", patch["last_submit_error"].as_str().unwrap()),
            (
                "fast_track_invalidated.reason",
                patch["fast_track_invalidated"]["reason"].as_str().unwrap(),
            ),
        ] {
            assert!(
                val.len() <= MAX_CACHED_FAILURE_ERROR_BYTES,
                "{label} exceeded cap: {} bytes",
                val.len()
            );
            assert!(val.contains(url_needle), "{label} missing head URL");
            assert!(val.contains(tail_needle), "{label} missing tail summary");
            assert_eq!(val.matches("...[truncated]...").count(), 1, "{label}");
        }

        // EC1b + EC4: TempFail bounds last_submit_error and preserves had_prior_tempfail_marker.
        let tf_task = put_task(
            &store,
            &caller,
            "t-tempfail",
            "approved",
            json!({ "status": "approved", "thread_id": "thread-ec1", "pending_change": "701" }),
        );
        let mut rep = SubmitRunReport::default();
        train
            .apply_submit_outcome(
                &tf_task,
                SubmitOutcome::TempFail { error: oversized.clone() },
                &cfg,
                &mut rep,
            )
            .unwrap();
        let tf_after = store.node_get("t-tempfail").unwrap().unwrap();
        let tf_err = tf_after.body["last_submit_error"].as_str().unwrap();
        assert!(tf_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(tf_err.contains(url_needle) && tf_err.contains(tail_needle));
        assert!(
            train.had_prior_tempfail_marker(&tf_after),
            "bounded TempFail error must keep had_prior_tempfail_marker true"
        );

        // EC1b: Fatal retry (1st) and Fatal rebound (2nd) bound last_submit_error & thread note.
        let fatal_task = put_task(
            &store,
            &caller,
            "t-fatal",
            "approved",
            json!({ "status": "approved", "thread_id": "thread-ec1", "pending_change": "702" }),
        );
        train
            .apply_submit_outcome(
                &fatal_task,
                SubmitOutcome::Fatal { error: oversized.clone() },
                &cfg,
                &mut rep,
            )
            .unwrap();
        let fatal_retry = store.node_get("t-fatal").unwrap().unwrap();
        let retry_err = fatal_retry.body["last_submit_error"].as_str().unwrap();
        assert!(retry_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(retry_err.contains(url_needle) && retry_err.contains(tail_needle));

        train
            .apply_submit_outcome(
                &fatal_retry,
                SubmitOutcome::Fatal { error: oversized.clone() },
                &cfg,
                &mut rep,
            )
            .unwrap();
        let fatal_rebound = store.node_get("t-fatal").unwrap().unwrap();
        let reb_err = fatal_rebound.body["last_submit_error"].as_str().unwrap();
        assert!(reb_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(reb_err.contains(url_needle) && reb_err.contains(tail_needle));
        let fatal_notes = thread_note_bodies(&store, "t-fatal");
        assert_eq!(fatal_notes.len(), 1);
        let fn_body = &fatal_notes[0];
        assert!(fn_body.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(fn_body.starts_with("[flywheel] submit failed 2x for t-fatal: "));
        assert!(fn_body.ends_with(" (returned to in_progress)"));
        assert!(fn_body.contains(url_needle) && fn_body.contains(tail_needle));
        assert_eq!(fn_body.matches("...[truncated]...").count(), 1);

        // EC1b: Conflict rebound bounds last_submit_error & thread note.
        let conflict_task = put_task(
            &store,
            &caller,
            "t-conflict",
            "approved",
            json!({ "status": "approved", "thread_id": "thread-ec1", "pending_change": "703" }),
        );
        train
            .apply_submit_outcome(
                &conflict_task,
                SubmitOutcome::Conflict { error: oversized.clone() },
                &cfg,
                &mut rep,
            )
            .unwrap();
        let conflict_after = store.node_get("t-conflict").unwrap().unwrap();
        let cf_err = conflict_after.body["last_submit_error"].as_str().unwrap();
        assert!(cf_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(cf_err.contains(url_needle) && cf_err.contains(tail_needle));
        let conflict_notes = thread_note_bodies(&store, "t-conflict");
        assert_eq!(conflict_notes.len(), 1);
        let cn_body = &conflict_notes[0];
        assert!(cn_body.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(cn_body.starts_with("[flywheel] submit conflict on t-conflict: "));
        assert!(cn_body.ends_with(" (returned to in_progress)"));
        assert!(cn_body.contains(url_needle) && cn_body.contains(tail_needle));
        assert_eq!(cn_body.matches("...[truncated]...").count(), 1);

        // EC1c: mark_task_blocked_promote bounds last_promote_error & thread note.
        let prom_task = put_task(
            &store,
            &caller,
            "t-promote-blocked",
            "approved",
            json!({ "status": "approved", "thread_id": "thread-ec1", "submitted_change": "704" }),
        );
        train
            .mark_task_blocked_promote(&prom_task, &oversized, true)
            .unwrap();
        let prom_after = store.node_get("t-promote-blocked").unwrap().unwrap();
        let pe = prom_after.body["last_promote_error"].as_str().unwrap();
        assert!(pe.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(pe.contains(url_needle) && pe.contains(tail_needle));
        let prom_notes = thread_note_bodies(&store, "t-promote-blocked");
        assert_eq!(prom_notes.len(), 1);
        let pn_body = &prom_notes[0];
        assert!(pn_body.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(pn_body.starts_with("[flywheel] promote failed for t-promote-blocked: "));
        assert!(pn_body.ends_with(" (marked status:blocked)"));
        assert!(pn_body.contains(url_needle) && pn_body.contains(tail_needle));
        assert_eq!(pn_body.matches("...[truncated]...").count(), 1);

        // EC1d + EC2: post_task_note_best_effort_pub peel note, exact-boundary, and already-truncated.
        let peel_task = put_task(
            &store,
            &caller,
            "t-peel-notes",
            "in_progress",
            json!({ "status": "in_progress", "thread_id": "thread-ec1" }),
        );
        train.post_task_note_best_effort_pub(
            &peel_task,
            &format!("[flywheel] merge-train peeled t-peel-notes (batch #99): {oversized} (returned to in_progress)"),
            100,
        );
        let exact_4096 = "x".repeat(MAX_CACHED_FAILURE_ERROR_BYTES);
        train.post_task_note_best_effort_pub(&peel_task, "", 200);
        train.post_task_note_best_effort_pub(&peel_task, "short note", 300);
        train.post_task_note_best_effort_pub(&peel_task, &exact_4096, 400);
        let already_trunc = truncate_cached_failure_error(&oversized);
        assert!(already_trunc.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        train.post_task_note_best_effort_pub(
            &peel_task,
            &format!(
                "[flywheel] merge-train peeled t-peel-notes (batch #100): {already_trunc} (returned to in_progress)"
            ),
            500,
        );

        let peel_notes = thread_note_bodies(&store, "t-peel-notes");
        assert_eq!(peel_notes.len(), 5);
        // Oversized peel note.
        assert!(peel_notes[0].len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(peel_notes[0].starts_with("[flywheel] merge-train peeled t-peel-notes (batch #99): "));
        assert!(peel_notes[0].ends_with(" (returned to in_progress)"));
        assert!(peel_notes[0].contains(url_needle) && peel_notes[0].contains(tail_needle));
        assert_eq!(peel_notes[0].matches("...[truncated]...").count(), 1);
        // Empty, short, and exact-4096 pass through verbatim without marker.
        assert_eq!(peel_notes[1], "");
        assert_eq!(peel_notes[2], "short note");
        assert_eq!(peel_notes[3], exact_4096);
        assert!(!peel_notes[3].contains("...[truncated]..."));
        // Wrapping an already-truncated 4096-byte error does not duplicate ...[truncated]...
        assert!(peel_notes[4].len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(peel_notes[4].starts_with("[flywheel] merge-train peeled t-peel-notes (batch #100): "));
        assert!(peel_notes[4].ends_with(" (returned to in_progress)"));
        assert!(peel_notes[4].contains(url_needle) && peel_notes[4].contains(tail_needle));
        assert_eq!(
            peel_notes[4].matches("...[truncated]...").count(),
            1,
            "already-truncated note must not duplicate marker"
        );

        // Exact-boundary check on build_submit_rebound_patch too.
        for verbatim in ["", "short err", exact_4096.as_str()] {
            let p = build_submit_rebound_patch(&ft_task, verbatim, 1, 20_000);
            assert_eq!(p["last_submit_error"].as_str().unwrap(), verbatim);
            assert_eq!(p["fast_track_invalidated"]["reason"].as_str().unwrap(), verbatim);
        }
    }

    #[test]
    fn emit_flywheel_event_pub_bounds_only_oversized_top_level_error_and_reason() {
        let store = in_memory_store();
        let caller = Caller::new("agent:lead");
        let cfg = FlywheelConfig { enabled: true, ..FlywheelConfig::default() };
        let train = PromoteTrain::new(store.as_hooked_backend(), caller, Arc::new(RwLock::new(cfg)));
        let oversized = build_oversized_utf8_error();
        let url_needle = "https://build.example.invalid/results/inv-98765";
        let tail_needle = "FAILED: //pkg:alpha_test\\nExecuted 452 out of 455 tests: 452 pass and 3 fail.";
        let exact_4096 = "e".repeat(MAX_CACHED_FAILURE_ERROR_BYTES);

        // 1. Oversized error + reason on flywheel.batch.peeled with sibling fields preserved.
        train
            .emit_flywheel_event_pub(
                "flywheel.batch.peeled",
                "batch:42",
                json!({
                    "batch_id": 42,
                    "task_id": "t-peel",
                    "conflict_files": ["packages/flywheel/src/promote_train.rs"],
                    "action": "peeled",
                    "error": oversized,
                    "reason": oversized,
                }),
            )
            .unwrap();

        // 2. Exact-4096 error and short reason stay verbatim.
        train
            .emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                "batch:43",
                json!({
                    "action": "exact_boundary",
                    "error": exact_4096,
                    "reason": "short",
                }),
            )
            .unwrap();

        // 3. Non-string error/reason (null, object, number) stay untouched.
        train
            .emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                "batch:44",
                json!({ "action": "non_string_null_obj", "error": null, "reason": { "code": 500 } }),
            )
            .unwrap();
        train
            .emit_flywheel_event_pub(
                EVENT_TRACE_PROMOTE_TRAIN,
                "batch:45",
                json!({ "action": "non_string_num", "error": 7, "reason": 42 }),
            )
            .unwrap();

        // 4. Non-object payloads stay untouched.
        train
            .emit_flywheel_event_pub(EVENT_TRACE_PROMOTE_TRAIN, "batch:46", json!(["raw", 1]))
            .unwrap();

        let evs = store.events_since(0, None).unwrap();
        assert_eq!(evs.len(), 5);

        let p0 = &evs[0].payload;
        assert_eq!(p0["batch_id"], 42);
        assert_eq!(p0["task_id"], "t-peel");
        assert_eq!(p0["conflict_files"], json!(["packages/flywheel/src/promote_train.rs"]));
        assert_eq!(p0["action"], "peeled");
        for key in ["error", "reason"] {
            let s = p0[key].as_str().unwrap();
            assert!(s.len() <= MAX_CACHED_FAILURE_ERROR_BYTES, "{key} too long: {}", s.len());
            assert!(s.contains(url_needle) && s.contains(tail_needle), "{key}");
            assert_eq!(s.matches("...[truncated]...").count(), 1, "{key}");
        }

        assert_eq!(evs[1].payload["error"], json!(exact_4096));
        assert_eq!(evs[1].payload["reason"], json!("short"));
        assert_eq!(evs[2].payload["error"], Value::Null);
        assert_eq!(evs[2].payload["reason"], json!({ "code": 500 }));
        assert_eq!(evs[3].payload["error"], json!(7));
        assert_eq!(evs[3].payload["reason"], json!(42));
        assert_eq!(evs[4].payload, json!(["raw", 1]));
    }

    #[test]
    fn save_state_in_place_and_save_merge_train_state_bound_last_error_and_keep_caller_clean_on_err() {
        use impromptu_store::backend::{StoreRead, StoreReadResult};
        use impromptu_store::{
            CommitResult, Handle, MemoryBackend, StoreBackend, StoreSubscription, TableSchema,
        };

        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        let cfg = FlywheelConfig { enabled: true, ..FlywheelConfig::default() };
        let train = PromoteTrain::new(
            store.as_hooked_backend(),
            owner.clone(),
            Arc::new(RwLock::new(cfg.clone())),
        );
        let oversized = build_oversized_utf8_error();
        let url_needle = "https://build.example.invalid/results/inv-98765";
        let tail_needle = "FAILED: //pkg:alpha_test\\nExecuted 452 out of 455 tests: 452 pass and 3 fail.";

        // 1. save_merge_train_state bounds persisted last_error.
        let mt_in = MergeTrainState {
            last_error: Some(oversized.clone()),
            updated_at_ms: 1_000,
            ..Default::default()
        };
        train.save_merge_train_state(&mt_in, 0).unwrap();
        let (mt_out, _) = train.load_merge_train_state().unwrap();
        let mt_err = mt_out.last_error.as_deref().unwrap();
        assert!(mt_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(mt_err.contains(url_needle) && mt_err.contains(tail_needle));

        // 2. save_state_in_place bounds persisted and in-memory last_error on Ok.
        let mut pt_in = PromoteTrainState {
            last_error: Some(oversized.clone()),
            updated_at_ms: 2_000,
            ..Default::default()
        };
        let pt_v1 = train.save_state_in_place(&mut pt_in, 0).unwrap();
        let (pt_out, _) = train.load_state().unwrap();
        let pt_err = pt_out.last_error.as_deref().unwrap();
        assert!(pt_err.len() <= MAX_CACHED_FAILURE_ERROR_BYTES);
        assert!(pt_err.contains(url_needle) && pt_err.contains(tail_needle));
        assert_eq!(pt_in.last_error.as_deref(), Some(pt_err));

        // Repeated identical oversized tempfail diagnostic is deduped (no extra node version bump).
        train.record_tempfail_diagnostic(&mut pt_in, pt_v1, &oversized);
        let (_, pt_v_after_dup) = train.load_state().unwrap();
        assert_eq!(pt_v_after_dup, pt_v1);

        // 3. Failed save_state_in_place leaves caller's &mut PromoteTrainState unchanged.
        struct AlwaysFailCommitBackend {
            inner: Arc<MemoryBackend>,
        }
        impl StoreBackend for AlwaysFailCommitBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn commit(
                &self,
                _preconditions: &[Precondition],
                _ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                Err(CommitError::PreconditionFailed("forced contention".into()))
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(req)
            }
            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }
        let inner = Arc::new(MemoryBackend::new());
        let fail_store = Store::from_backend_unhooked(Arc::new(AlwaysFailCommitBackend { inner }));
        let fail_train = PromoteTrain::new(fail_store.as_hooked_backend(), owner, Arc::new(RwLock::new(cfg)));
        let mut caller_state = PromoteTrainState {
            last_error: Some(oversized),
            updated_at_ms: 3_000,
            ..Default::default()
        };
        let snapshot_before = caller_state.clone();
        assert!(fail_train.save_state_in_place(&mut caller_state, 0).is_err());
        assert_eq!(
            caller_state, snapshot_before,
            "failed save_state_in_place must keep caller state untouched"
        );
    }
}
