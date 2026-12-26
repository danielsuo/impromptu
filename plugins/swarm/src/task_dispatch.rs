//! Opt-in native Impromptu `task` watcher & dispatcher (`TaskDispatcher`):
//! watches `task` nodes (`status:todo` / `status:approved`), enforces file-scope locks
//! (`PathLocks::patterns_overlap`: exclusive serialization on shared working trees, or
//! disjoint-first scheduling with `LockMode::Shared` across isolated `dev_workspace` sandboxes)
//! and WIP caps, spawns ephemeral workers inside isolated `dev` sandboxes
//! (`SpawnWorkspace` + `IMP_TIER=dev`), trips a circuit breaker on `>=2` consecutive failures,
//! and routes `status:approved` tasks through pluggable `dev` canary verification before LKG
//! promotion (`status:done`).

use super::actor_bridge::{
    collect_active_locks, ephemeral_for_tasks, is_actor_node_wakeable, is_bound_task_retirable,
    is_ephemeral_agent, is_infra_node, is_owned_by_supervisor, is_paged_out_actor,
    is_terminal_node, is_workspace_dirty_err, is_workspace_not_found_err, live_store_parents,
    prune_agent_state_nodes, ActorBridge, EVENT_AGENT_RETIRED,
};
use crate::actors::{
    actor_delete, actor_get, actor_patch_meta, agent_list, canonical_actor_id,
    eval_actor_liveness, is_ephemeral_actor, is_retired_actor, mark_actor_offline,
    mark_actor_retired_as, strip_agent_prefix, Actor, META_MANUALLY_STOPPED, TAG_OFFLINE,
    TAG_RETIRED,
};
use crate::checkpoint::{
    checkpoint_path_for_principal, format_rehydration_brief, is_tape_path_within_principal_state,
    load_matching_checkpoint, remove_checkpoint, remove_checkpoint_for_principal,
    remove_checkpoint_if_trace, CheckpointExpectation, CheckpointLoad, PauseCheckpoint,
    MAX_CONSECUTIVE_CHECKPOINT_RESUMES,
};
use crate::dag_reconcile::{
    classify_transient_veto, container_task_ids, has_incomplete_deps, is_deferred_rollback_event,
    is_relevant_dispatch_event, run_unlock_pass, task_has_human_wait, tasks_paused_by_active_amend,
    BeginReconcileInput, DagReconcileConfig, DagReconcileState, DagReconcileSummary,
    DagReconcileReason, DagSweepSession, DispatchDeferral, FinishReconcileInput,
    ResourceAdmission, ResourceProbe, SystemResourceProbe, UnlockPassInput,
};
use crate::edges::{
    dependency_pair, EDGE_KIND_BLOCKS, EDGE_KIND_CLAIMS, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_RELATES_TO, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF,
};
use crate::fast_track::{
    calibrate_fast_track_config, commit_fast_track_state_receipt, extract_change_value_token,
    extract_pending_change_id, extract_submitted_change_id, inspect_and_evaluate,
    is_fast_track_invalidated_for, measure_review_calibration_from_store, DiffInspectRequest,
    DiffStatProvider, FastTrackReceipt, FastTrackStateReceipt, OptionalDiffProvider,
    ReviewFastTrackConfig, BODY_FAST_TRACK_APPROVAL, BODY_FAST_TRACK_INVALIDATED,
    EVENT_REVIEW_FAST_TRACK_APPROVED, EVENT_REVIEW_FAST_TRACK_INVALIDATED,
};
use crate::path_locks::{LockIndex, LockMode, STATE_LOCKS_INDEX};
use crate::process::now_epoch_ms;
use crate::review_gate::{
    EDGE_APPROVES, EDGE_ASSIGNED_TO, EDGE_REQUESTS_CHANGES, EDGE_REVIEW_BY, EDGE_WORKING_ON,
    EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED,
};
use crate::role_pool::{
    apply_external_pause_snapshot, build_pool_child_spec, discover_principal_tape,
    emit_role_slot_dispatched, finalize_receipt, finalize_role_slot_run,
    is_context_overflow_error, is_live_detached_pool_child_pid, is_live_pool_child_pid,
    is_local_tape_scheme, is_non_empty_file, is_scope_terminal_status,
    load_role_pool_control_state, next_role_trace_id, normalize_pool_role,
    parse_role_pools_from_root, parse_role_template_from_root, pool_principal_for_scope,
    push_bounded_receipt, read_latest_dispatch_ledger, resolve_resume_target, resolve_role_pools,
    role_pool_control_from_nodes, role_slot_key, terminate_pool_child_pid, PoolBinding, PoolScope,
    PoolSpawnRequest, ResolvedRolePool, RoleDispatchEntry, RoleLifecycle, RolePoolConfig,
    RoleRunReceipt, RoleSlotExit, RoleSlotState, RoleSlotTerminalEvent, RunOutcome,
    ScopeDispatchRecord, WorkspaceMode, EVENT_ROLE_ESCALATED, EVENT_ROLE_FAILED,
    STATE_ROLE_POOL_STOPPED_NODE_ID,
};
use crate::spare_quota::{
    classify_admission_class, classify_scope_node_admission, is_interactive_role_name,
    is_quota_scale_enabled_in_config_root, quota_scale_query_for_node, EffectiveQuotaCap,
    QuotaAdmissionClass, QuotaScaleQuery, QuotaScaleState,
};
use crate::spawn::{
    AgentStopArgs, ChildSpec, SpawnHandle, SpawnWorkspace, INPROC_SCHEME,
    STOP_REASON_SUPERVISOR_CONTROL,
};
use crate::tool_access_wait::{
    has_human_tool_access_resolved_in_events, task_has_pending_tool_access,
    AWAITING_TOOL_ACCESS_SUMMARY, NETWORK_ESCALATION_GUIDANCE,
};
use crate::store_util::{has_tag, sanitize_state_segment, status_of};
use crate::edges::workflow::{append_audit_post_ops, current_task_channel};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::{lock_or_recover, EventQueue};
use impromptu_core::config::try_load_config;
use impromptu_turn::{ContextToolExt, FuncToolExt, ToolCall};
use impromptu_store::{
    encode_scope_segment, format_state_node_id, next_node_id, normalize_tags, opt_trimmed_str,
    parse_actor_state_node_id, store_table, watcher::truncate_preview_chars, Caller, CommitError,
    CommitOp, Edge, Filter, Handle, Node, NodeQuery, OrderBy, Precondition, SqlVal, Store,
    StoreEvent, StoreRead, StoreReadResult, StoreRecord, StoreSubscription, TableQuery,
    MAX_SNAPSHOT_READS, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

static NEXT_BOOT_SEQ: AtomicU64 = AtomicU64::new(1);

pub const TASK_DISPATCH_NAME: &str = "task_dispatch";
pub const STATE_TASK_DISPATCH_STATE: &str = "swarm.task_dispatch.state";
pub const STATE_TASK_DISPATCH_PAUSE: &str = "swarm.task_dispatch.pause";
/// Store-scoped dispatch pause policy node (`specs/multi-user.md` §5.4), writable by Store
/// `Owner`/`Admin` without touching `"store"`-reserved `state:store:*` or `state:human:owner:*`.
pub const POLICY_TASK_DISPATCH_PAUSE: &str = "policy:swarm.task_dispatch.pause";
pub const TAG_KIND_POLICY: &str = "kind:policy";
pub const TABLE_TASK_DISPATCH_ENTRIES: &str = "task_dispatch_entries";
/// Hard UTF-8 JSON ceiling on `state:<owner>:swarm.task_dispatch.state` (compact breaker/cursor
/// summary only; per-task and per-scope records live in [`TABLE_TASK_DISPATCH_ENTRIES`]).
pub const MAX_DISPATCH_STATE_NODE_BYTES: usize = 2_048;
/// Bounded historical cap on quiescent per-task dispatch records retained per dispatcher owner;
/// active, parked, failing/retrying, resumable, and pending-CL records are never evicted.
pub const MAX_DISPATCH_TASK_RECORDS: usize = 1_024;
/// Bounded historical cap on quiescent per-scope (`thread` / `goal`) role-pool records per owner.
pub const MAX_DISPATCH_SCOPE_RECORDS: usize = 256;
const DISPATCH_LEDGER_FORMAT_V2: u32 = 2;
const DISPATCH_TABLE_PAGE_LIMIT: usize = 5_000;
const MAX_HEADER_CIRCUIT_REASON_BYTES: usize = 512;
const MAX_HEADER_CONSUMED_RESETS: usize = 8;

mod resume_policy;
mod scope_lock;

use resume_policy::{
    can_rearm_retired_claim_slot, is_readable_tape_file, is_unrecoverable_resume_error,
    last_slot_run_was_resumed, slot_has_readable_session,
};
use scope_lock::{
    is_scope_conflict_reason, normalize_scope_token, push_scope, scopes_overlap, ScopeHoldTable,
};
pub use scope_lock::{
    extract_task_file_scopes, extract_task_file_scopes_in_repo, DeferredScopeConflict,
    ScopeHoldPolicy, EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT,
};

pub const EVENT_TASK_DISPATCHED: &str = "task.dispatched";
pub const EVENT_TASK_PROMOTED: &str = "task.promoted";
pub const EVENT_TASK_CIRCUIT_OPEN: &str = "task_dispatch.circuit_open";
pub const EVENT_TASK_DISPATCH_FAILED: &str = "task_dispatch.failed";
pub const EVENT_TASK_DISPATCH_PAUSE: &str = "task_dispatch.pause";
pub const EVENT_TASK_DISPATCH_RESUME: &str = "task_dispatch.resume";

pub const TAG_TASK: &str = "task";
pub const TAG_LOCK: &str = "lock";
const TAG_STATE: &str = "state";
const STATE_QUOTA_MARK_PREFIX: &str = "quota.mark.";
const STATE_QUOTA_CLEARED_PREFIX: &str = "quota.cleared.";
pub(crate) const EVENT_QUOTA_CLEARED: &str = "quota.cleared";
pub const TAG_STATUS_TODO: &str = "status:todo";
pub const TAG_STATUS_IN_PROGRESS: &str = "status:in_progress";
pub const TAG_STATUS_IN_REVIEW: &str = "status:in_review";
pub const TAG_STATUS_APPROVED: &str = "status:approved";
pub const TAG_STATUS_BLOCKED: &str = "status:blocked";
pub const TAG_STATUS_DONE: &str = "status:done";
const TAG_STATUS_NEEDS_DECISION: &str = "status:needs_decision";
pub const TAG_PARKED: &str = "parked";
pub const TAG_CIRCUIT_OPEN: &str = "circuit-open";
pub const TAG_MANUAL: &str = "manual";
pub const TAG_NEEDS_DECISION: &str = "needs_decision";
/// Tag marking an `amend`-mode Diff Mode fix task (or held-pending task) that closes without
/// submitting a duplicate change and preserves its shared workspace (`specs/diff-mode.md` §7.5).
pub const TAG_HOLD_PENDING: &str = "hold_pending";
/// Canonical `body.diff_context.mode` value for in-place snapshot-amend fix tasks.
pub const DIFF_MODE_AMEND: &str = "amend";
const MAX_SNAPSHOT_HASH_LEN: usize = 256;
pub(crate) const MAX_TASK_DEPTH: usize = 8;
/// `body.parked_stage` marker recorded when an operator intentionally stops a task worker.
pub const PARKED_STAGE_STOPPED: &str = "stopped";
/// `body.parked_stage` marker recorded when a task is parked during canary/promotion.
pub const PARKED_STAGE_CANARY: &str = "canary";
/// Resolution marker for approved tasks explicitly verified to need no code change (0-diff).
pub const RESOLUTION_ALREADY_SHIPPED: &str = "already_shipped";
/// Resolution marker for tasks replaced by another task/change and closed as `status:done`.
pub const RESOLUTION_SUPERSEDED: &str = "superseded";
/// Resolution marker for duplicate tasks closed as `status:done` without shipping a new change.
pub const RESOLUTION_DUPLICATE: &str = "duplicate";
/// Canonical resolutions that close a task as terminal `status:done` without submit/promote.
pub const TERMINAL_DONE_RESOLUTIONS: &[&str] = &[
    RESOLUTION_ALREADY_SHIPPED,
    RESOLUTION_SUPERSEDED,
    RESOLUTION_DUPLICATE,
];
const TOOL_WORKSPACE_GC: &str = "workspace_gc";
const MAX_WORKSPACE_GC_PER_SWEEP: usize = 8;
const MAX_BG_WORKSPACE_GC_PER_SWEEP: usize = 2;
const WORKSPACE_GC_COOLDOWN_MS: i64 = 600_000;
const WORKSPACE_GC_MAX_COOLDOWN_MS: i64 = 86_400_000;
const WORKSPACE_GC_SWEEP_INTERVAL_MS: i64 = 120_000;
const WORKSPACE_GC_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_WORKSPACE_ID_LEN: usize = 64;
const MAX_WORKSPACE_COLLISION_RETRIES: u32 = 64;
const MAX_WORKER_EXIT_ERROR_CHARS: usize = 512;

pub const DEFAULT_MAX_CONCURRENT_TASKS: usize = 2;
pub const DEFAULT_MAX_CONSECUTIVE_FAILURES: u32 = 2;
pub const DEFAULT_MAX_CANARY_FAILURES: u32 = 2;
pub const DEFAULT_MAX_GLOBAL_CANARY_FAILURES: u32 = 2;
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;
pub const DEFAULT_LOCK_TTL_MS: i64 = 300_000;
pub const DEFAULT_CANARY_RETRY_BACKOFF_MS: i64 = 30_000;
pub const DEFAULT_GATE_CMD_TIMEOUT_SECS: u64 = 120;
/// Hard upper bound (seconds) for best-effort `stage_cleanup_cmd` invocations.
pub const DEFAULT_STAGE_CLEANUP_TIMEOUT_SECS: u64 = 60;
/// Minimum idle grace window and retry cooldown (ms) before re-waking an orphaned
/// `status:in_review` task's `PoolBinding::TaskReview` seat when zero review-bound pool processes
/// are live for that task.
pub const DEFAULT_ORPHAN_REVIEW_GRACE_MS: i64 = 180_000;
/// Maximum grace-window orphan `in_review` re-wakes per `(task_id, updated_at_ms, pending_cl)`
/// before parking the review slot and emitting `EVENT_ROLE_ESCALATED`.
pub const DEFAULT_MAX_ORPHAN_REVIEW_REWAKES: u32 = 2;
const STAGE_CLEANUP_TASK_ID_PLACEHOLDER: &str = "{task_id}";

fn default_max_concurrent_tasks() -> usize {
    DEFAULT_MAX_CONCURRENT_TASKS
}
fn default_max_consecutive_failures() -> u32 {
    DEFAULT_MAX_CONSECUTIVE_FAILURES
}
fn default_max_canary_failures() -> u32 {
    DEFAULT_MAX_CANARY_FAILURES
}
fn is_default_max_canary_failures(v: &u32) -> bool {
    *v == DEFAULT_MAX_CANARY_FAILURES
}
fn default_max_global_canary_failures() -> u32 {
    DEFAULT_MAX_GLOBAL_CANARY_FAILURES
}
fn default_poll_interval_secs() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}
fn default_worker_role() -> String {
    "worker".into()
}
fn default_worker_scheme() -> String {
    "inproc".into()
}
fn default_dev_workspace() -> Option<SpawnWorkspace> {
    Some(SpawnWorkspace { backend: Some("tempdir".into()), fork: true, ..Default::default() })
}
fn default_lock_ttl_ms() -> i64 {
    DEFAULT_LOCK_TTL_MS
}
fn default_canary_retry_backoff_ms() -> i64 {
    DEFAULT_CANARY_RETRY_BACKOFF_MS
}
fn default_gate_cmd_timeout_secs() -> u64 {
    DEFAULT_GATE_CMD_TIMEOUT_SECS
}
fn default_escalation_target() -> String {
    "role:lead".into()
}
fn default_true() -> bool {
    true
}
fn is_true(v: &bool) -> bool {
    *v
}

/// Host-side configuration for [`TaskDispatcher`] (opt-in; `enabled` defaults to `false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskDispatchConfig {
    pub enabled: bool,
    #[serde(default = "default_max_concurrent_tasks")]
    pub max_concurrent_tasks: usize,
    #[serde(default = "default_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
    /// Per-task retry budget for post-submit canary/promotion failures (once `submitted_cl` is
    /// recorded and `pending_cl` is cleared), tracked independently of pre-submit
    /// `consecutive_failures`. Omitted when equal to default so older `deny_unknown_fields`
    /// rollback binaries still parse persisted configs cleanly.
    #[serde(
        default = "default_max_canary_failures",
        skip_serializing_if = "is_default_max_canary_failures"
    )]
    pub max_canary_failures: u32,
    #[serde(default = "default_max_global_canary_failures")]
    pub max_global_canary_failures: u32,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_worker_model: Option<String>,
    /// Deterministic tag -> model routing table consulted after `wl:model:<id>` / `body.model`
    /// and before `[roles.<default_worker_role>].model` and `default_worker_model`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_by_tag: BTreeMap<String, String>,
    /// Resolved `[roles.<default_worker_role>].model` loaded from the root config file
    /// (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub role_worker_model: Option<String>,
    /// Inherited `[roles.<default_worker_role>].skills` for the legacy synthesized pool.
    #[serde(skip)]
    pub role_worker_skills: Vec<String>,
    /// Inherited `[roles.<default_worker_role>].stack` for the legacy synthesized pool.
    #[serde(skip)]
    pub role_worker_stack: Vec<String>,
    /// Inherited `[roles.<default_worker_role>].config` for the legacy synthesized pool.
    #[serde(skip)]
    pub role_worker_config: Option<PathBuf>,
    /// Inherited `[plugins.review_gate].default_required_approvals` used when a task omits
    /// `body.required_approvals` (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub default_required_approvals: usize,
    /// Resolved `[swarm].model` loaded from the root config file as fallback after
    /// `default_worker_model` (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub swarm_model: Option<String>,
    /// Resolved `[models].default` loaded from the root config file as fallback after
    /// `[swarm].model` (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub models_default_model: Option<String>,
    #[serde(default = "default_worker_role")]
    pub default_worker_role: String,
    #[serde(default = "default_worker_scheme")]
    pub worker_target_scheme: String,
    #[serde(default = "default_dev_workspace", skip_serializing_if = "Option::is_none")]
    pub dev_workspace: Option<SpawnWorkspace>,
    #[serde(default = "default_lock_ttl_ms")]
    pub lock_ttl_ms: i64,
    #[serde(default = "default_canary_retry_backoff_ms")]
    pub canary_retry_backoff_ms: i64,
    #[serde(default = "default_gate_cmd_timeout_secs")]
    pub gate_cmd_timeout_secs: u64,
    #[serde(default = "default_escalation_target")]
    pub escalation_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatcher_principal: Option<String>,
    /// Deprecated no-op legacy fields retained only for backwards-compatible startup
    /// config deserialization; `TaskDispatcher` never executes submit/canary/promote/rollback
    /// subprocesses — submission and canary promotion live exclusively in
    /// `plugins/flywheel/src/promote_train.rs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_verify_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_promote_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_cmd: Option<Vec<String>>,
    /// Optional best-effort command invoked when a dispatched task transitions to
    /// `status:blocked`, `status:cancelled`, or `circuit-open` without promoting (never on normal
    /// `approved`/`done`). Substitutes `{task_id}` in arguments after `argv[0]` and sets
    /// `IMP_TASK_ID=<task_id>` in the child environment. Omitted when empty so older
    /// `deny_unknown_fields` rollback binaries keep parsing configs that do not set it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage_cleanup_cmd: Vec<String>,
    #[serde(default = "default_true")]
    pub require_review_approval: bool,
    /// When `true` (default), `TaskDispatcher` auto-completes `status:approved` tasks directly to
    /// `status:done` (re-verifying any `body.fast_track_approval` snapshot first). Set to `false`
    /// when an external promoter (`flywheel::promote_train`) owns submission, canary verification,
    /// and completion of `approved` tasks.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_promote_approved: bool,
    /// Controls how long unparked tasks hold explicit `file_scopes` against concurrent dispatch in
    /// isolated-workspace mode (default: `in_review`, releasing on `approved`, terminal, or
    /// `parked`). Omitted when equal to default so older `deny_unknown_fields` rollback binaries
    /// keep parsing persisted configs cleanly.
    #[serde(default, skip_serializing_if = "ScopeHoldPolicy::is_default")]
    pub scope_hold_policy: ScopeHoldPolicy,
    /// When `true`, automatically resets a non-external-pause `circuit_open` breaker and unparks
    /// canary-blocked tasks whenever the supervisor binary or `promotion_rev` upgrades.
    #[serde(default)]
    pub auto_clear_circuit_on_upgrade: bool,
    /// Optional explicit promotion/build revision tag used with `auto_clear_circuit_on_upgrade`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_rev: Option<String>,
    /// Automatic boot, recovery, and periodic DAG unlock reconciler settings. Omitted when
    /// default so older `deny_unknown_fields` rollback binaries keep parsing configs cleanly.
    #[serde(default, skip_serializing_if = "DagReconcileConfig::is_default")]
    pub dag_reconcile: DagReconcileConfig,
    /// Generic role pools loaded from `[swarm.pools.<role>]` (never serialized into
    /// `[swarm.task_dispatch]` so older `deny_unknown_fields` rollback binaries keep parsing).
    #[serde(skip)]
    pub pools: BTreeMap<String, RolePoolConfig>,
    /// Diff-verified small-UI/doc review fast-track policy loaded from `[swarm.review_fast_track]`
    /// (never serialized into `[swarm.task_dispatch]` so older `deny_unknown_fields` rollback
    /// binaries keep parsing).
    #[serde(skip)]
    pub review_fast_track: ReviewFastTrackConfig,
    /// Derived from `[plugins.spare_quota]` / `[plugins.spare_quota.scale_down]` (never serialized
    /// into `[swarm.task_dispatch]` so older `deny_unknown_fields` rollback binaries keep parsing).
    #[serde(skip)]
    pub quota_scale_disabled: bool,
    /// Store-scope plugin names disabled in config whose quota-scale overlays are ignored.
    #[serde(skip)]
    pub disabled_quota_overlays: BTreeSet<String>,
    /// Optional explicit task dispatch selector loaded from `[swarm.dispatch]` (never serialized
    /// into `[swarm.task_dispatch]` so older `deny_unknown_fields` rollback binaries keep parsing).
    #[serde(skip)]
    pub dispatch: SwarmDispatchSelector,
}

/// Tag predicate under `[swarm.dispatch.tags]` (`all`, `any`, `none`, `prefix`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SwarmDispatchTagSelector {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub all: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub none: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix: Vec<String>,
}

impl SwarmDispatchTagSelector {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
            && self.any.is_empty()
            && self.none.is_empty()
            && self.prefix.is_empty()
    }

    pub fn matches(&self, tags: &[String]) -> bool {
        if !self.all.is_empty() && !self.all.iter().all(|w| has_tag(tags, w.trim())) {
            return false;
        }
        if !self.any.is_empty() && !self.any.iter().any(|w| has_tag(tags, w.trim())) {
            return false;
        }
        if self.none.iter().any(|w| has_tag(tags, w.trim())) {
            return false;
        }
        if !self.prefix.is_empty()
            && !self.prefix.iter().any(|p| {
                let low = p.trim().to_ascii_lowercase();
                !low.is_empty() && tags.iter().any(|t| t.to_ascii_lowercase().starts_with(&low))
            })
        {
            return false;
        }
        true
    }
}

fn validate_typed_dispatch_tag(
    field: &str,
    raw: &str,
    allow_empty_value: bool,
) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("swarm.dispatch.tags entries must not be blank".into());
    }
    let valid = !trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        && !trimmed.contains(":::")
        && !trimmed.contains("://")
        && trimmed.split_once(':').is_some_and(|(ns, val)| {
            !ns.is_empty()
                && ns
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && !val.starts_with(':')
                && (allow_empty_value || (!val.is_empty() && !val.ends_with(':')))
        });
    if !valid {
        let prefix_hint =
            if allow_empty_value { ", or a 'namespace:' prefix such as 'scope:'" } else { "" };
        return Err(format!(
            "swarm.dispatch.tags.{field} entry '{trimmed}' must be an explicit typed \
             namespace:value tag (e.g. 'exec:swarm', 'channel:main', or 'scope:*'{prefix_hint}); \
             bare freeform tags are reserved for search and filtering"
        ));
    }
    Ok(())
}

/// Optional explicit selector under `[swarm.dispatch]` controlling which leaf tasks
/// [`TaskDispatcher`] claims and reviews.
///
/// When unset/empty, all ready leaf tasks without structural or explicit lifecycle holds
/// (containers, PM-owned tasks, `status:needs_decision`, `manual`, `parked`, `circuit-open`,
/// `superseded`) are eligible; freeform tags stay inert for search and filtering. Tag entries
/// under `[swarm.dispatch.tags]` must use explicit typed `namespace:value` selectors (or
/// `namespace:` prefixes in `prefix`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SwarmDispatchSelector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    #[serde(default)]
    pub tags: SwarmDispatchTagSelector,
}

impl SwarmDispatchSelector {
    pub fn from_config_root(root: &Value, cp: &Path) -> Result<Self, String> {
        let Some(swarm) = root.get("swarm") else {
            return Ok(Self::default());
        };
        let swarm_obj = swarm
            .as_object()
            .ok_or_else(|| format!("invalid [swarm] in {}: expected table", cp.display()))?;
        let Some(val) = swarm_obj.get("dispatch") else {
            return Ok(Self::default());
        };
        let parsed: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid [swarm.dispatch] in {}: {e}", cp.display()))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(ref c) = self.channel {
            if c.trim().is_empty() {
                return Err("swarm.dispatch.channel must not be blank".into());
            }
        }
        for c in &self.channels {
            if c.trim().is_empty() {
                return Err("swarm.dispatch.channels entries must not be blank".into());
            }
        }
        for (field, list) in [
            ("all", &self.tags.all),
            ("any", &self.tags.any),
            ("none", &self.tags.none),
        ] {
            for item in list {
                validate_typed_dispatch_tag(field, item, false)?;
            }
        }
        for item in &self.tags.prefix {
            validate_typed_dispatch_tag("prefix", item, true)?;
        }
        Ok(())
    }

    fn allowed_channels(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(ref c) = self.channel {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_ascii_lowercase());
            }
        }
        for c in &self.channels {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                let low = trimmed.to_ascii_lowercase();
                if !out.contains(&low) {
                    out.push(low);
                }
            }
        }
        out
    }

    pub fn matches_node(&self, node: &Node) -> bool {
        let allowed_channels = self.allowed_channels();
        if !allowed_channels.is_empty() {
            let mut node_channels: Vec<String> = Vec::new();
            if let Some(ch) = node.body.get("channel").and_then(Value::as_str) {
                let trimmed = ch.trim().to_ascii_lowercase();
                if !trimmed.is_empty() {
                    node_channels.push(trimmed);
                }
            }
            for tag in &node.tags {
                if let Some(rest) = tag.strip_prefix("channel:") {
                    let trimmed = rest.trim().to_ascii_lowercase();
                    if !trimmed.is_empty() && !node_channels.contains(&trimmed) {
                        node_channels.push(trimmed);
                    }
                }
            }
            if !node_channels.iter().any(|c| allowed_channels.contains(c)) {
                return false;
            }
        }
        self.tags.matches(&node.tags)
    }
}

impl Default for TaskDispatchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent_tasks: DEFAULT_MAX_CONCURRENT_TASKS,
            max_consecutive_failures: DEFAULT_MAX_CONSECUTIVE_FAILURES,
            max_canary_failures: DEFAULT_MAX_CANARY_FAILURES,
            max_global_canary_failures: DEFAULT_MAX_GLOBAL_CANARY_FAILURES,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            default_worker_model: None,
            model_by_tag: BTreeMap::new(),
            role_worker_model: None,
            role_worker_skills: Vec::new(),
            role_worker_stack: Vec::new(),
            role_worker_config: None,
            default_required_approvals: crate::review_gate::DEFAULT_REQUIRED_APPROVALS,
            swarm_model: None,
            models_default_model: None,
            default_worker_role: default_worker_role(),
            worker_target_scheme: default_worker_scheme(),
            dev_workspace: default_dev_workspace(),
            lock_ttl_ms: DEFAULT_LOCK_TTL_MS,
            canary_retry_backoff_ms: DEFAULT_CANARY_RETRY_BACKOFF_MS,
            gate_cmd_timeout_secs: DEFAULT_GATE_CMD_TIMEOUT_SECS,
            escalation_target: default_escalation_target(),
            dispatcher_principal: None,
            submit_cmd: None,
            canary_verify_cmd: None,
            lkg_promote_cmd: None,
            rollback_cmd: None,
            stage_cleanup_cmd: Vec::new(),
            require_review_approval: true,
            auto_promote_approved: true,
            scope_hold_policy: ScopeHoldPolicy::default(),
            auto_clear_circuit_on_upgrade: false,
            promotion_rev: None,
            dag_reconcile: DagReconcileConfig::default(),
            pools: BTreeMap::new(),
            review_fast_track: ReviewFastTrackConfig::default(),
            quota_scale_disabled: false,
            disabled_quota_overlays: BTreeSet::new(),
            dispatch: SwarmDispatchSelector::default(),
        }
    }
}

impl TaskDispatchConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_concurrent_tasks == 0 {
            return Err("task_dispatch.max_concurrent_tasks must be >= 1".into());
        }
        if self.max_consecutive_failures == 0 {
            return Err("task_dispatch.max_consecutive_failures must be >= 1".into());
        }
        if self.max_canary_failures == 0 {
            return Err("task_dispatch.max_canary_failures must be >= 1".into());
        }
        if self.max_global_canary_failures == 0 {
            return Err("task_dispatch.max_global_canary_failures must be >= 1".into());
        }
        if self.gate_cmd_timeout_secs == 0 {
            return Err("task_dispatch.gate_cmd_timeout_secs must be >= 1".into());
        }
        self.dag_reconcile.validate()?;
        if self.worker_target_scheme.trim().is_empty() {
            return Err("task_dispatch.worker_target_scheme must be non-empty".into());
        }
        if self.submit_cmd.as_ref().is_some_and(Vec::is_empty) {
            return Err("task_dispatch.submit_cmd must be non-empty when set".into());
        }
        if let Some(prog) = self.stage_cleanup_cmd.first() {
            if prog.trim().is_empty() {
                return Err(
                    "task_dispatch.stage_cleanup_cmd[0] must be a non-empty executable".into(),
                );
            }
            if self.stage_cleanup_cmd.iter().any(|a| a.contains('\0')) {
                return Err("task_dispatch.stage_cleanup_cmd must not contain NUL bytes".into());
            }
        }
        let mut seen_tags = HashSet::new();
        for (raw_tag, raw_model) in &self.model_by_tag {
            let tag = raw_tag.trim().to_ascii_lowercase();
            if tag.is_empty() {
                return Err("task_dispatch.model_by_tag keys must be non-empty".into());
            }
            if raw_model.trim().is_empty() {
                return Err(format!(
                    "task_dispatch.model_by_tag['{raw_tag}'] must be a non-empty model id"
                ));
            }
            if !seen_tags.insert(tag.clone()) {
                return Err(format!(
                    "task_dispatch.model_by_tag contains duplicate tag '{tag}' (case-insensitive)"
                ));
            }
        }
        let mut seen_roles = HashSet::new();
        for (raw_role, pool) in &self.pools {
            let norm = normalize_pool_role(raw_role)?;
            if !seen_roles.insert(norm.clone()) {
                return Err(format!(
                    "swarm.pools contains duplicate role '{norm}' (case-insensitive)"
                ));
            }
            pool.validate(&norm)?;
        }
        self.review_fast_track.validate()?;
        self.dispatch.validate()?;
        if self.enabled {
            for pool in self.resolved_pools().values() {
                if pool.lifecycle.is_ephemeral()
                    && pool.binding == PoolBinding::TaskClaim
                    && pool.target_scheme.eq_ignore_ascii_case(INPROC_SCHEME)
                    && !pool.is_isolated()
                {
                    return Err(
                        "task_dispatch.dev_workspace must be configured for isolated dev sandbox execution when worker_target_scheme == 'inproc'"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }

    /// Resolves all configured `[swarm.pools.<role>]` entries (synthesizing the legacy
    /// `default_worker_role` `TaskClaim` pool when omitted) in deterministic `BTreeMap` order.
    pub fn resolved_pools(&self) -> BTreeMap<String, ResolvedRolePool> {
        resolve_role_pools(self)
    }

    /// Returns `true` when `enabled` and at least one ephemeral `binding = "task_review"` pool is
    /// configured.
    pub fn has_ephemeral_review_pool(&self) -> bool {
        self.enabled
            && self
                .resolved_pools()
                .values()
                .any(|p| p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskReview)
    }

    /// Loads `config_path` (if present) and reports whether an ephemeral `task_review` pool is
    /// enabled, failing closed on malformed `[swarm.task_dispatch]` or `[swarm.pools]`.
    pub fn has_ephemeral_review_pool_in_config_path(
        config_path: Option<&Path>,
    ) -> Result<bool, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(false);
        };
        let cfg = Self::load_existing_config_path(cp)?;
        Ok(cfg.has_ephemeral_review_pool())
    }

    /// Resolves the canonical supervisor/dispatcher principal authorized to commit
    /// `ProtectedWrites`-guarded [`FastTrackStateReceipt`] nodes (`[swarm.task_dispatch]`
    /// `dispatcher_principal` -> `[plugins.spawn].self_principal` -> `"agent:lead"`).
    pub fn dispatcher_principal_in_config_path(
        config_path: Option<&Path>,
    ) -> Result<String, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok("agent:lead".to_string());
        };
        let root: Value = try_load_config(cp)?;
        let cfg = Self::from_config_root(&root, cp)?;
        if let Some(p) = opt_trimmed_str(cfg.dispatcher_principal.as_deref()) {
            return Ok(norm_actor_id(p));
        }
        if let Some(sp) = root
            .get("plugins")
            .and_then(|p| p.get("spawn"))
            .and_then(|s| s.get("self_principal"))
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed_str(Some(s)))
        {
            return Ok(norm_actor_id(sp));
        }
        Ok("agent:lead".to_string())
    }

    /// Loads `[swarm.task_dispatch]`, `[swarm.pools.<role>]`, and `[roles.<role>]` defaults from
    /// `config_path`, failing loudly on unknown fields or invalid values.
    pub fn from_config_path(config_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        Self::load_existing_config_path(cp)
    }

    /// Strictly loads and validates `[swarm.task_dispatch]`, `[swarm.pools.<role>]`, and model
    /// fallbacks from an expected-existing `config_path`, returning `Err` if the file disappears
    /// mid-read instead of silently falling back to `Self::default()`.
    fn load_existing_config_path(cp: &Path) -> Result<Self, String> {
        let root: Value = try_load_config(cp)?;
        Self::from_config_root(&root, cp)
    }

    pub(crate) fn from_config_root(root: &Value, cp: &Path) -> Result<Self, String> {
        let td_opt = match root.get("swarm") {
            None => None,
            Some(swarm) => {
                let swarm_obj = swarm.as_object().ok_or_else(|| {
                    format!("invalid [swarm] in {}: expected table", cp.display())
                })?;
                swarm_obj.get("task_dispatch")
            }
        };
        let mut parsed = match td_opt {
            Some(td) => serde_json::from_value::<Self>(td.clone())
                .map_err(|e| format!("invalid [swarm.task_dispatch] in {}: {e}", cp.display()))?,
            None => Self::default(),
        };
        let (role_m, swarm_m) = crate::agent_types::resolve_agent_and_swarm_models(
            root,
            cp,
            Some(&parsed.default_worker_role),
        )?;
        parsed.role_worker_model = role_m;
        let worker_tmpl = parse_role_template_from_root(root, cp, &parsed.default_worker_role)?;
        parsed.role_worker_skills = worker_tmpl.skills;
        parsed.role_worker_stack = worker_tmpl.stack;
        parsed.role_worker_config = worker_tmpl.config;
        parsed.default_required_approvals =
            resolve_default_required_approvals_from_root(root, cp)?;
        parsed.swarm_model = swarm_m;
        parsed.models_default_model = resolve_models_default_from_root(root, cp)?;
        parsed.pools = parse_role_pools_from_root(root, cp)?;
        parsed.review_fast_track = ReviewFastTrackConfig::from_config_root(root, cp)?;
        parsed.quota_scale_disabled = !is_quota_scale_enabled_in_config_root(root, cp)?;
        parsed.disabled_quota_overlays =
            impromptu_core::plugin::collect_disabled_group_names(root.as_object(), "store");
        parsed.dispatch = SwarmDispatchSelector::from_config_root(root, cp)?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Reads `[swarm.task_dispatch]` from `config_path` and returns whether automated ephemeral
    /// task dispatch is active, failing closed on invalid TOML or malformed `[swarm.task_dispatch]`
    /// fields while defaulting to `false` (standing mode) when the path or section is absent.
    pub fn is_enabled_in_config_path(config_path: Option<&Path>) -> Result<bool, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(false);
        };
        let root: Value = try_load_config(cp)?;
        let Some(swarm) = root.get("swarm") else {
            return Ok(false);
        };
        let swarm_obj = swarm
            .as_object()
            .ok_or_else(|| format!("invalid [swarm] in {}: expected table", cp.display()))?;
        let Some(td) = swarm_obj.get("task_dispatch") else {
            return Ok(false);
        };
        let mut parsed: Self = serde_json::from_value(td.clone())
            .map_err(|e| format!("invalid [swarm.task_dispatch] in {}: {e}", cp.display()))?;
        parsed.pools = parse_role_pools_from_root(&root, cp)?;
        parsed.validate()?;
        Ok(parsed.enabled)
    }
}

/// Single `plugins/swarm` reader for the optional `[models]` config table, shared by
/// `resolve_models_default_from_root` and `spare_quota::parse_virtual_model_aliases_from_root`
/// until a host-injected or `models`-published contract replaces this G6 seam.
pub(crate) fn models_config_table<'a>(
    root: &'a Value,
    cp: &Path,
) -> Result<Option<&'a serde_json::Map<String, Value>>, String> {
    let Some(models) = root.get("models") else {
        return Ok(None);
    };
    models
        .as_object()
        .map(Some)
        .ok_or_else(|| format!("invalid [models] in {}: expected table", cp.display()))
}

fn resolve_models_default_from_root(root: &Value, cp: &Path) -> Result<Option<String>, String> {
    let Some(models_obj) = models_config_table(root, cp)? else {
        return Ok(None);
    };
    let Some(default_val) = models_obj.get("default") else {
        return Ok(None);
    };
    let raw = default_val
        .as_str()
        .ok_or_else(|| format!("invalid [models].default in {}: expected string", cp.display()))?;
    Ok(opt_trimmed_str(Some(raw)).map(str::to_string))
}

fn resolve_default_required_approvals_from_root(root: &Value, cp: &Path) -> Result<usize, String> {
    let default_req = crate::review_gate::DEFAULT_REQUIRED_APPROVALS;
    let Some(rg) = root.get("plugins").and_then(|p| p.get("review_gate")) else {
        return Ok(default_req);
    };
    if rg.is_null() {
        return Ok(default_req);
    }
    if let Some(enabled) = rg.as_bool() {
        return Ok(if enabled { default_req } else { 0 });
    }
    let rg_obj = rg.as_object().ok_or_else(|| {
        format!("invalid [plugins.review_gate] in {}: expected table or boolean", cp.display())
    })?;
    if rg_obj.get("enabled").and_then(Value::as_bool) == Some(false) {
        return Ok(0);
    }
    let Some(val) = rg_obj.get("default_required_approvals").filter(|v| !v.is_null()) else {
        return Ok(default_req);
    };
    val.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| {
        format!(
            "invalid [plugins.review_gate].default_required_approvals in {}: expected non-negative integer",
            cp.display()
        )
    })
}

fn parse_positive_cl_str(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let digits = if trimmed.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("cl/")) {
        &trimmed[3..]
    } else {
        trimmed
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&n| n > 0)
}

/// Reads canonical `body.pending_change` before legacy `body.pending_cl`, skipping null/blank
/// values via [`extract_pending_change_id`] (`specs/diff-mode.md` §3).
pub fn task_pending_cl(body: &Value) -> Option<String> {
    extract_pending_change_id(body)
}

fn task_submitted_cl(body: &Value) -> Option<u64> {
    extract_submitted_change_id(body).and_then(|s| parse_positive_cl_str(&s))
}

fn task_has_submitted_change(body: &Value) -> bool {
    extract_submitted_change_id(body).is_some()
}

fn set_canonical_pending_change(obj: &mut serde_json::Map<String, Value>, cl: &str) {
    obj.remove("pending_cl");
    let matches_existing = obj
        .get("pending_change")
        .and_then(extract_change_value_token)
        .is_some_and(|cur| cur == cl);
    if !matches_existing {
        obj.insert("pending_change".into(), json!(cl));
    }
}

/// Returns `true` when a task carries the `hold_pending` tag or `body.hold_pending == true`.
pub fn task_has_hold_pending(tags: &[String], body: &Value) -> bool {
    has_tag(tags, TAG_HOLD_PENDING)
        || body.get(TAG_HOLD_PENDING).and_then(Value::as_bool) == Some(true)
}

/// Returns `true` when `body.diff_context.mode == "amend"`.
pub fn task_is_diff_amend_mode(body: &Value) -> bool {
    body.pointer("/diff_context/mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case(DIFF_MODE_AMEND))
}

/// Returns `true` when a task carries both `hold_pending` and `body.diff_context.mode == "amend"`.
pub fn task_is_diff_amend_fix(tags: &[String], body: &Value) -> bool {
    task_has_hold_pending(tags, body) && task_is_diff_amend_mode(body)
}

fn diff_context_str<'a>(body: &'a Value, ptr: &str) -> Option<&'a str> {
    opt_trimmed_str(body.pointer(ptr).and_then(Value::as_str))
}

fn validate_snapshot_hash_token<'a>(field: &str, raw: Option<&'a str>) -> Result<&'a str, String> {
    let Some(hash) = raw else {
        return Err(format!("missing {field}"));
    };
    if hash.len() > MAX_SNAPSHOT_HASH_LEN
        || hash.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid {field}: must be 1..={MAX_SNAPSHOT_HASH_LEN} non-whitespace bytes"));
    }
    Ok(hash)
}

/// Returns `true` when mutating an existing task toggles `hold_pending` +
/// `body.diff_context.mode == "amend"` or rewrites `diff_context.{base_snapshot_hash,change_ref}`
/// on an `amend` fix task.
pub fn is_diff_amend_exemption_change(
    prev_tags: &[String],
    prev_body: &Value,
    next_tags: &[String],
    next_body: &Value,
) -> bool {
    let prev_amend = task_is_diff_amend_fix(prev_tags, prev_body);
    let next_amend = task_is_diff_amend_fix(next_tags, next_body);
    if prev_amend != next_amend {
        return true;
    }
    next_amend
        && (diff_context_str(prev_body, "/diff_context/base_snapshot_hash")
            != diff_context_str(next_body, "/diff_context/base_snapshot_hash")
            || diff_context_str(prev_body, "/diff_context/change_ref")
                != diff_context_str(next_body, "/diff_context/change_ref"))
}

/// Validates the OSS-pure `amend` fix-task closeout contract (`specs/diff-mode.md` §7.5):
/// `body.diff_context.mode == "amend"`, `hold_pending`, no duplicate `pending_change`/`pending_cl`,
/// and a non-empty `body.diff_result.result_snapshot_hash` distinct from
/// `body.diff_context.base_snapshot_hash`.
pub fn validate_diff_amend_closeout(tags: &[String], body: &Value) -> Result<(), String> {
    if !task_is_diff_amend_mode(body) {
        return Err("requires body.diff_context.mode == \"amend\"".into());
    }
    if !has_tag(tags, TAG_HOLD_PENDING) {
        return Err(format!("amend fix task requires the '{TAG_HOLD_PENDING}' tag"));
    }
    if let Some(pending) = task_pending_cl(body)
        .or_else(|| body.get("pending_cl").and_then(extract_change_value_token))
    {
        return Err(format!(
            "amend fix task must not carry a duplicate pending_change/pending_cl ('{pending}')"
        ));
    }
    let base_hash = validate_snapshot_hash_token(
        "body.diff_context.base_snapshot_hash",
        diff_context_str(body, "/diff_context/base_snapshot_hash"),
    )?;
    if let Some(res_base_val) =
        body.pointer("/diff_result/base_snapshot_hash").filter(|v| !v.is_null())
    {
        let res_base = validate_snapshot_hash_token(
            "body.diff_result.base_snapshot_hash",
            opt_trimmed_str(res_base_val.as_str()),
        )?;
        if res_base != base_hash {
            return Err(format!(
                "body.diff_result.base_snapshot_hash ('{res_base}') does not match body.diff_context.base_snapshot_hash ('{base_hash}')"
            ));
        }
    }
    let result_hash = validate_snapshot_hash_token(
        "body.diff_result.result_snapshot_hash",
        diff_context_str(body, "/diff_result/result_snapshot_hash"),
    )?;
    if result_hash == base_hash {
        return Err(format!(
            "body.diff_result.result_snapshot_hash must differ from body.diff_context.base_snapshot_hash ('{base_hash}')"
        ));
    }
    if body.pointer("/diff_result/verified").and_then(Value::as_bool) == Some(false) {
        return Err("body.diff_result.verified is explicitly false".into());
    }
    Ok(())
}

pub(crate) fn task_amend_reviewed_task_id(body: &Value) -> Option<&str> {
    let raw = diff_context_str(body, "/diff_context/reviewed_task_id")?;
    let id = raw.strip_prefix("node:").unwrap_or(raw).trim();
    (!id.is_empty()).then_some(id)
}

fn verify_amend_hold_pending_authorized(
    store: &Store,
    node: &Node,
    ledger: &DispatchLedger,
) -> Result<(), String> {
    if !has_tag(&node.tags, TAG_HOLD_PENDING) {
        return Err(format!("amend fix task requires the '{TAG_HOLD_PENDING}' tag"));
    }
    let entries = impromptu_store::tags::node_tag_entries(
        store,
        Some(&node.id),
        Some(TAG_HOLD_PENDING),
        None,
    )
    .map_err(|e| format!("failed reading '{TAG_HOLD_PENDING}' tag provenance: {e}"))?;
    let Some(entry) = entries.into_iter().find(|e| e.tag.eq_ignore_ascii_case(TAG_HOLD_PENDING))
    else {
        return Ok(());
    };
    let src = entry.source.trim();
    if src.is_empty()
        || impromptu_store::is_human_principal(src)
        || impromptu_store::is_store_principal(src)
    {
        return Ok(());
    }
    let canon = canonical_actor_id(src).unwrap_or_else(|_| src.to_string());
    let bare = strip_agent_prefix(&canon);
    let is_dispatched = opt_trimmed_str(node.body.get("dispatched_worker").and_then(Value::as_str))
        .is_some_and(|w| strip_agent_prefix(w) == bare)
        || node
            .body
            .get("dispatched_workers")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|w| strip_agent_prefix(w.trim()) == bare)
            })
        || ledger
            .tasks
            .get(&node.id)
            .and_then(|r| r.last_worker.as_deref())
            .is_some_and(|w| strip_agent_prefix(w.trim()) == bare);
    if !is_dispatched {
        let owner = node.owner.trim();
        if !owner.is_empty()
            && canonical_actor_id(owner).unwrap_or_else(|_| owner.to_string()) == canon
        {
            return Ok(());
        }
        if let Some(actor_node) = store.node_get(&canon).ok().flatten() {
            if crate::review_gate::is_terminal_closeout_coordinator(&actor_node)
                || (!actor_node.deleted
                    && has_tag(&actor_node.tags, "role:lead")
                    && !has_tag(&actor_node.tags, "role:worker"))
            {
                return Ok(());
            }
        }
    }
    Err(format!(
        "'{TAG_HOLD_PENDING}' on amend fix task was self-added by unauthorized caller '{src}'"
    ))
}

pub(crate) fn canonical_terminal_done_resolution(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    TERMINAL_DONE_RESOLUTIONS
        .iter()
        .copied()
        .find(|cand| cand.eq_ignore_ascii_case(trimmed))
}

pub(crate) fn task_terminal_done_resolution(body: &Value) -> Option<&'static str> {
    body.get("resolution")
        .and_then(Value::as_str)
        .and_then(canonical_terminal_done_resolution)
}

pub(crate) fn task_is_terminal_done_resolved(body: &Value) -> bool {
    task_terminal_done_resolution(body).is_some()
}

pub(crate) fn task_superseded_by(body: &Value) -> Option<&str> {
    let raw = opt_trimmed_str(body.get("superseded_by").and_then(Value::as_str))?;
    let id = raw.strip_prefix("node:").unwrap_or(raw).trim();
    (!id.is_empty()).then_some(id)
}

fn task_has_already_shipped_pending_conflict(node: &Node, resolution: &str) -> bool {
    let is_replaced =
        has_tag(&node.tags, crate::dedup::TAG_SUPERSEDED) || task_superseded_by(&node.body).is_some();
    resolution == RESOLUTION_ALREADY_SHIPPED
        && !is_replaced
        && task_pending_cl(&node.body).is_some()
}

/// Returns the subset of `candidates` currently present on `node_id` whose `node_tag_index`
/// source prevents `caller` from removing them under `ProtectedWrites`.
pub(crate) fn pinned_tags_for_caller(
    store: &Store,
    node_id: &str,
    caller: &str,
    tags: &[String],
    candidates: &[&str],
) -> BTreeSet<String> {
    let mut pinned = BTreeSet::new();
    if impromptu_store::is_human_principal(caller) || !candidates.iter().any(|c| has_tag(tags, c)) {
        return pinned;
    }
    let is_store = impromptu_store::is_store_principal(caller);
    if let Ok(entries) = impromptu_store::tags::node_tag_entries(store, Some(node_id), None, None) {
        for entry in entries {
            if !(impromptu_store::is_human_principal(&entry.source)
                || (!is_store && impromptu_store::is_store_principal(&entry.source)))
            {
                continue;
            }
            if let Some(&cand) = candidates.iter().find(|c| entry.tag.eq_ignore_ascii_case(c)) {
                pinned.insert(cand.to_string());
            }
        }
    }
    pinned
}

fn task_needs_redispatch(body: &Value) -> bool {
    body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
        && body.get("needs_redispatch").and_then(Value::as_bool) == Some(true)
        && opt_trimmed_str(body.get("dispatched_worker").and_then(Value::as_str)).is_none()
}

fn is_clean_shutdown_signal_exit(exit: &crate::spawn::RecordedExit) -> bool {
    !exit.clean
        && !exit.stopped_by_parent
        && (matches!(exit.exit_code, Some(129 | 130 | 143))
            || (exit.exit_code.is_none()
                && matches!(exit.summary.as_str(), "signal=1" | "signal=2" | "signal=15")))
}

fn prev_slot_run_interrupted(runs: &[RoleRunReceipt], slot: &RoleSlotState) -> bool {
    let seat = slot.seat.max(1);
    runs.iter()
        .rev()
        .find(|r| r.role == slot.role && r.seat.max(1) == seat && r.outcome != RunOutcome::Running)
        .is_some_and(|r| r.outcome == RunOutcome::Interrupted)
}

fn stage_cleanup_timeout(cfg: &TaskDispatchConfig) -> Duration {
    Duration::from_secs(cfg.gate_cmd_timeout_secs.clamp(1, DEFAULT_STAGE_CLEANUP_TIMEOUT_SECS))
}

fn expand_stage_cleanup_args<'a>(
    argv: &'a [String],
    task_id: &str,
) -> Result<(&'a str, Vec<String>), String> {
    let Some((prog, args)) = argv.split_first() else {
        return Err("stage_cleanup_cmd is empty".into());
    };
    if prog.trim().is_empty() {
        return Err("stage_cleanup_cmd[0] is empty".into());
    }
    if task_id.is_empty()
        || task_id.trim() != task_id
        || task_id.contains('\0')
        || task_id.starts_with('-')
    {
        return Err(format!("unsafe task_id '{task_id}'"));
    }
    let expanded =
        args.iter().map(|a| a.replace(STAGE_CLEANUP_TASK_ID_PLACEHOLDER, task_id)).collect();
    Ok((prog.as_str(), expanded))
}

async fn run_stage_cleanup_cmd(argv: &[String], task_id: &str, timeout: Duration) {
    let (prog, expanded) = match expand_stage_cleanup_args(argv, task_id) {
        Ok(parts) => parts,
        Err(err) => {
            eprintln!("[task_dispatch] stage_cleanup_cmd skipped for '{task_id}': {err}");
            return;
        }
    };
    let mut cmd = std::process::Command::new(prog);
    cmd.args(&expanded);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.env("IMP_TASK_ID", task_id);
    match run_command_pgid(cmd, None, timeout, None).await {
        Ok(CommandRunOutcome::Exited { code: 0, .. }) => {
            eprintln!("[task_dispatch] stage_cleanup_cmd completed for '{task_id}'");
        }
        Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => {
            let err = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if err.is_empty() {
                String::from_utf8_lossy(&stdout).trim().to_string()
            } else {
                err
            };
            eprintln!(
                "[task_dispatch] stage_cleanup_cmd exited {code} for '{task_id}' (ignored): {detail}"
            );
        }
        Ok(CommandRunOutcome::TimedOut) => {
            eprintln!(
                "[task_dispatch] stage_cleanup_cmd timed out after {}s for '{task_id}' (ignored)",
                timeout.as_secs()
            );
        }
        Ok(CommandRunOutcome::Cancelled) => {
            eprintln!("[task_dispatch] stage_cleanup_cmd cancelled for '{task_id}' (ignored)");
        }
        Err(err) => {
            eprintln!(
                "[task_dispatch] stage_cleanup_cmd failed to run '{prog}' for '{task_id}' (ignored): {err}"
            );
        }
    }
}

/// Persistent per-task failure/circuit-breaker bookkeeping stored at `STATE_TASK_DISPATCH_STATE`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDispatchRecord {
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Consecutive post-submit canary/promotion failures for the current verified `submitted_cl`
    /// (decoupled from pre-submit worker/submit `consecutive_failures`).
    #[serde(default)]
    pub canary_failures: u32,
    #[serde(default)]
    pub dispatch_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dispatched_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_workspace_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gc_cleaned_workspaces: BTreeSet<String>,
    /// Workspace IDs where `workspace_gc(force=false)` reported dirty/uncommitted state;
    /// quarantined across ticks and restarts until reused via `record_workspace`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gc_dirty_workspaces: BTreeSet<String>,
    /// Pre-existing workspace IDs that collided during dispatch and were NOT created for this task;
    /// skipped on subsequent dispatches and excluded from `gc_stale_workspaces`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub collided_workspace_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_cl: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_cl: Option<u64>,
    #[serde(default)]
    pub parked: bool,
    /// Highest `body.circuit_reset_at_ms` already consumed or observed for this task so an
    /// explicit retry unparks the ledger once and never clears a subsequent failure or trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_circuit_reset_ms: Option<i64>,
    /// Highest `body.unpark_epoch` preserved across `v1 -> v2` ledger persistence and compact `v2`
    /// header stubs for flywheel control readers.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub last_unpark_epoch: u64,
    /// True once `stage_cleanup_cmd` has been triggered for the current abandoned
    /// (`blocked`/`cancelled`/`circuit-open`) transition; cleared when the task returns to an
    /// active/queued state so a subsequent abandonment triggers cleanup again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stage_cleaned: bool,
    /// Per-`(role, seat)` lifecycle, tape-resume, and retry state (keyed by [`role_slot_key`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_slots: BTreeMap<String, RoleSlotState>,
    /// Bounded history of compact run receipts (`session_id`, `trace_id`, `round`, `outcome`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RoleRunReceipt>,
}

impl TaskDispatchRecord {
    fn has_park_or_failure_state(&self) -> bool {
        self.parked
            || self.consecutive_failures > 0
            || self.canary_failures > 0
            || self.next_retry_at_ms.is_some()
            || self.role_slots.values().any(|s| {
                s.parked
                    || s.consecutive_failures > 0
                    || s.consecutive_checkpoint_resumes > 0
                    || s.next_retry_at_ms.is_some()
            })
    }

    /// Clears stale per-task and per-slot park/circuit/failure state once a task is terminal,
    /// preserving historical attempt, worker, timestamp, workspace, change, and run-receipt fields.
    fn clear_terminal_park_state(&mut self) {
        if self.parked
            || self.consecutive_failures > 0
            || self.canary_failures > 0
            || self.next_retry_at_ms.is_some()
        {
            self.parked = false;
            self.consecutive_failures = 0;
            self.canary_failures = 0;
            self.next_retry_at_ms = None;
            self.last_error = None;
        }
        for slot in self.role_slots.values_mut() {
            if slot.parked
                || slot.consecutive_failures > 0
                || slot.consecutive_checkpoint_resumes > 0
                || slot.next_retry_at_ms.is_some()
            {
                slot.parked = false;
                slot.consecutive_failures = 0;
                slot.consecutive_checkpoint_resumes = 0;
                slot.next_retry_at_ms = None;
            }
        }
    }

    /// Clears park/circuit/failure/backoff latches for an authorized `circuit_reset_at_ms` retry
    /// and returns bare inactive slot principals whose parent-stop state should be released.
    fn apply_circuit_reset(&mut self, reset_ms: i64, clear_pending_resume: bool) -> Vec<String> {
        self.clear_terminal_park_state();
        self.stage_cleaned = false;
        self.consumed_circuit_reset_ms = Some(reset_ms);
        let mut principals = Vec::new();
        for slot in self.role_slots.values_mut() {
            if !slot.active {
                if clear_pending_resume {
                    slot.pending_resume = false;
                }
                let bare = strip_agent_prefix(&slot.principal).to_string();
                if !bare.is_empty() && !principals.contains(&bare) {
                    principals.push(bare);
                }
            }
        }
        principals
    }

    fn observe_circuit_reset(&mut self, body: &Value) {
        if let Some(ts) = task_circuit_reset_at_ms(body) {
            if self.consumed_circuit_reset_ms.is_none_or(|prev| ts > prev) {
                self.consumed_circuit_reset_ms = Some(ts);
            }
        }
    }

    fn record_workspace(&mut self, ws_id: Option<&str>, ws_path: Option<&str>) {
        if let Some(id) = opt_trimmed_str(ws_id) {
            self.last_workspace_id = Some(id.to_string());
            self.gc_cleaned_workspaces.remove(id);
            self.gc_dirty_workspaces.remove(id);
            self.collided_workspace_ids.remove(id);
            if !self.prior_workspace_ids.iter().any(|existing| existing == id) {
                self.prior_workspace_ids.push(id.to_string());
            }
        }
        if let Some(path) = opt_trimmed_str(ws_path) {
            self.last_workspace_path = Some(path.to_string());
        }
    }

    fn sync_from_task_body(&mut self, body: &Value) {
        if let Some(sub) = task_submitted_cl(body) {
            self.submitted_cl = Some(sub);
            self.pending_cl = None;
        } else if task_has_submitted_change(body) {
            self.pending_cl = None;
        } else if let Some(pending) = task_pending_cl(body) {
            self.pending_cl = Some(pending);
        } else if task_is_terminal_done_resolved(body) {
            self.pending_cl = None;
        }
        self.record_workspace(
            body.get("workspace_id").and_then(Value::as_str),
            body.get("workspace_path").and_then(Value::as_str),
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchLedger {
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskDispatchRecord>,
    #[serde(default)]
    pub global_canary_failures: u32,
    #[serde(default)]
    pub circuit_open: bool,
    #[serde(default)]
    pub circuit_opened_by_external_pause: bool,
    /// True while an explicit `STATE_TASK_DISPATCH_PAUSE` (`paused: true`) override is active,
    /// including when layered over an already-open internal canary circuit breaker so unpausing
    /// without `reset_circuit: true` preserves the underlying canary trip.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external_pause_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_opened_at_ms: Option<i64>,
    /// Highest `(updated_at, version)` already consumed per `STATE_TASK_DISPATCH_PAUSE` node
    /// carrying `reset_circuit: true`, so a stale reset flag never clears a later circuit trip.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub consumed_circuit_resets: BTreeMap<String, (i64, u64)>,
    /// Per-process boot token of the active `TaskDispatcher` instance, used to distinguish
    /// supervisor restarts (re-queue cleanly) from mid-run worker crashes (count against retries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_boot_token: Option<String>,
    /// Last observed supervisor binary/promotion revision, used to auto-clear stale
    /// non-external-pause `circuit_open` state after a new build lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promotion_rev: Option<String>,
    /// Bookkeeping for non-task (`PoolScope::Thread`) role-pool scopes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thread_scopes: BTreeMap<String, ScopeDispatchRecord>,
    /// Bookkeeping for per-task PM (`PoolScope::Goal`) shepherd role-pool scopes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub goal_scopes: BTreeMap<String, ScopeDispatchRecord>,
    /// Most recent [`RoleRunReceipt`] per configured pool role (for fast snapshot reads).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub latest_runs: BTreeMap<String, RoleRunReceipt>,
    /// Highest Store event `seq` scanned for generic `role:<name>` wake routing.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub role_event_cursor: u64,
    /// Pending `role:<name>` wake triggers (`"<role>\n<scope_kind>\n<scope_id>" -> seq`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_role_wakes: BTreeMap<String, u64>,
}

impl DispatchLedger {
    /// True when an explicit external operator pause (`STATE_TASK_DISPATCH_PAUSE` with
    /// `paused: true`) is active — a full hard stop across worker dispatch, reviewer dispatch,
    /// submit, and canary/promote.
    pub fn is_externally_paused(&self) -> bool {
        self.external_pause_active || (self.circuit_open && self.circuit_opened_by_external_pause)
    }

    /// True when the global canary/promote circuit breaker is open without an active external
    /// operator pause. Holds non-P0 worker dispatch and non-P0 canary/promote while keeping
    /// reviews, approved submits, P0 worker dispatch, and a single bounded P0 probe active.
    pub fn is_canary_circuit_open(&self) -> bool {
        self.circuit_open && !self.is_externally_paused()
    }
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    struct TaskDispatchEntry {
        table: "task_dispatch_entries",
        pk: id,
        versioned: false,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] owner: Text,
            #[serde(default)] kind: Text,
            #[serde(default)] entry_key: Text,
            #[serde(default)] parked: Int,
            #[serde(default)] record_json: Text,
            #[serde(default)] updated_at: Int,
        },
        indexes: [
            idx_task_dispatch_entries_owner(owner, kind),
            idx_task_dispatch_entries_parked(owner, parked),
        ],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchEntryKind {
    Task,
    ThreadScope,
    GoalScope,
    LatestRun,
    RoleWakes,
    HeaderOverflow,
}

impl DispatchEntryKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::ThreadScope => "thread",
            Self::GoalScope => "goal",
            Self::LatestRun => "latest_run",
            Self::RoleWakes => "role_wakes",
            Self::HeaderOverflow => "header_overflow",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "task" => Some(Self::Task),
            "thread" => Some(Self::ThreadScope),
            "goal" => Some(Self::GoalScope),
            "latest_run" => Some(Self::LatestRun),
            "role_wakes" => Some(Self::RoleWakes),
            "header_overflow" => Some(Self::HeaderOverflow),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DispatchParkStub {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    parked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consumed_circuit_reset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    last_unpark_epoch: u64,
}

/// Compact (`<= 2 KiB`) summary persisted in `state:<owner>:swarm.task_dispatch.state` (`v2`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DispatchLedgerHeader {
    ledger_format: u32,
    #[serde(default)]
    global_canary_failures: u32,
    #[serde(default)]
    circuit_open: bool,
    #[serde(default)]
    circuit_opened_by_external_pause: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external_pause_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    circuit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    circuit_opened_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_reset_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    consumed_circuit_resets: BTreeMap<String, (i64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_boot_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_promotion_rev: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    role_event_cursor: u64,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    task_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    parked_count: usize,
    /// Optional bounded park/reset stubs for lightweight external control readers while keeping
    /// the serialized node strictly `<= MAX_DISPATCH_STATE_NODE_BYTES`. Full records live in
    /// `TABLE_TASK_DISPATCH_ENTRIES`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tasks: BTreeMap<String, DispatchParkStub>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DispatchHeaderOverflow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    circuit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consumed_circuit_resets: Option<BTreeMap<String, (i64, u64)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_boot_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_promotion_rev: Option<String>,
}

impl DispatchHeaderOverflow {
    fn is_empty(&self) -> bool {
        self.circuit_reason.is_none()
            && self.consumed_circuit_resets.is_none()
            && self.active_boot_token.is_none()
            && self.last_promotion_rev.is_none()
    }
}

fn is_v2_dispatch_state_body(body: &Value) -> bool {
    body.get("ledger_format").and_then(Value::as_u64) == Some(u64::from(DISPATCH_LEDGER_FORMAT_V2))
}

fn dispatch_entry_pk(owner: &str, kind: DispatchEntryKind, key: &str) -> String {
    format!("{}:{}:{}", encode_scope_segment(owner), kind.as_str(), encode_scope_segment(key))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn task_record_protected(rec: &TaskDispatchRecord) -> bool {
    rec.has_park_or_failure_state()
        || rec.pending_cl.is_some()
        || rec.role_slots.values().any(|s| s.active || s.pending_resume)
}

fn task_record_updated_ms(rec: &TaskDispatchRecord) -> i64 {
    let run_ms = rec
        .runs
        .last()
        .map_or(0, |r| r.finished_at_ms.unwrap_or(r.started_at_ms));
    rec.last_dispatched_ms.unwrap_or(0).max(run_ms)
}

fn scope_record_protected(rec: &ScopeDispatchRecord) -> bool {
    rec.role_slots.values().any(|s| {
        s.active
            || s.parked
            || s.pending_resume
            || s.consecutive_failures > 0
            || s.consecutive_checkpoint_resumes > 0
            || s.next_retry_at_ms.is_some()
    })
}

fn scope_record_updated_ms(rec: &ScopeDispatchRecord) -> i64 {
    rec.runs
        .last()
        .map_or(0, |r| r.finished_at_ms.unwrap_or(r.started_at_ms))
}

fn prune_bounded_map<V, FProt, FTs>(
    map: &BTreeMap<String, V>,
    max_entries: usize,
    is_protected: FProt,
    updated_ms: FTs,
) -> HashSet<String>
where
    FProt: Fn(&V) -> bool,
    FTs: Fn(&V) -> i64,
{
    if map.len() <= max_entries {
        return HashSet::new();
    }
    let mut evictable: Vec<(i64, &str)> = map
        .iter()
        .filter(|(_, v)| !is_protected(v))
        .map(|(k, v)| (updated_ms(v), k.as_str()))
        .collect();
    evictable.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let need = map.len() - max_entries;
    evictable
        .into_iter()
        .take(need)
        .map(|(_, k)| k.to_string())
        .collect()
}

fn query_dispatch_entries_for_owner(
    store: &Store,
    owner: &str,
) -> Result<Vec<TaskDispatchEntry>, String> {
    let mut out = Vec::new();
    let mut after_id: Option<String> = None;
    loop {
        let mut q = TableQuery::new()
            .filter(Filter::eq("owner", owner))
            .order_by(OrderBy::asc("id"))
            .limit(DISPATCH_TABLE_PAGE_LIMIT);
        if let Some(ref last) = after_id {
            q = q.filter(Filter::gt("id", last.as_str()));
        }
        let page = store.try_table_query::<TaskDispatchEntry>(q)?;
        let n = page.len();
        after_id = page.last().map(|r| r.id.clone());
        out.extend(page);
        if n < DISPATCH_TABLE_PAGE_LIMIT {
            break;
        }
    }
    Ok(out)
}

fn build_header_and_entries(
    owner: &str,
    ledger: &DispatchLedger,
) -> Result<(Value, Vec<TaskDispatchEntry>), String> {
    let drop_tasks = prune_bounded_map(
        &ledger.tasks,
        MAX_DISPATCH_TASK_RECORDS,
        task_record_protected,
        task_record_updated_ms,
    );
    let drop_threads = prune_bounded_map(
        &ledger.thread_scopes,
        MAX_DISPATCH_SCOPE_RECORDS,
        scope_record_protected,
        scope_record_updated_ms,
    );
    let drop_goals = prune_bounded_map(
        &ledger.goal_scopes,
        MAX_DISPATCH_SCOPE_RECORDS,
        scope_record_protected,
        scope_record_updated_ms,
    );

    let mut entries = Vec::with_capacity(
        ledger.tasks.len().saturating_sub(drop_tasks.len())
            + ledger.thread_scopes.len().saturating_sub(drop_threads.len())
            + ledger.goal_scopes.len().saturating_sub(drop_goals.len())
            + ledger.latest_runs.len()
            + 2,
    );
    let mut push_entry =
        |kind: DispatchEntryKind, key: &str, parked: bool, updated_at: i64, json: String| {
            entries.push(TaskDispatchEntry {
                id: dispatch_entry_pk(owner, kind, key),
                owner: owner.to_string(),
                kind: kind.as_str().to_string(),
                entry_key: key.to_string(),
                parked: i64::from(parked),
                record_json: json,
                updated_at,
            });
        };

    let mut task_count = 0usize;
    let mut parked_count = 0usize;
    let mut stub_candidates: Vec<(bool, i64, u64, &str, DispatchParkStub)> = Vec::new();
    for (tid, rec) in &ledger.tasks {
        if drop_tasks.contains(tid) {
            continue;
        }
        task_count += 1;
        if rec.parked {
            parked_count += 1;
        }
        let consumed = rec.consumed_circuit_reset_ms.filter(|&v| v > 0);
        let last_unpark_epoch = rec.last_unpark_epoch;
        if rec.parked || consumed.is_some() || last_unpark_epoch > 0 {
            stub_candidates.push((
                rec.parked,
                consumed.unwrap_or(0),
                last_unpark_epoch,
                tid.as_str(),
                DispatchParkStub {
                    parked: rec.parked,
                    consumed_circuit_reset_ms: consumed,
                    last_unpark_epoch,
                },
            ));
        }
        let raw = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        push_entry(DispatchEntryKind::Task, tid, rec.parked, task_record_updated_ms(rec), raw);
    }
    for (sid, rec) in &ledger.thread_scopes {
        if drop_threads.contains(sid) {
            continue;
        }
        let raw = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        push_entry(DispatchEntryKind::ThreadScope, sid, false, scope_record_updated_ms(rec), raw);
    }
    for (gid, rec) in &ledger.goal_scopes {
        if drop_goals.contains(gid) {
            continue;
        }
        let raw = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        push_entry(DispatchEntryKind::GoalScope, gid, false, scope_record_updated_ms(rec), raw);
    }
    for (role, run) in &ledger.latest_runs {
        let raw = serde_json::to_string(run).map_err(|e| e.to_string())?;
        let ts = run.finished_at_ms.unwrap_or(run.started_at_ms);
        push_entry(DispatchEntryKind::LatestRun, role, false, ts, raw);
    }
    if !ledger.pending_role_wakes.is_empty() {
        let raw = serde_json::to_string(&ledger.pending_role_wakes).map_err(|e| e.to_string())?;
        push_entry(DispatchEntryKind::RoleWakes, "_", false, 0, raw);
    }

    let mut overflow = DispatchHeaderOverflow::default();
    let header_reason = match &ledger.circuit_reason {
        Some(r) if r.len() > MAX_HEADER_CIRCUIT_REASON_BYTES => {
            overflow.circuit_reason = Some(r.clone());
            Some(truncate_utf8_bytes(r, MAX_HEADER_CIRCUIT_REASON_BYTES))
        }
        other => other.clone(),
    };
    let header_resets = if ledger.consumed_circuit_resets.len() > MAX_HEADER_CONSUMED_RESETS {
        overflow.consumed_circuit_resets = Some(ledger.consumed_circuit_resets.clone());
        let mut pairs: Vec<(&String, &(i64, u64))> =
            ledger.consumed_circuit_resets.iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        pairs
            .into_iter()
            .take(MAX_HEADER_CONSUMED_RESETS)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    } else {
        ledger.consumed_circuit_resets.clone()
    };

    let last_reset_at_ms = ledger
        .consumed_circuit_resets
        .values()
        .map(|(ts, _)| *ts)
        .filter(|&t| t > 0)
        .max();
    let mut header = DispatchLedgerHeader {
        ledger_format: DISPATCH_LEDGER_FORMAT_V2,
        global_canary_failures: ledger.global_canary_failures,
        circuit_open: ledger.circuit_open,
        circuit_opened_by_external_pause: ledger.circuit_opened_by_external_pause,
        external_pause_active: ledger.external_pause_active,
        circuit_reason: header_reason,
        circuit_opened_at_ms: ledger.circuit_opened_at_ms,
        last_reset_at_ms,
        consumed_circuit_resets: header_resets,
        active_boot_token: ledger.active_boot_token.clone(),
        last_promotion_rev: ledger.last_promotion_rev.clone(),
        role_event_cursor: ledger.role_event_cursor,
        task_count,
        parked_count,
        tasks: BTreeMap::new(),
    };

    let encoded_len = |h: &DispatchLedgerHeader| -> Result<usize, String> {
        serde_json::to_vec(h).map(|b| b.len()).map_err(|e| e.to_string())
    };
    if encoded_len(&header)? > MAX_DISPATCH_STATE_NODE_BYTES && !header.consumed_circuit_resets.is_empty() {
        overflow.consumed_circuit_resets = Some(ledger.consumed_circuit_resets.clone());
        // Preserve the single highest timestamp for `summarize_dispatch` if it fits.
        let newest = header
            .consumed_circuit_resets
            .iter()
            .max_by(|a, b| a.1.cmp(b.1))
            .map(|(k, v)| (k.clone(), *v));
        header.consumed_circuit_resets.clear();
        if let Some((k, v)) = newest {
            if k.len() <= 128 {
                header.consumed_circuit_resets.insert(k, v);
            }
        }
    }
    if encoded_len(&header)? > MAX_DISPATCH_STATE_NODE_BYTES && header.last_promotion_rev.is_some() {
        overflow.last_promotion_rev = ledger.last_promotion_rev.clone();
        header.last_promotion_rev = None;
    }
    if encoded_len(&header)? > MAX_DISPATCH_STATE_NODE_BYTES && header.active_boot_token.is_some() {
        overflow.active_boot_token = ledger.active_boot_token.clone();
        header.active_boot_token = None;
    }
    if encoded_len(&header)? > MAX_DISPATCH_STATE_NODE_BYTES && header.circuit_reason.is_some() {
        overflow.circuit_reason = ledger.circuit_reason.clone();
        header.circuit_reason =
            ledger.circuit_reason.as_deref().map(|r| truncate_utf8_bytes(r, 128));
        if encoded_len(&header)? > MAX_DISPATCH_STATE_NODE_BYTES {
            header.circuit_reason = None;
        }
    }

    // Pack bounded parked/reset stubs (parked tasks first, then newest reset watermarks) strictly
    // within `MAX_DISPATCH_STATE_NODE_BYTES` so external control readers keep seeing active parks.
    stub_candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.cmp(b.3))
    });
    let mut used = encoded_len(&header)?;
    for (is_parked, _, _, tid, stub) in stub_candidates {
        // Keep unparked historical reset watermarks compact; parked tasks may use remaining budget.
        let cap = if is_parked {
            MAX_DISPATCH_STATE_NODE_BYTES
        } else {
            MAX_DISPATCH_STATE_NODE_BYTES - 512
        };
        let approx = tid.len() + 64;
        if used + approx > cap {
            continue;
        }
        header.tasks.insert(tid.to_string(), stub);
        let next = encoded_len(&header)?;
        if next > cap {
            header.tasks.remove(tid);
        } else {
            used = next;
        }
    }

    if !overflow.is_empty() {
        let raw = serde_json::to_string(&overflow).map_err(|e| e.to_string())?;
        push_entry(DispatchEntryKind::HeaderOverflow, "_", false, 0, raw);
    }

    let header_val = serde_json::to_value(&header).map_err(|e| e.to_string())?;
    debug_assert!(
        serde_json::to_vec(&header_val).is_ok_and(|b| b.len() <= MAX_DISPATCH_STATE_NODE_BYTES)
    );
    Ok((header_val, entries))
}

/// Reads a [`DispatchLedger`] from `node` (transparently handling both compact `v2` header nodes
/// backed by [`TABLE_TASK_DISPATCH_ENTRIES`] and legacy inline `v1` state nodes) without mutating
/// `store`.
pub fn load_dispatch_ledger_from_node(
    store: &Store,
    node: &Node,
    fallback_owner: &str,
) -> Result<DispatchLedger, String> {
    if node.deleted || node.body.is_null() {
        return Ok(DispatchLedger::default());
    }
    if !is_v2_dispatch_state_body(&node.body) {
        return serde_json::from_value(node.body.clone())
            .map_err(|e| format!("corrupt {STATE_TASK_DISPATCH_STATE}: {e}"));
    }
    let header: DispatchLedgerHeader = serde_json::from_value(node.body.clone())
        .map_err(|e| format!("corrupt {STATE_TASK_DISPATCH_STATE}: {e}"))?;
    let owner_buf;
    let owner = if let Some((p, _)) = parse_actor_state_node_id(&node.id) {
        owner_buf = p;
        owner_buf.as_str()
    } else {
        opt_trimmed_str(Some(node.owner.as_str())).unwrap_or(fallback_owner)
    };
    let mut ledger = DispatchLedger {
        tasks: BTreeMap::new(),
        global_canary_failures: header.global_canary_failures,
        circuit_open: header.circuit_open,
        circuit_opened_by_external_pause: header.circuit_opened_by_external_pause,
        external_pause_active: header.external_pause_active,
        circuit_reason: header.circuit_reason,
        circuit_opened_at_ms: header.circuit_opened_at_ms,
        consumed_circuit_resets: header.consumed_circuit_resets,
        active_boot_token: header.active_boot_token,
        last_promotion_rev: header.last_promotion_rev,
        thread_scopes: BTreeMap::new(),
        goal_scopes: BTreeMap::new(),
        latest_runs: BTreeMap::new(),
        role_event_cursor: header.role_event_cursor,
        pending_role_wakes: BTreeMap::new(),
    };
    for row in query_dispatch_entries_for_owner(store, owner)? {
        let Some(kind) = DispatchEntryKind::parse(&row.kind) else {
            continue;
        };
        match kind {
            DispatchEntryKind::Task => {
                let rec: TaskDispatchRecord = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} task '{}': {e}", row.entry_key))?;
                ledger.tasks.insert(row.entry_key, rec);
            }
            DispatchEntryKind::ThreadScope => {
                let rec: ScopeDispatchRecord = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} thread '{}': {e}", row.entry_key))?;
                ledger.thread_scopes.insert(row.entry_key, rec);
            }
            DispatchEntryKind::GoalScope => {
                let rec: ScopeDispatchRecord = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} goal '{}': {e}", row.entry_key))?;
                ledger.goal_scopes.insert(row.entry_key, rec);
            }
            DispatchEntryKind::LatestRun => {
                let rec: RoleRunReceipt = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} run '{}': {e}", row.entry_key))?;
                ledger.latest_runs.insert(row.entry_key, rec);
            }
            DispatchEntryKind::RoleWakes => {
                ledger.pending_role_wakes = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} role_wakes: {e}"))?;
            }
            DispatchEntryKind::HeaderOverflow => {
                let ov: DispatchHeaderOverflow = serde_json::from_str(&row.record_json)
                    .map_err(|e| format!("corrupt {TABLE_TASK_DISPATCH_ENTRIES} header_overflow: {e}"))?;
                if let Some(reason) = ov.circuit_reason {
                    ledger.circuit_reason = Some(reason);
                }
                if let Some(resets) = ov.consumed_circuit_resets {
                    ledger.consumed_circuit_resets = resets;
                }
                if let Some(tok) = ov.active_boot_token {
                    ledger.active_boot_token = Some(tok);
                }
                if let Some(rev) = ov.last_promotion_rev {
                    ledger.last_promotion_rev = Some(rev);
                }
            }
        }
    }
    Ok(ledger)
}

/// Returns active parked task IDs and their `consumed_circuit_reset_ms` watermarks for a dispatch
/// state node (supports both `v2` table-backed headers and legacy inline `v1` state nodes).
pub fn load_dispatch_parked_tasks(store: &Store, node: &Node) -> HashMap<String, Option<i64>> {
    if node.deleted || node.body.is_null() {
        return HashMap::new();
    }
    if is_v2_dispatch_state_body(&node.body) {
        if node.body.get("parked_count").and_then(Value::as_u64).unwrap_or(0) == 0 {
            return HashMap::new();
        }
        let owner_buf;
        let owner = if let Some((p, _)) = parse_actor_state_node_id(&node.id) {
            owner_buf = p;
            owner_buf.as_str()
        } else if let Some(o) = opt_trimmed_str(Some(node.owner.as_str())) {
            o
        } else {
            return HashMap::new();
        };
        let mut out = HashMap::new();
        let mut after_id: Option<String> = None;
        loop {
            let mut q = TableQuery::new()
                .filter(Filter::eq("owner", owner))
                .filter(Filter::eq("parked", 1i64))
                .order_by(OrderBy::asc("id"))
                .limit(DISPATCH_TABLE_PAGE_LIMIT);
            if let Some(ref last) = after_id {
                q = q.filter(Filter::gt("id", last.as_str()));
            }
            let Ok(page) = store.try_table_query::<TaskDispatchEntry>(q) else {
                break;
            };
            let n = page.len();
            after_id = page.last().map(|r| r.id.clone());
            for row in page {
                if row.kind != DispatchEntryKind::Task.as_str() {
                    continue;
                }
                let consumed = serde_json::from_str::<Value>(&row.record_json)
                    .ok()
                    .and_then(|v| v.get("consumed_circuit_reset_ms").and_then(Value::as_i64))
                    .filter(|&ts| ts > 0);
                out.insert(row.entry_key, consumed);
            }
            if n < DISPATCH_TABLE_PAGE_LIMIT {
                break;
            }
        }
        return out;
    }
    let parked: HashMap<String, Option<i64>> = node
        .body
        .get("tasks")
        .and_then(Value::as_object)
        .map_or_else(HashMap::new, |m| {
            m.iter()
                .filter(|(_, v)| v.get("parked").and_then(Value::as_bool) == Some(true))
                .map(|(id, v)| {
                    let consumed = v
                        .get("consumed_circuit_reset_ms")
                        .and_then(Value::as_i64)
                        .filter(|&ts| ts > 0);
                    (id.clone(), consumed)
                })
                .collect()
        });
    if node.body.get("tasks").is_some_and(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        && (node.id == format!("state:{STATE_TASK_DISPATCH_STATE}")
            || node.id.ends_with(&format!(":{STATE_TASK_DISPATCH_STATE}")))
    {
        if let Some(principal) = parse_actor_state_node_id(&node.id)
            .map(|(p, _)| p)
            .or_else(|| opt_trimmed_str(Some(node.owner.as_str())).map(str::to_string))
        {
            if let Ok(ledger) = load_dispatch_ledger_from_node(store, node, &principal) {
                try_migrate_legacy_dispatch_node(
                    store,
                    &Caller::new(principal),
                    &node.id,
                    node.version,
                    &ledger,
                );
            }
        }
    }
    parked
}

/// Ensures [`TABLE_TASK_DISPATCH_ENTRIES`] exists and builds the minimal differential silent table
/// ops plus compact (`<= 2 KiB`) header `CommitOp::PutNode` to persist `ledger` in a single atomic
/// Store commit (so concurrent CAS preconditions cover every row and header write together).
fn build_dispatch_ledger_commit_ops(
    store: &Store,
    caller: &Caller,
    sid: &str,
    ledger: &DispatchLedger,
) -> Result<Vec<CommitOp>, String> {
    store.ensure_table(&TaskDispatchEntry::SCHEMA)?;
    let owner = caller.principal.as_str();
    let (header_body, desired) = build_header_and_entries(owner, ledger)?;
    let existing: HashMap<String, (i64, String)> = query_dispatch_entries_for_owner(store, owner)?
        .into_iter()
        .map(|r| (r.id, (r.parked, r.record_json)))
        .collect();

    let mut desired_ids = HashSet::with_capacity(desired.len());
    let mut final_ops = Vec::new();
    for entry in &desired {
        desired_ids.insert(entry.id.as_str());
        let unchanged = existing
            .get(&entry.id)
            .is_some_and(|(p, raw)| *p == entry.parked && *raw == entry.record_json);
        if !unchanged {
            final_ops.push(CommitOp::table_put(owner, entry, true)?);
        }
    }
    for old_id in existing.keys() {
        if !desired_ids.contains(old_id.as_str()) {
            final_ops.push(CommitOp::TableDelete {
                table: TABLE_TASK_DISPATCH_ENTRIES.into(),
                pk: SqlVal::Text(old_id.clone()),
                actor: owner.to_string(),
                silent: true,
            });
        }
    }
    final_ops.push(CommitOp::PutNode {
        id: Some(sid.to_string()),
        tags: vec![TAG_STATE.into()],
        owner: owner.to_string(),
        body: header_body,
    });
    Ok(final_ops)
}

fn commit_dispatch_ledger_ops(
    store: &Store,
    caller: &Caller,
    sid: &str,
    pre: &[Precondition],
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    match store.commit_as(caller, pre, ops) {
        // Admin-seeded `state:<principal>:swarm.task_dispatch.state` nodes have `node.owner == "store"`;
        // keep all `task_dispatch_entries` rows keyed by `<principal>` while executing the atomic CAS
        // under `Caller::store()` so neither migration nor subsequent `save_ledger` orphans `"store"` rows.
        Err(CommitError::PermissionDenied(_) | CommitError::Vetoed { .. })
            if parse_actor_state_node_id(sid).is_some_and(|(p, _)| p == caller.principal)
                && store
                    .node_get(sid)
                    .ok()
                    .flatten()
                    .is_some_and(|n| {
                        !n.deleted
                            && (n.owner == STORE_PRINCIPAL || n.owner.starts_with("human:"))
                    }) =>
        {
            store.commit_as(&Caller::store(), pre, ops).map(|_| ())
        }
        other => other.map(|_| ()),
    }
}

fn save_dispatch_ledger_in_store(
    store: &Store,
    caller: &Caller,
    sid: &str,
    ledger: &DispatchLedger,
    expected_version: Option<u64>,
) -> Result<(), CommitError> {
    let ops = build_dispatch_ledger_commit_ops(store, caller, sid, ledger)
        .map_err(CommitError::Backend)?;
    let pre: Vec<Precondition> = expected_version
        .map(|expected| Precondition::NodeVersion { id: sid.to_string(), expected })
        .into_iter()
        .collect();
    commit_dispatch_ledger_ops(store, caller, sid, &pre, &ops)
}

/// Idempotently migrates a legacy inline `v1` `swarm.task_dispatch.state` node to the `v2`
/// split representation (`<= 2 KiB` header + [`TABLE_TASK_DISPATCH_ENTRIES`]) in one atomic commit
/// guarded by `Precondition::NodeVersion` on `legacy_version` so concurrent writers never lose
/// updates.
fn try_migrate_legacy_dispatch_node(
    store: &Store,
    caller: &Caller,
    sid: &str,
    legacy_version: u64,
    ledger: &DispatchLedger,
) {
    let Ok(ops) = build_dispatch_ledger_commit_ops(store, caller, sid, ledger) else {
        return;
    };
    let pre = [Precondition::NodeVersion { id: sid.to_string(), expected: legacy_version }];
    let _ = commit_dispatch_ledger_ops(store, caller, sid, &pre, &ops);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedDispatch {
    pub task_id: String,
    pub worker_id: String,
    pub scopes: Vec<String>,
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleWorkerFailure {
    pub task_id: String,
    pub worker_id: String,
}

/// Pure deterministic plan produced by [`plan_dispatch_cycle`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DispatchPlan {
    pub active_in_flight: usize,
    pub stale_failures: Vec<StaleWorkerFailure>,
    pub orphan_locks: Vec<String>,
    pub promotions: Vec<Node>,
    pub dispatches: Vec<PlannedDispatch>,
    pub deferred_lock_conflicts: Vec<String>,
    pub deferred_scope_conflicts: Vec<DeferredScopeConflict>,
    pub deferred_wip_cap: Vec<String>,
    pub deferred_blocked: Vec<String>,
    pub deferred_cooldown: Vec<String>,
    pub quota_scale_caps: BTreeMap<String, EffectiveQuotaCap>,
}

/// Summary returned by [`TaskDispatcher::run_once`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchSweepReport {
    pub swept_at_ms: i64,
    pub active_in_flight: usize,
    pub dispatched: Vec<PlannedDispatch>,
    pub promoted: Vec<String>,
    pub failed: Vec<String>,
    pub circuit_opened: Vec<String>,
    pub deferred_lock_conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_scope_conflicts: Vec<DeferredScopeConflict>,
    pub deferred_wip_cap: Vec<String>,
    pub deferred_blocked: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_cooldown: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_pool_cap: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_resource: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_promotions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_already_shipped: Vec<String>,
    /// Approved tasks closed directly as `status:done` without submit/promote due to
    /// `superseded` or `duplicate` resolution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_terminal_resolution: Vec<String>,
    /// Approved `amend`-mode Diff Mode fix tasks closed directly as `status:done` without
    /// submit/promote after verifying `hold_pending` and a changed
    /// `diff_result.result_snapshot_hash`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_amend_closeout: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fast_tracked: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fast_track_invalidated: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reaped_workers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc_removed_workspaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc_skipped_dirty: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_dispatched: Vec<RoleDispatchEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_deferred_cap: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_failed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_escalated: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_principals: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub quota_scale_caps: BTreeMap<String, EffectiveQuotaCap>,
    pub global_circuit_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_circuit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dag_reconcile: Option<DagReconcileSummary>,
}

fn task_priority(body: &Value) -> i64 {
    body.get("priority").and_then(Value::as_i64).unwrap_or(2)
}

pub(crate) fn task_is_p0(node: &Node) -> bool {
    match node.body.get("priority").and_then(Value::as_i64) {
        Some(p) => p <= 0,
        None => has_tag(&node.tags, "priority:0"),
    }
}

fn task_effective_submitted_cl(node: &Node, ledger: &DispatchLedger) -> Option<u64> {
    task_submitted_cl(&node.body)
        .or_else(|| ledger.tasks.get(&node.id).and_then(|r| r.submitted_cl).filter(|&cl| cl > 0))
}

/// Whether `node` may execute a single bounded canary/promote probe while the global canary
/// circuit breaker is open (P0 only, unparked, and no prior canary failure on the current change).
fn task_can_probe_canary(
    node: &Node,
    ledger: &DispatchLedger,
    cfg: &TaskDispatchConfig,
) -> bool {
    if !task_is_p0(node) || task_is_parked(node, ledger) {
        return false;
    }
    let has_body_canary_err =
        opt_trimmed_str(node.body.get("last_canary_error").and_then(Value::as_str)).is_some();
    let Some(rec) = ledger.tasks.get(&node.id) else {
        return !has_body_canary_err;
    };
    if task_effective_submitted_cl(node, ledger).is_some()
        && task_pending_cl(&node.body).is_none()
    {
        rec.canary_failures == 0 && rec.canary_failures < cfg.max_canary_failures
    } else {
        rec.canary_failures == 0 && !has_body_canary_err
    }
}

/// Whether an approved (or review-exempt `in_review`) task may auto-complete under the current
/// circuit state (never while externally paused; while a legacy canary circuit is open, only P0
/// probes and verified terminal-done resolution tasks proceed).
fn task_promotion_allowed(
    node: &Node,
    cfg: &TaskDispatchConfig,
    ledger: &DispatchLedger,
) -> bool {
    if ledger.is_externally_paused() {
        return false;
    }
    !ledger.is_canary_circuit_open()
        || task_can_probe_canary(node, ledger, cfg)
        || (task_effective_submitted_cl(node, ledger).is_none()
            && (task_is_terminal_done_resolved(&node.body)
                || (!task_has_submitted_change(&node.body)
                    && task_is_diff_amend_fix(&node.tags, &node.body)
                    && validate_diff_amend_closeout(&node.tags, &node.body).is_ok())))
}

fn task_created_ms(node: &Node) -> i64 {
    node.body.get("created_ms").and_then(Value::as_i64).unwrap_or(node.updated_at)
}

fn task_updated_ms(node: &Node) -> i64 {
    node.body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0)
        .map_or(node.updated_at, |ts| ts.max(node.updated_at))
}

fn orphan_review_rev_key(node: &Node, updated_ms: i64) -> String {
    let pending = task_pending_cl(&node.body);
    format!("{updated_ms}:{}", pending.as_deref().unwrap_or(""))
}

pub fn lock_node_id_for_task(task_id: &str) -> String {
    format!("lock-{}", sanitize_state_segment(task_id))
}

pub(crate) fn short_id_hash(raw: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in raw.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

pub(crate) fn bounded_slug_with_hash(raw: &str, max_len: usize, allow_dot: bool) -> String {
    let mut slug = String::new();
    let mut truncated = false;
    for ch in raw.trim().chars() {
        if slug.len() >= max_len {
            truncated = true;
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || (allow_dot && ch == '.') {
            slug.push(ch.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "task".into()
    } else if truncated || trimmed.len() != raw.trim().len() {
        format!("{trimmed}-{:06x}", short_id_hash(raw) & 0xff_ffff)
    } else {
        trimmed.to_string()
    }
}

fn workspace_name_for_task(task_id: &str, attempt: u32) -> String {
    let core = bounded_slug_with_hash(task_id, 36, true);
    format!("dev-{core}-a{attempt}")
}

fn workspace_name_for_task_candidate(task_id: &str, attempt: u32, collision_idx: u32) -> String {
    if collision_idx == 0 {
        return workspace_name_for_task(task_id, attempt);
    }
    let suffix = format!("-a{attempt}-r{collision_idx}");
    // Reserve 4 bytes for "dev-" and 7 bytes for bounded_slug_with_hash's "-<6 hex>" suffix.
    let max_core = 36usize.min(MAX_WORKSPACE_ID_LEN.saturating_sub(4 + 7 + suffix.len())).max(1);
    let core = bounded_slug_with_hash(task_id, max_core, true);
    format!("dev-{core}{suffix}")
}

fn is_workspace_already_exists_err(err: &str, candidate_name: &str) -> bool {
    let low = err.to_ascii_lowercase();
    // Skip post-provision launch failures (`spawn/launch.rs` appends `workspace '...' remains at`)
    // and fixed-branch git errors, neither of which is resolved by picking a new workspace name.
    if !low.contains("already exists")
        || low.contains("remains at")
        || low.contains("a branch named")
    {
        return false;
    }
    let cand = candidate_name.trim().to_ascii_lowercase();
    low.contains("workspace_create")
        || low.contains("workspace id")
        || low.contains("worktree path")
        || low.contains("tempdir path")
        || (!cand.is_empty() && (low.contains(&cand) || low.contains(&cand.replace('.', "_"))))
}

/// Returns `true` when `node` is intentionally parked by an operator `Stop` action
/// (`parked_stage == "stopped"` while carrying `parked` or `status:blocked`, and not terminal or
/// already handed off).
pub fn is_task_user_stopped(node: &Node) -> bool {
    if node.deleted {
        return false;
    }
    let stage_stopped = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(PARKED_STAGE_STOPPED));
    if !stage_stopped {
        return false;
    }
    let st = status_of(&node.tags, &node.body);
    if st.as_deref().is_some_and(|s| is_task_hard_terminal(s) || is_task_handed_off(s)) {
        return false;
    }
    has_tag(&node.tags, TAG_PARKED) || st.as_deref() == Some("blocked")
}

fn task_circuit_reset_at_ms(body: &Value) -> Option<i64> {
    body.get("circuit_reset_at_ms").and_then(Value::as_i64).filter(|&ts| ts > 0)
}

pub(crate) fn task_is_parked(node: &Node, ledger: &DispatchLedger) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || ledger.tasks.get(&node.id).is_some_and(|r| r.parked)
}

fn task_has_live_claim_worker(
    node: &Node,
    running_workers: &HashSet<String>,
    ledger: &DispatchLedger,
) -> bool {
    if running_workers.is_empty() {
        return false;
    }
    let is_running = |raw: &str| {
        running_workers.contains(raw) || running_workers.contains(strip_agent_prefix(raw))
    };
    if opt_trimmed_str(node.body.get("dispatched_worker").and_then(Value::as_str))
        .is_some_and(is_running)
    {
        return true;
    }
    ledger.tasks.get(&node.id).is_some_and(|rec| {
        rec.role_slots
            .values()
            .any(|slot| slot.binding == PoolBinding::TaskClaim && is_running(&slot.principal))
    })
}

fn is_needs_decision_status(node: &Node, status: &str) -> bool {
    status == TAG_NEEDS_DECISION || has_tag(&node.tags, TAG_STATUS_NEEDS_DECISION)
}

pub(crate) fn task_is_dispatch_eligible(
    node: &Node,
    cfg: &TaskDispatchConfig,
    container_ids: &HashSet<&str>,
    status: &str,
) -> bool {
    if container_ids.contains(node.id.as_str())
        || crate::task_shepherd::node_declared_pm_owner(node).is_some()
    {
        return false;
    }
    if has_tag(&node.tags, TAG_MANUAL) || is_needs_decision_status(node, status) {
        return false;
    }
    cfg.dispatch.matches_node(node)
}

fn is_active_lock_task(node: &Node) -> bool {
    !node.deleted
        && matches!(
            status_of(&node.tags, &node.body).as_deref(),
            Some("in_progress" | "in_review" | "approved")
        )
}

fn is_lock_ttl_live(body: &Value, now_ms: i64) -> bool {
    match body.get("expires_at_ms").and_then(Value::as_i64) {
        Some(exp) if exp > 0 => exp > now_ms,
        _ => true,
    }
}

/// Parses a `lock` node's `mode`, failing closed to [`LockMode::Exclusive`] when omitted or invalid.
fn lock_mode_of(body: &Value) -> LockMode {
    body.get("mode")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_value::<LockMode>(json!(raw.trim())).ok())
        .unwrap_or(LockMode::Exclusive)
}

fn node_declared_roles(node: &Node) -> BTreeSet<String> {
    let mut roles = BTreeSet::new();
    for raw in &node.tags {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix("role:").or_else(|| t.strip_prefix("ROLE:")) {
            if let Some(clean) = opt_trimmed_str(Some(rest)) {
                roles.insert(clean.to_ascii_lowercase());
            }
        } else if t.len() > 5
            && t.is_char_boundary(5)
            && (t[..5].eq_ignore_ascii_case("role:") || t[..5].eq_ignore_ascii_case("pool:"))
        {
            if let Some(clean) = opt_trimmed_str(Some(&t[5..])) {
                roles.insert(clean.to_ascii_lowercase());
            }
        }
    }
    if let Some(r) = opt_trimmed_str(node.body.get("role").and_then(Value::as_str)) {
        roles.insert(r.to_ascii_lowercase());
    }
    if let Some(arr) = node.body.get("roles").and_then(Value::as_array) {
        for raw in arr.iter().filter_map(Value::as_str) {
            if let Some(clean) = opt_trimmed_str(Some(raw)) {
                roles.insert(clean.to_ascii_lowercase());
            }
        }
    }
    roles
}

fn default_claim_pool<'a>(
    pools: &'a BTreeMap<String, ResolvedRolePool>,
    default_role: &str,
) -> Option<&'a ResolvedRolePool> {
    if let Some(p) = pools.get(default_role) {
        if p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim {
            return Some(p);
        }
    }
    pools
        .values()
        .find(|p| p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim)
}

pub(crate) fn select_claim_pool<'a>(
    task: &Node,
    pools: &'a BTreeMap<String, ResolvedRolePool>,
    default_role: &str,
) -> Option<&'a ResolvedRolePool> {
    if let Some(explicit) = opt_trimmed_str(task.body.get("role").and_then(Value::as_str)) {
        let low = explicit.to_ascii_lowercase();
        if let Some(p) = pools.get(&low) {
            return (p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim)
                .then_some(p);
        }
    }
    let declared = node_declared_roles(task);
    if !declared.is_empty() {
        if declared.contains(default_role) {
            if let Some(p) = pools.get(default_role) {
                if p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim {
                    return Some(p);
                }
            }
        }
        for r in &declared {
            if let Some(p) = pools.get(r) {
                if p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim {
                    return Some(p);
                }
            }
        }
        // If the task is explicitly tagged for a direct (todo or unfiltered) custom `Role` pool and
        // not for any `TaskClaim` pool, do not let the default `TaskClaim` pool steal it.
        let targets_direct_role_pool = declared.iter().any(|r| {
            pools.get(r).is_some_and(|p| {
                p.lifecycle.is_ephemeral()
                    && p.binding == PoolBinding::Role
                    && p.scope == PoolScope::Task
                    && p.on_status.as_deref().is_none_or(|st| st == "todo")
            })
        });
        if targets_direct_role_pool {
            return None;
        }
    }
    default_claim_pool(pools, default_role)
}

fn is_pending_claim_resume(
    task_id: &str,
    running_workers: &HashSet<String>,
    ledger: &DispatchLedger,
) -> bool {
    ledger.tasks.get(task_id).is_some_and(|rec| {
        rec.role_slots.values().any(|slot| {
            slot.binding == PoolBinding::TaskClaim
                && slot.pending_resume
                && !slot.active
                && !slot.retired
                && !slot.parked
                && !running_workers.contains(&slot.principal)
        })
    })
}

fn is_awaiting_tool_access_claim(task_id: &str, worker_id: &str, ledger: &DispatchLedger) -> bool {
    ledger.tasks.get(task_id).is_some_and(|rec| {
        rec.role_slots.values().any(|slot| {
            slot.binding == PoolBinding::TaskClaim
                && slot.principal == worker_id
                && slot.awaiting_tool_access
                && !slot.active
                && !slot.retired
                && !slot.parked
        })
    })
}

fn compute_fresh_claim_identity(
    pool: &ResolvedRolePool,
    task_id: &str,
    rec: Option<&TaskDispatchRecord>,
) -> (String, u32, u32) {
    let slot = rec.and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, 1)));
    let prior_attempts = rec.map_or(0, |r| r.dispatch_attempts).max(slot.map_or(0, |s| s.attempt));
    let attempt = prior_attempts.saturating_add(1);
    let round = slot.map_or(1, |s| s.round.saturating_add(1));
    let principal = pool_principal_for_scope(pool, task_id, 1, 1, round, attempt);
    (principal, round, attempt)
}

fn compute_claim_identity(
    pool: &ResolvedRolePool,
    task_id: &str,
    rec: Option<&TaskDispatchRecord>,
) -> (String, u32, u32, bool) {
    let slot = rec.and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, 1)));
    if pool.lifecycle == RoleLifecycle::Scoped {
        if let Some(s) = slot {
            if s.resumable
                && !s.retired
                && !s.active
                && (s.pending_resume
                    || matches!(
                        s.last_outcome,
                        Some(
                            RunOutcome::HandedOff
                                | RunOutcome::Interrupted
                                | RunOutcome::Failed
                                | RunOutcome::Retired
                        )
                    ))
            {
                let attempt = if s.last_outcome == Some(RunOutcome::Failed) {
                    rec.map_or(0, |r| r.dispatch_attempts).max(s.attempt).saturating_add(1)
                } else {
                    s.attempt.max(1)
                };
                return (s.principal.clone(), s.round.saturating_add(1).max(2), attempt, true);
            }
        }
    }
    let (principal, round, attempt) = compute_fresh_claim_identity(pool, task_id, rec);
    (principal, round, attempt, false)
}

fn build_planned_dispatch(
    cand: &Node,
    pool: &ResolvedRolePool,
    scopes: Vec<String>,
    model: Option<String>,
    ledger: &DispatchLedger,
) -> PlannedDispatch {
    let (worker_id, _, _, resumed) =
        compute_claim_identity(pool, &cand.id, ledger.tasks.get(&cand.id));
    PlannedDispatch {
        task_id: cand.id.clone(),
        worker_id,
        scopes,
        priority: task_priority(&cand.body),
        model,
        role: Some(pool.role.clone()),
        resumed,
    }
}

/// Resolves the claim-pool worker model for `task` using strict precedence:
/// `body.role_models[<role>]` > `wl:model:<id>` tag > `body.model` > `model_by_tag` >
/// `[roles.<worker_role>].model` > `pool.model` / `default_worker_model` > `[swarm].model` >
/// `[models].default`.
pub fn resolve_dispatch_model(task: &Node, cfg: &TaskDispatchConfig) -> Option<String> {
    let pools = cfg.resolved_pools();
    let default_role = opt_trimmed_str(Some(&cfg.default_worker_role))
        .unwrap_or("worker")
        .to_ascii_lowercase();
    if let Some(pool) =
        select_claim_pool(task, &pools, &default_role).or_else(|| default_claim_pool(&pools, &default_role))
    {
        return pool.resolve_model_for_node(task, cfg);
    }
    opt_trimmed_str(cfg.role_worker_model.as_deref())
        .or_else(|| opt_trimmed_str(cfg.default_worker_model.as_deref()))
        .or_else(|| opt_trimmed_str(cfg.swarm_model.as_deref()))
        .or_else(|| opt_trimmed_str(cfg.models_default_model.as_deref()))
        .map(str::to_string)
}

fn is_turn_budget_exhaustion_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("turn step cap reached") || lower.contains("compaction thrash guard tripped")
}

fn last_claim_budget_exhaustion<'a>(
    task: &'a Node,
    pool_role: &str,
    rec: Option<&'a TaskDispatchRecord>,
) -> Option<(Option<&'a str>, &'a str)> {
    if let Some(run) =
        rec.and_then(|r| r.runs.iter().rev().find(|run| run.role.eq_ignore_ascii_case(pool_role)))
    {
        if run.outcome != RunOutcome::Failed {
            return None;
        }
        if let Some(summary) = run.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return is_turn_budget_exhaustion_error(summary)
                .then_some((run.model.as_deref(), summary));
        }
    }
    let err = rec
        .filter(|r| r.consecutive_failures > 0)
        .and_then(|r| r.last_error.as_deref())
        .or_else(|| task.body.get("last_dispatch_error").and_then(Value::as_str))
        .map(str::trim)?;
    is_turn_budget_exhaustion_error(err).then_some((None, err))
}

fn task_has_review_changes(
    task_id: &str,
    rec: Option<&TaskDispatchRecord>,
    edges: &[Edge],
) -> bool {
    if let Some(r) = rec {
        if r.runs.iter().any(|run| run.outcome == RunOutcome::ChangesRequested)
            || r.role_slots.values().any(|s| s.last_outcome == Some(RunOutcome::ChangesRequested))
        {
            return true;
        }
    }
    edges.iter().any(|e| {
        e.kind == EDGE_REQUESTS_CHANGES && e.dst.strip_prefix("node:").unwrap_or(&e.dst) == task_id
    })
}

fn resolve_claim_model_for_dispatch(
    pool: &ResolvedRolePool,
    task: &Node,
    cfg: &TaskDispatchConfig,
    ledger: &DispatchLedger,
    cooled_models: &BTreeSet<String>,
    is_rework: bool,
) -> Option<String> {
    let primary = pool.resolve_model_for_node_with_rework(task, cfg, is_rework);
    if let Some((failed_model, _)) =
        last_claim_budget_exhaustion(task, &pool.role, ledger.tasks.get(&task.id))
    {
        if let Some(ref pinned) = primary {
            let same_model = failed_model.is_none_or(|m| m.trim().eq_ignore_ascii_case(pinned));
            if same_model {
                if let Some(fallback) = pool.effective_model(cfg).filter(|fb| {
                    !fb.eq_ignore_ascii_case(pinned)
                        && !cooled_models.contains(&fb.to_ascii_lowercase())
                }) {
                    return Some(fallback);
                }
            }
        }
    }
    primary
}

pub(crate) fn split_state_node_key(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("state:")?;
    if let Some(k) = rest.strip_prefix("store:").or_else(|| rest.strip_prefix("swarm:")) {
        return Some(k);
    }
    let after_kind = rest.strip_prefix("agent:").or_else(|| rest.strip_prefix("human:"))?;
    let (_, key) = after_kind.split_once(':')?;
    Some(key)
}

pub(crate) fn is_quota_state_node(id: &str) -> bool {
    QuotaScaleState::is_scale_node_id(id)
        || split_state_node_key(id).is_some_and(|k| {
            k.starts_with(STATE_QUOTA_MARK_PREFIX) || k.starts_with(STATE_QUOTA_CLEARED_PREFIX)
        })
}

pub(crate) fn pool_effective_quota_cap(
    scale: Option<&QuotaScaleState>,
    pool: &ResolvedRolePool,
    model: Option<&str>,
    node: Option<&Node>,
) -> EffectiveQuotaCap {
    let admission = if is_interactive_role_name(&pool.role) {
        QuotaAdmissionClass::Interactive
    } else {
        node.map_or(QuotaAdmissionClass::Background, classify_scope_node_admission)
    };
    if pool.is_custom_cmd() && !pool.has_explicit_model() {
        return EffectiveQuotaCap::unscaled(pool.max_concurrent, admission);
    }
    let Some(st) = scale else {
        return EffectiveQuotaCap::unscaled(pool.max_concurrent, admission);
    };
    let query = quota_scale_query_for_node(model, node);
    st.effective_cap(pool.max_concurrent, &query, admission)
}

fn record_pool_quota_scale_cap(
    out: &mut BTreeMap<String, EffectiveQuotaCap>,
    scale: &QuotaScaleState,
    pool: &ResolvedRolePool,
    cfg: &TaskDispatchConfig,
) {
    if pool.is_custom_cmd() && !pool.has_explicit_model() {
        return;
    }
    let base_class = if is_interactive_role_name(&pool.role) {
        QuotaAdmissionClass::Interactive
    } else {
        QuotaAdmissionClass::Background
    };
    let model = pool.effective_model(cfg);
    let eff = scale.effective_cap(
        pool.max_concurrent,
        &QuotaScaleQuery::for_model(model.as_deref()),
        base_class,
    );
    if eff.is_scaled() {
        out.insert(pool.role.clone(), eff);
    }
}

/// Collects lowercased model IDs with an active (unexpired, uncleared) shared `quota.mark.*`
/// cooldown across `state:{store,swarm,agent:*,human:*}:quota.mark.*` nodes.
pub fn active_model_cooldowns(nodes: &[Node], now_ms: i64) -> BTreeSet<String> {
    let now_u = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let mut marks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut cleared: BTreeMap<String, u64> = BTreeMap::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Some(sk) = split_state_node_key(&node.id) else {
            continue;
        };
        if let Some(target) = sk.strip_prefix(STATE_QUOTA_MARK_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            let until = node.body.get("until_ms").and_then(Value::as_u64).unwrap_or(0);
            if until <= now_u {
                continue;
            }
            let stamped = node
                .body
                .get("marked_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| u64::try_from(node.updated_at.max(0)).unwrap_or(0));
            let entry = marks.entry(target.to_ascii_lowercase()).or_insert((0, 0));
            entry.0 = entry.0.max(until);
            entry.1 = entry.1.max(stamped);
        } else if let Some(target) = sk.strip_prefix(STATE_QUOTA_CLEARED_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            if let Some(ts) = node
                .body
                .get("cleared_at_ms")
                .and_then(Value::as_u64)
                .or_else(|| node.body.as_u64())
                .or_else(|| u64::try_from(node.updated_at).ok().filter(|&v| v > 0))
            {
                let entry = cleared.entry(target.to_ascii_lowercase()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
    marks
        .into_iter()
        .filter(|(k, (_, stamped))| {
            cleared.get(k).is_none_or(|&clr| *stamped > 0 && clr < *stamped)
        })
        .map(|(k, _)| k)
        .collect()
}

fn extract_task_channel(task: &Node) -> Option<String> {
    let clean = |raw: &str| {
        let s = raw.trim().trim_start_matches('#').trim();
        (!s.is_empty()).then(|| s.to_string())
    };
    if let Some(ch) = task.body.get("channel").and_then(Value::as_str).and_then(clean) {
        return Some(ch);
    }
    task.tags.iter().find_map(|t| {
        let trimmed = t.trim();
        let rest = trimmed.strip_prefix("channel:").or_else(|| {
            (trimmed.len() > 8
                && trimmed.is_char_boundary(8)
                && trimmed[..8].eq_ignore_ascii_case("channel:"))
            .then(|| &trimmed[8..])
        })?;
        clean(rest)
    })
}

/// Forwards only explicit typed `scope:<pattern>` tags from a scope node onto a spawned
/// ephemeral worker so freeform search/filter tags and sibling node-kind/control tags never leak.
fn collect_forwarded_scope_tags(node: &Node) -> Vec<String> {
    let mut tags = Vec::new();
    for raw in &node.tags {
        let norm = raw.trim().to_ascii_lowercase();
        if let Some(rest) = norm.strip_prefix("scope:") {
            if normalize_scope_token(rest).is_some() && !tags.contains(&norm) {
                tags.push(norm);
            }
        }
    }
    tags
}

/// Pure, side-effect-free scheduling planner for one dispatcher tick.
pub fn plan_dispatch_cycle(
    now_ms: i64,
    cfg: &TaskDispatchConfig,
    nodes: &[Node],
    lock_index: &LockIndex,
    edges: &[Edge],
    running_workers: &HashSet<String>,
    ledger: &DispatchLedger,
) -> DispatchPlan {
    let mut plan = DispatchPlan::default();
    let node_map: HashMap<&str, &Node> =
        nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
    let claims_lock_ids: HashSet<&str> = edges
        .iter()
        .filter(|e| e.kind == EDGE_KIND_CLAIMS)
        .filter_map(|e| e.dst.strip_prefix("node:"))
        .collect();

    // Seed file-scope locks from non-expired `PathLocks` leases, live backed `lock` nodes, and
    // tasks currently in `in_progress`, `in_review`, or `approved`. Shared working trees
    // (`dev_workspace: None`) serialize every overlapping scope exclusively. When each worker is
    // provisioned an isolated `dev_workspace`, only `LockMode::Exclusive` leases/lock nodes hard
    // block; `LockMode::Shared` leases and active task scopes act as soft hints so disjoint tasks
    // dispatch first while overlapping tasks can fill remaining WIP slots.
    let pools = cfg.resolved_pools();
    let default_role = opt_trimmed_str(Some(&cfg.default_worker_role))
        .unwrap_or("worker")
        .to_ascii_lowercase();
    let primary_claim = default_claim_pool(&pools, &default_role);
    let claim_pool_count = pools
        .values()
        .filter(|p| p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim)
        .count();
    let isolated = primary_claim.map_or(cfg.dev_workspace.is_some(), ResolvedRolePool::is_isolated);
    let mut exclusive_scopes: Vec<String> = Vec::new();
    let mut soft_scopes: Vec<String> = Vec::new();
    let mut active_scope_holds = ScopeHoldTable::default();
    let mut active_lease_ids: HashSet<&str> = HashSet::new();
    for lease in &lock_index.leases {
        let ttl_live = lease.expires_at_ms <= 0 || lease.expires_at_ms > now_ms;
        let task_live = lease
            .task_id
            .as_deref()
            .is_none_or(|tid| {
                !is_pending_claim_resume(tid, running_workers, ledger)
                    && node_map.get(tid).copied().is_none_or(is_active_lock_task)
            });
        if ttl_live && task_live {
            active_lease_ids.insert(lease.lock_id.as_str());
            let target = if !isolated || lease.mode == LockMode::Exclusive {
                &mut exclusive_scopes
            } else {
                &mut soft_scopes
            };
            for p in &lease.paths {
                push_scope(target, p);
            }
        }
    }
    for n in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_LOCK)) {
        let has_backing =
            claims_lock_ids.contains(n.id.as_str()) || active_lease_ids.contains(n.id.as_str());
        let ttl_live = is_lock_ttl_live(&n.body, now_ms);
        let bound_tid = n.body.get("task_id").and_then(Value::as_str).map(str::trim);
        let task_live = match bound_tid {
            Some(tid) if !tid.is_empty() => {
                !is_pending_claim_resume(tid, running_workers, ledger)
                    && node_map.get(tid).copied().is_some_and(is_active_lock_task)
            }
            _ => !n.id.starts_with("lock-"),
        };
        if has_backing && ttl_live && task_live {
            let target = if !isolated || lock_mode_of(&n.body) == LockMode::Exclusive {
                &mut exclusive_scopes
            } else {
                &mut soft_scopes
            };
            if let Some(arr) = n.body.get("paths").and_then(Value::as_array) {
                for p in arr.iter().filter_map(Value::as_str) {
                    push_scope(target, p);
                }
            }
        } else if n.id.starts_with("lock-") || !ttl_live || !task_live {
            plan.orphan_locks.push(n.id.clone());
        }
    }

    let container_ids = container_task_ids(edges, &node_map);
    let paused_by_amend = tasks_paused_by_active_amend(nodes, edges);
    let mut todo_candidates: Vec<&Node> = Vec::new();
    let mut promo_candidates: Vec<&Node> = Vec::new();
    let mut claim_active_by_role: BTreeMap<String, usize> = BTreeMap::new();

    for node in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
        let st = status_of(&node.tags, &node.body).unwrap_or_else(|| "todo".into());
        let eligible = task_is_dispatch_eligible(node, cfg, &container_ids, &st);
        let retry_ready = ledger
            .tasks
            .get(&node.id)
            .and_then(|r| r.next_retry_at_ms)
            .is_none_or(|until| now_ms >= until);
        match st.as_str() {
            "in_progress" | "in_review" => {
                if st == "in_progress"
                    && !task_has_live_claim_worker(node, running_workers, ledger)
                    && (task_needs_redispatch(&node.body)
                        || is_pending_claim_resume(&node.id, running_workers, ledger))
                {
                    if eligible
                        && !task_is_parked(node, ledger)
                        && !task_has_human_wait(node)
                        && !has_tag(&node.tags, crate::dedup::TAG_SUPERSEDED)
                        && retry_ready
                    {
                        todo_candidates.push(node);
                    }
                    continue;
                }
                if !eligible {
                    continue;
                }
                plan.active_in_flight += 1;
                if let Some(cpool) = select_claim_pool(node, &pools, &default_role) {
                    *claim_active_by_role.entry(cpool.role.clone()).or_insert(0) += 1;
                }
                let node_scopes = extract_task_file_scopes(node);
                let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
                for s in &node_scopes {
                    push_scope(target, s);
                }
                if isolated
                    && !task_is_parked(node, ledger)
                    && !has_tag(&node.tags, crate::dedup::TAG_SUPERSEDED)
                    && cfg.scope_hold_policy.holds_status(&st, false)
                {
                    active_scope_holds.record(&node.id, &st, &node_scopes);
                }
                if st == "in_progress"
                    && node.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
                {
                    if let Some(worker) = node
                        .body
                        .get("dispatched_worker")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !running_workers.contains(worker)
                            && !is_awaiting_tool_access_claim(&node.id, worker, ledger)
                        {
                            plan.stale_failures.push(StaleWorkerFailure {
                                task_id: node.id.clone(),
                                worker_id: worker.to_string(),
                            });
                        }
                    }
                }
                if cfg.auto_promote_approved
                    && !cfg.require_review_approval
                    && st == "in_review"
                    && !task_is_parked(node, ledger)
                    && task_promotion_allowed(node, cfg, ledger)
                    && retry_ready
                {
                    promo_candidates.push(node);
                }
            }
            "approved" => {
                if !eligible {
                    continue;
                }
                let node_scopes = extract_task_file_scopes(node);
                let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
                for s in &node_scopes {
                    push_scope(target, s);
                }
                let has_submitted = task_effective_submitted_cl(node, ledger).is_some()
                    || task_has_submitted_change(&node.body);
                if isolated
                    && !task_is_parked(node, ledger)
                    && !has_tag(&node.tags, crate::dedup::TAG_SUPERSEDED)
                    && cfg.scope_hold_policy.holds_status("approved", has_submitted)
                {
                    active_scope_holds.record(&node.id, "approved", &node_scopes);
                }
                let terminal_close_ready = task_effective_submitted_cl(node, ledger).is_none()
                    && task_terminal_done_resolution(&node.body)
                        .is_some_and(|res| !task_has_already_shipped_pending_conflict(node, res));
                if cfg.auto_promote_approved
                    && (!task_is_parked(node, ledger) || terminal_close_ready)
                    && task_promotion_allowed(node, cfg, ledger)
                    && (retry_ready || terminal_close_ready)
                {
                    promo_candidates.push(node);
                }
            }
            "todo"
                if eligible
                    && !task_is_parked(node, ledger)
                    && !task_has_human_wait(node)
                    && !task_has_live_claim_worker(node, running_workers, ledger)
                    && !has_tag(&node.tags, crate::dedup::TAG_SUPERSEDED)
                    && retry_ready =>
            {
                todo_candidates.push(node);
            }
            _ => {}
        }
    }

    promo_candidates.sort_by(|a, b| {
        (task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
            task_priority(&b.body),
            task_created_ms(b),
            b.id.as_str(),
        ))
    });
    plan.promotions = promo_candidates.into_iter().cloned().collect();

    if ledger.is_externally_paused() {
        return plan;
    }
    if ledger.is_canary_circuit_open() {
        todo_candidates.retain(|n| task_is_p0(n));
    }

    let quota_scale = QuotaScaleState::from_nodes_filtered(
        nodes,
        !cfg.quota_scale_disabled,
        &cfg.disabled_quota_overlays,
    );
    if let Some(ref scale) = quota_scale {
        for pool in pools.values() {
            if pool.lifecycle.is_ephemeral() && pool.binding == PoolBinding::TaskClaim {
                record_pool_quota_scale_cap(&mut plan.quota_scale_caps, scale, pool, cfg);
            }
        }
    }

    let cooled_models = active_model_cooldowns(nodes, now_ms);
    let scale_active = !plan.quota_scale_caps.is_empty()
        || quota_scale.as_ref().is_some_and(|scale| {
            todo_candidates.iter().any(|cand| {
                select_claim_pool(cand, &pools, &default_role).is_some_and(|pool| {
                    let is_rework =
                        task_has_review_changes(&cand.id, ledger.tasks.get(&cand.id), edges);
                    let model = resolve_claim_model_for_dispatch(
                        pool,
                        cand,
                        cfg,
                        ledger,
                        &cooled_models,
                        is_rework,
                    );
                    pool_effective_quota_cap(Some(scale), pool, model.as_deref(), Some(cand))
                        .is_scaled()
                })
            })
        });
    todo_candidates.sort_by(|a, b| {
        let adm_a = if scale_active {
            classify_admission_class(&a.tags, &a.body)
        } else {
            QuotaAdmissionClass::Background
        };
        let adm_b = if scale_active {
            classify_admission_class(&b.tags, &b.body)
        } else {
            QuotaAdmissionClass::Background
        };
        (adm_a, task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
            adm_b,
            task_priority(&b.body),
            task_created_ms(b),
            b.id.as_str(),
        ))
    });

    let pool_ctrl = role_pool_control_from_nodes(nodes);
    let mut soft_overlap_candidates: Vec<(&Node, &ResolvedRolePool, Vec<String>, Option<String>)> =
        Vec::new();
    let mut planned_by_role: BTreeMap<String, usize> = BTreeMap::new();
    let at_claim_cap = |pool: &ResolvedRolePool,
                        cand: &Node,
                        model: Option<&str>,
                        total_planned: usize,
                        planned_map: &BTreeMap<String, usize>| {
        let eff = pool_effective_quota_cap(quota_scale.as_ref(), pool, model, Some(cand));
        let occupied = if claim_pool_count <= 1 {
            plan.active_in_flight + total_planned
        } else {
            let active = claim_active_by_role.get(&pool.role).copied().unwrap_or(0);
            let planned = planned_map.get(&pool.role).copied().unwrap_or(0);
            active + planned
        };
        (occupied >= eff.effective_cap, eff)
    };

    for cand in todo_candidates {
        let Some(claim_pool) = select_claim_pool(cand, &pools, &default_role) else {
            continue;
        };
        if pool_ctrl.blocks_pool(claim_pool) {
            continue;
        }
        if has_incomplete_deps(&cand.id, edges, &node_map)
            || paused_by_amend.contains(cand.id.as_str())
        {
            plan.deferred_blocked.push(cand.id.clone());
            continue;
        }
        let is_rework = task_has_review_changes(&cand.id, ledger.tasks.get(&cand.id), edges);
        let model = resolve_claim_model_for_dispatch(
            claim_pool,
            cand,
            cfg,
            ledger,
            &cooled_models,
            is_rework,
        );
        if model.as_deref().is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase())) {
            plan.deferred_cooldown.push(cand.id.clone());
            continue;
        }
        let scopes = extract_task_file_scopes(cand);
        if scopes_overlap(&scopes, &exclusive_scopes) {
            plan.deferred_lock_conflicts.push(cand.id.clone());
            continue;
        }
        if isolated {
            if let Some(conflict) = active_scope_holds.find_conflict(&cand.id, &scopes) {
                plan.deferred_lock_conflicts.push(cand.id.clone());
                plan.deferred_scope_conflicts.push(conflict);
                continue;
            }
        }
        if isolated && scopes_overlap(&scopes, &soft_scopes) {
            soft_overlap_candidates.push((cand, claim_pool, scopes, model));
            continue;
        }
        let (capped, eff) = at_claim_cap(
            claim_pool,
            cand,
            model.as_deref(),
            plan.dispatches.len(),
            &planned_by_role,
        );
        if eff.is_scaled() {
            plan.quota_scale_caps.entry(claim_pool.role.clone()).or_insert(eff);
        }
        if capped {
            plan.deferred_wip_cap.push(cand.id.clone());
            continue;
        }
        let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
        for s in &scopes {
            push_scope(target, s);
        }
        if isolated && cfg.scope_hold_policy.holds_status("in_progress", false) {
            active_scope_holds.record(&cand.id, "in_progress", &scopes);
        }
        *planned_by_role.entry(claim_pool.role.clone()).or_insert(0) += 1;
        plan.dispatches.push(build_planned_dispatch(cand, claim_pool, scopes, model, ledger));
    }

    for (cand, claim_pool, scopes, model) in soft_overlap_candidates {
        if isolated {
            if let Some(conflict) = active_scope_holds.find_conflict(&cand.id, &scopes) {
                plan.deferred_lock_conflicts.push(cand.id.clone());
                plan.deferred_scope_conflicts.push(conflict);
                continue;
            }
        }
        let (capped, eff) = at_claim_cap(
            claim_pool,
            cand,
            model.as_deref(),
            plan.dispatches.len(),
            &planned_by_role,
        );
        if eff.is_scaled() {
            plan.quota_scale_caps.entry(claim_pool.role.clone()).or_insert(eff);
        }
        if capped {
            plan.deferred_lock_conflicts.push(cand.id.clone());
            continue;
        }
        if isolated && cfg.scope_hold_policy.holds_status("in_progress", false) {
            active_scope_holds.record(&cand.id, "in_progress", &scopes);
        }
        *planned_by_role.entry(claim_pool.role.clone()).or_insert(0) += 1;
        plan.dispatches.push(build_planned_dispatch(cand, claim_pool, scopes, model, ledger));
    }

    plan
}

pub(crate) fn replace_status_tag(tags: &[String], next_status: &str) -> Vec<String> {
    let mut out: Vec<String> = tags
        .iter()
        .filter(|t| !t.trim().to_ascii_lowercase().starts_with("status:"))
        .cloned()
        .collect();
    out.push(format!("status:{next_status}"));
    normalize_tags(&out).unwrap_or(out)
}

struct RetryContext<'a> {
    attempt: u32,
    pending_cl: Option<&'a str>,
    workspace_id: Option<&'a str>,
    workspace_path: Option<&'a str>,
    reused_workspace: bool,
    last_error: Option<&'a str>,
}

fn format_worker_prompt(
    task: &Node,
    worker_id: &str,
    scopes: &[String],
    require_review_approval: bool,
    retry: &RetryContext<'_>,
) -> String {
    let title = task.body.get("title").and_then(Value::as_str).unwrap_or(&task.id);
    let desc = task.body.get("description").and_then(Value::as_str).unwrap_or("");
    let acc = task
        .body
        .get("acceptance")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let retry_section = if retry.attempt > 1
        || retry.pending_cl.is_some()
        || retry.workspace_path.is_some()
        || retry.last_error.is_some()
    {
        let mut lines = vec![format!(
            "Prior Attempt Context (attempt {} — resume existing work; do NOT start from scratch or upload a duplicate change):",
            retry.attempt
        )];
        if let Some(cl) = retry.pending_cl {
            lines.push(format!(
                "- Existing pending_change: `{cl}` (inspect, rebase/update, and keep this `pending_change` on `{}` instead of creating a duplicate).",
                task.id
            ));
        }
        if retry.workspace_id.is_some() || retry.workspace_path.is_some() {
            let ws_label = match (retry.workspace_id, retry.workspace_path) {
                (Some(id), Some(path)) => format!("`{id}` at `{path}`"),
                (Some(id), None) => format!("`{id}`"),
                (None, Some(path)) => format!("`{path}`"),
                (None, None) => String::new(),
            };
            let reuse_note = if retry.reused_workspace {
                " (reused as your active `cwd`)"
            } else {
                ""
            };
            lines.push(format!("- Prior workspace: {ws_label}{reuse_note}."));
        }
        if let Some(err) = retry.last_error {
            lines.push(format!("- Previous failure / submit error: {err}"));
            if is_turn_budget_exhaustion_error(err) {
                lines.push(
                    "- Step-budget recovery: prior attempt exhausted its turn/compaction budget before finishing. \
                     Inspect existing workspace changes first, read only targeted line ranges instead of bulk-scanning files, \
                     apply incremental edits early, and upload/record `pending_change` before long verification runs."
                        .to_string(),
                );
            }
        }
        format!("{}\n\n", lines.join("\n"))
    } else {
        String::new()
    };
    let record_note = format!(
        "Record your uploaded change via `task_update(task_id=\"{id}\", pending_change=\"<change>\")` as soon as you upload a draft so retries resume it. \
         If you verify that no code change is needed (0-diff / already shipped), pass `resolution=\"{RESOLUTION_ALREADY_SHIPPED}\"` (with no `pending_change`) instead.",
        id = task.id
    );
    let handoff = if require_review_approval {
        format!(
            "When implementation and verification pass:\n\
             1. {record_note}\n\
             2. Transition `{}` to `status:in_review` with `pending_change` (or `resolution=\"{RESOLUTION_ALREADY_SHIPPED}\"` for verified 0-diff) — do NOT mark `status:approved` or `status:done` yourself.\n\
             3. Attach a review report and notify reviewers (`role:reviewer`) so `task_review(verdict=\"approve\")` transitions `{}` to `status:approved` (NEVER directly to `status:done`) and `TaskDispatcher` runs submit, canary verification, and LKG promotion before marking `status:done`.",
            task.id, task.id
        )
    } else {
        format!(
            "When implementation and verification pass:\n\
             1. {record_note}\n\
             2. Transition `{}` to `status:in_review` (do NOT mark `status:done` yourself) so `TaskDispatcher` runs submit, canary verification, and LKG promotion before marking `status:done`.",
            task.id
        )
    };
    format!(
        "Execute Impromptu task `{}` inside your isolated `dev` sandbox.\n\
         Title: {title}\n\
         Worker principal: {worker_id}\n\
         Allowed file scopes: {}\n\n\
         {retry_section}\
         Description:\n{desc}\n\n\
         Acceptance Criteria:\n{acc}\n\n\
         {NETWORK_ESCALATION_GUIDANCE}\n\n\
         {handoff}",
        task.id,
        scopes.join(", "),
    )
}

/// Canonical Store control node IDs checked for an external pause override (`{"paused": true}`)
/// or one-shot internal circuit reset (`{"paused": false, "reset_circuit": true}`), prioritizing
/// [`POLICY_TASK_DISPATCH_PAUSE`] ahead of legacy `state:*:swarm.task_dispatch.pause` nodes.
pub fn external_pause_state_ids(dispatcher_principal: &str) -> Vec<String> {
    external_pause_state_ids_with_mode(dispatcher_principal, false)
}

/// Mode-aware variant of [`external_pause_state_ids`]: omits legacy `state:human:owner:*` on
/// `MultiUser` Stores while preserving `SingleUser` transition fallback.
pub fn external_pause_state_ids_with_mode(
    dispatcher_principal: &str,
    multi_user: bool,
) -> Vec<String> {
    let mut ids = vec![POLICY_TASK_DISPATCH_PAUSE.to_string()];
    if !multi_user {
        if let Ok(sid) = format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE) {
            ids.push(sid);
        }
    }
    if let Ok(sid) = format_state_node_id(dispatcher_principal, STATE_TASK_DISPATCH_PAUSE) {
        if !ids.contains(&sid)
            && (!multi_user || !dispatcher_principal.trim().eq_ignore_ascii_case("human:owner"))
        {
            ids.push(sid);
        }
    }
    ids
}

/// Returns the active external pause control node IDs for `store`, omitting legacy
/// `state:human:owner:*` when `store.is_multi_user()` is true or when
/// [`POLICY_TASK_DISPATCH_PAUSE`] is already materialized and live.
pub(crate) fn effective_external_pause_ids(
    store: &Store,
    dispatcher_principal: &str,
) -> Result<Vec<String>, String> {
    let has_policy = store
        .node_get(POLICY_TASK_DISPATCH_PAUSE)?
        .is_some_and(|n| !n.deleted);
    let mut ids = external_pause_state_ids_with_mode(dispatcher_principal, store.is_multi_user()?);
    if has_policy {
        if let Ok(legacy_owner) = format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE) {
            ids.retain(|id| id != &legacy_owner);
        }
    }
    Ok(ids)
}

type PoolModelEntry = (Option<String>, Option<String>, BTreeMap<String, String>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct DispatchModelConfig {
    enabled: bool,
    default_worker_model: Option<String>,
    model_by_tag: BTreeMap<String, String>,
    role_worker_model: Option<String>,
    swarm_model: Option<String>,
    models_default_model: Option<String>,
    pool_models: BTreeMap<String, PoolModelEntry>,
    review_fast_track: ReviewFastTrackConfig,
    dag_reconcile: DagReconcileConfig,
    scope_hold_policy: ScopeHoldPolicy,
    quota_scale_disabled: bool,
    disabled_quota_overlays: BTreeSet<String>,
}

impl DispatchModelConfig {
    fn from_cfg(cfg: &TaskDispatchConfig) -> Self {
        let pool_models = cfg
            .pools
            .iter()
            .map(|(role, p)| {
                (
                    role.to_ascii_lowercase(),
                    (p.model.clone(), p.role_model.clone(), p.model_by_tag.clone()),
                )
            })
            .collect();
        Self {
            enabled: cfg.enabled,
            default_worker_model: cfg.default_worker_model.clone(),
            model_by_tag: cfg.model_by_tag.clone(),
            role_worker_model: cfg.role_worker_model.clone(),
            swarm_model: cfg.swarm_model.clone(),
            models_default_model: cfg.models_default_model.clone(),
            pool_models,
            review_fast_track: cfg.review_fast_track.clone(),
            dag_reconcile: cfg.dag_reconcile.clone(),
            scope_hold_policy: cfg.scope_hold_policy,
            quota_scale_disabled: cfg.quota_scale_disabled,
            disabled_quota_overlays: cfg.disabled_quota_overlays.clone(),
        }
    }

    fn apply_to(&self, cfg: &mut TaskDispatchConfig, removed_pools: &BTreeSet<String>, disk_disabled: bool) {
        if disk_disabled {
            cfg.enabled = false;
        }
        cfg.default_worker_model = self.default_worker_model.clone();
        cfg.model_by_tag = self.model_by_tag.clone();
        cfg.role_worker_model = self.role_worker_model.clone();
        cfg.swarm_model = self.swarm_model.clone();
        cfg.models_default_model = self.models_default_model.clone();
        cfg.review_fast_track = self.review_fast_track.clone();
        cfg.dag_reconcile = self.dag_reconcile.clone();
        cfg.scope_hold_policy = self.scope_hold_policy;
        cfg.quota_scale_disabled = self.quota_scale_disabled;
        cfg.disabled_quota_overlays = self.disabled_quota_overlays.clone();
        if !removed_pools.is_empty() {
            cfg.pools.retain(|role, _| !removed_pools.contains(&role.to_ascii_lowercase()));
        }
        for (role, pool) in &mut cfg.pools {
            if let Some((m, rm, by_tag)) = self.pool_models.get(&role.to_ascii_lowercase()) {
                pool.model = m.clone();
                pool.role_model = rm.clone();
                pool.model_by_tag = by_tag.clone();
            }
        }
    }
}

struct ModelReloadState {
    models: DispatchModelConfig,
    last_seen_bytes: Option<Vec<u8>>,
    last_valid_bytes: Option<Vec<u8>>,
    last_error: Option<String>,
    removed_pools: BTreeSet<String>,
    disk_disabled: bool,
}

impl ModelReloadState {
    fn warn_once(&mut self, cp: &Path, err: String) {
        if self.last_error.as_deref() != Some(err.as_str()) {
            eprintln!(
                "[task_dispatch] warning: ignoring invalid config reload from {}: {err}; keeping last valid worker model config",
                cp.display()
            );
            self.last_error = Some(err);
        }
    }
}

type FastTrackIneligibleCache = Arc<std::sync::Mutex<HashMap<String, (u64, String, usize, usize)>>>;

/// Host-side watcher & bounded dispatcher for Store `task` nodes.
#[derive(Clone)]
pub struct TaskDispatcher {
    store: Store,
    spawn: SpawnHandle,
    cfg: TaskDispatchConfig,
    config_path: Option<PathBuf>,
    model_reload: Arc<std::sync::Mutex<ModelReloadState>>,
    diff_provider: OptionalDiffProvider,
    resource_probe: Arc<dyn ResourceProbe>,
    dag_reconcile: Arc<std::sync::Mutex<DagReconcileState>>,
    fast_track_ineligible: FastTrackIneligibleCache,
    boot_token: String,
    effective_promotion_rev: Option<String>,
    ledger_lock: Arc<std::sync::Mutex<()>>,
    gc_cooldown_until: Arc<std::sync::Mutex<HashMap<String, (i64, u32)>>>,
    last_gc_at_ms: Arc<std::sync::Mutex<Option<i64>>>,
    bg_gc_in_flight: Arc<std::sync::atomic::AtomicBool>,
    bg_wake: Arc<tokio::sync::Notify>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
}

fn current_exe_upgrade_fingerprint() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(exe).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("{}:{}:{mtime_ns}", env!("CARGO_PKG_VERSION"), meta.len()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Dispatch,
    Submit,
}

impl FailureKind {
    const fn stage_name(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Submit => "submit",
        }
    }
}

fn clear_held_canary_backoffs(ledger: &mut DispatchLedger) {
    for rec in ledger.tasks.values_mut() {
        if !rec.parked
            && ((rec.submitted_cl.is_some() && rec.pending_cl.is_none())
                || rec.canary_failures > 0
                || (rec.consecutive_failures == 0 && rec.last_error.is_none()))
        {
            rec.next_retry_at_ms = None;
        }
    }
}

struct TaskFailure<'a> {
    now_ms: i64,
    task_id: &'a str,
    reason: &'a str,
    kind: FailureKind,
    apply_backoff: bool,
    release_lock: bool,
    best_effort_node_update: bool,
}

pub(crate) fn preserve_node_owner(node: &Node, fallback: &Caller) -> String {
    let trimmed = node.owner.trim();
    if trimmed.is_empty() {
        fallback.principal.clone()
    } else {
        trimmed.to_string()
    }
}

type GraphSnapshot = (Vec<Node>, Vec<Edge>, LockIndex, HashSet<String>);

struct ReconcileCtx<'a> {
    caller: &'a Caller,
    cfg: &'a TaskDispatchConfig,
    pools: &'a BTreeMap<String, ResolvedRolePool>,
    ledger: &'a mut DispatchLedger,
    running_workers: &'a mut HashSet<String>,
    supervisor_restarted: bool,
    now_ms: i64,
    report: &'a mut DispatchSweepReport,
    released_resume_locks: &'a mut Vec<String>,
    cancelled_stops: &'a mut Vec<(String, Option<u32>, Option<String>, bool)>,
}

enum CheckpointDecision {
    None { rejected: bool },
    Resume { ckpt: Box<PauseCheckpoint>, next_streak: u32 },
    Exhausted(String),
}

struct SlotFailureCtx<'a> {
    caller: &'a Caller,
    escalation_target: &'a str,
    scope_kind: PoolScope,
    scope_id: &'a str,
    max_failures: u32,
    reason: &'a str,
    backoff_ms: Option<i64>,
    now_ms: i64,
}

struct GoalRetireCtx<'a> {
    caller: &'a Caller,
    escalation_target: &'a str,
    goal_id: &'a str,
    goal_node: Option<&'a Node>,
    cur_status: Option<&'a str>,
    is_terminal: bool,
    had_error: bool,
    err_msg: Option<String>,
    state_dir: Option<&'a Path>,
    now_ms: i64,
}

struct RoleSlotDispatchReq<'a> {
    caller: &'a Caller,
    cfg: &'a TaskDispatchConfig,
    pool: &'a ResolvedRolePool,
    scope_kind: PoolScope,
    scope_id: &'a str,
    scope_node: Option<&'a Node>,
    seat: u32,
    total_seats: u32,
    trigger_seq: u64,
    model: Option<String>,
    forbidden_actors: &'a BTreeSet<String>,
    spawn_state_dir: Option<&'a Path>,
    orphan_rewake_key: Option<&'a str>,
    now_ms: i64,
}

struct OrphanEscalationCtx<'a> {
    caller: &'a Caller,
    escalation_target: &'a str,
    role: &'a str,
    task_id: &'a str,
    seat: u32,
    rev_key: &'a str,
    attempts: u32,
}

struct TaskReviewContext {
    pinned_standing: usize,
    approvers: BTreeMap<String, i64>,
    changes_by: BTreeMap<String, i64>,
    forbidden: BTreeSet<String>,
}

struct ReviewSeatCheck<'a> {
    slot: Option<&'a RoleSlotState>,
    running: &'a HashSet<String>,
    review_ctx: &'a TaskReviewContext,
    desired_approvals: usize,
    has_live_review_process: bool,
    task_updated_ms: i64,
    rev_key: &'a str,
    now_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewSeatDecision {
    Skip,
    Dispatch { orphan_rewake: bool },
    EscalateOrphanCap { attempts: u32 },
}

fn decide_review_seat_dispatch(chk: &ReviewSeatCheck<'_>) -> ReviewSeatDecision {
    let Some(s) = chk.slot else {
        return ReviewSeatDecision::Dispatch { orphan_rewake: false };
    };
    if s.active
        || chk.running.contains(&s.principal)
        || s.parked
        || s.next_retry_at_ms.is_some_and(|t| chk.now_ms < t)
    {
        return ReviewSeatDecision::Skip;
    }
    if s.pending_resume {
        return ReviewSeatDecision::Dispatch { orphan_rewake: false };
    }
    let actor_id = norm_actor_id(&s.principal);
    let last_activity_ms = chk
        .task_updated_ms
        .max(s.dispatched_at_ms.unwrap_or(0))
        .max(s.completed_at_ms.unwrap_or(0));
    let past_grace = chk.now_ms.saturating_sub(last_activity_ms) >= DEFAULT_ORPHAN_REVIEW_GRACE_MS;
    let same_rev_orphan_attempts =
        if s.orphan_rewake_key.as_deref() == Some(chk.rev_key) { s.orphan_rewakes } else { 0 };
    let orphan_decision = || {
        if chk.has_live_review_process || !past_grace {
            ReviewSeatDecision::Skip
        } else if same_rev_orphan_attempts >= DEFAULT_MAX_ORPHAN_REVIEW_REWAKES {
            ReviewSeatDecision::EscalateOrphanCap { attempts: same_rev_orphan_attempts }
        } else {
            ReviewSeatDecision::Dispatch { orphan_rewake: true }
        }
    };

    if let Some(&approved_at) = chk.review_ctx.approvers.get(&actor_id) {
        // If every required approval is present with no outstanding changes yet the task is still
        // `in_review` and this approval predates `task_updated_ms` (e.g. a post-rebase re-entry
        // whose `in_progress` transition fell outside the bounded event window), recover it as an
        // orphan after the grace window.
        let stale_quorum = chk.review_ctx.approvers.len() >= chk.desired_approvals
            && chk.review_ctx.changes_by.is_empty()
            && approved_at < chk.task_updated_ms;
        return if stale_quorum { orphan_decision() } else { ReviewSeatDecision::Skip };
    }

    if same_rev_orphan_attempts > 0
        && matches!(s.last_outcome, Some(RunOutcome::Failed | RunOutcome::Interrupted))
    {
        return orphan_decision();
    }
    if matches!(
        s.last_outcome,
        Some(RunOutcome::Failed | RunOutcome::Interrupted | RunOutcome::Approved)
    ) {
        return ReviewSeatDecision::Dispatch { orphan_rewake: false };
    }

    let approvals_fulfilled_fresh = chk.review_ctx.approvers.len() >= chk.desired_approvals
        && chk.review_ctx.changes_by.is_empty()
        && chk.review_ctx.approvers.values().all(|&ts| ts >= chk.task_updated_ms);
    if approvals_fulfilled_fresh {
        return ReviewSeatDecision::Skip;
    }
    if s.last_outcome == Some(RunOutcome::ChangesRequested)
        && chk.review_ctx.changes_by.get(&actor_id).is_some_and(|&ts| ts >= chk.task_updated_ms)
    {
        return ReviewSeatDecision::Skip;
    }
    orphan_decision()
}

const MAX_RECONCILE_EVENTS: usize = 8_192;
const EVENT_SCAN_BATCH: usize = 512;

fn role_wake_key(role: &str, scope_kind: PoolScope, scope_id: &str) -> String {
    format!("{}\n{}\n{}", role.trim().to_ascii_lowercase(), scope_kind.as_str(), scope_id.trim())
}

fn parse_role_wake_key(key: &str) -> Option<(&str, PoolScope, &str)> {
    let mut parts = key.splitn(3, '\n');
    let role = parts.next()?;
    let scope_kind = match parts.next()? {
        "task" => PoolScope::Task,
        "thread" => PoolScope::Thread,
        "goal" => PoolScope::Goal,
        _ => return None,
    };
    let scope_id = parts.next()?;
    (!role.is_empty() && !scope_id.is_empty()).then_some((role, scope_kind, scope_id))
}

fn norm_actor_id(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("human:") || t.starts_with("agent:") {
        t.to_string()
    } else {
        canonical_actor_id(t).unwrap_or_else(|_| t.to_string())
    }
}

fn event_has_in_review_status(ev: &StoreEvent) -> bool {
    if !matches!(ev.kind.as_str(), "node.put" | "node.tags_added") {
        return false;
    }
    let tag_key = if ev.kind == "node.tags_added" { "delta" } else { "tags" };
    if ev
        .payload
        .get(tag_key)
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .any(|t| t.trim().eq_ignore_ascii_case(TAG_STATUS_IN_REVIEW))
        })
    {
        return true;
    }
    ev.payload
        .get("body")
        .and_then(|b| b.get("status"))
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("in_review"))
}

fn tags_have_only_non_in_review_status(tags: &[Value]) -> Option<bool> {
    let mut saw_status = false;
    for tag in tags.iter().filter_map(Value::as_str) {
        let t = tag.trim();
        if t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:")) {
            if t.eq_ignore_ascii_case(TAG_STATUS_IN_REVIEW) {
                return Some(false);
            }
            saw_status = true;
        }
    }
    saw_status.then_some(true)
}

fn event_has_non_in_review_status(ev: &StoreEvent) -> bool {
    if !matches!(ev.kind.as_str(), "node.put" | "node.tags_added") {
        return false;
    }
    if ev.kind == "node.tags_added" {
        if let Some(res) = ev
            .payload
            .get("delta")
            .and_then(Value::as_array)
            .and_then(|d| tags_have_only_non_in_review_status(d))
        {
            return res;
        }
    }
    if let Some(res) = ev
        .payload
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|t| tags_have_only_non_in_review_status(t))
    {
        return res;
    }
    ev.payload
        .get("status")
        .or_else(|| ev.payload.get("body").and_then(|b| b.get("status")))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("in_review"))
}

fn find_verdict_in_events(
    events: &[StoreEvent],
    task_id: &str,
    principal: &str,
    after_seq: u64,
) -> Option<(RunOutcome, u64)> {
    let want = norm_actor_id(principal);
    let mut latest = None;
    for ev in events {
        if ev.seq <= after_seq || ev.kind != "edge.put" {
            continue;
        }
        let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
        let outcome = match kind {
            EDGE_APPROVES => RunOutcome::Approved,
            EDGE_REQUESTS_CHANGES => RunOutcome::ChangesRequested,
            _ => continue,
        };
        let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
        if dst.strip_prefix("node:").unwrap_or(dst) != task_id {
            continue;
        }
        let src = ev.payload.get("src").and_then(Value::as_str).unwrap_or("");
        if norm_actor_id(src) == want {
            latest = Some((outcome, ev.seq));
        }
    }
    latest
}

fn has_changes_requested_in_events(events: &[StoreEvent], task_id: &str, after_seq: u64) -> bool {
    events.iter().any(|ev| {
        if ev.seq <= after_seq {
            return false;
        }
        if ev.kind == EVENT_REVIEW_CHANGES_REQUESTED {
            return ev.target.strip_prefix("node:").unwrap_or(&ev.target) == task_id;
        }
        if ev.kind == "edge.put"
            && ev.payload.get("kind").and_then(Value::as_str) == Some(EDGE_REQUESTS_CHANGES)
        {
            let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
            return dst.strip_prefix("node:").unwrap_or(dst) == task_id;
        }
        false
    })
}

fn has_in_review_after_seq(events: &[StoreEvent], task_id: &str, after_seq: u64) -> bool {
    events.iter().any(|ev| {
        ev.seq > after_seq
            && ev.target.strip_prefix("node:").unwrap_or(&ev.target) == task_id
            && event_has_in_review_status(ev)
    })
}

fn has_non_in_review_status_after_seq(
    events: &[StoreEvent],
    task_id: &str,
    after_seq: u64,
) -> bool {
    events.iter().any(|ev| {
        ev.seq > after_seq
            && ev.target.strip_prefix("node:").unwrap_or(&ev.target) == task_id
            && event_has_non_in_review_status(ev)
    })
}

/// Fetches `ids` in `MAX_SNAPSHOT_READS`-sized `StoreRead::Snapshot` batches.
fn fetch_nodes_batched(
    store: &Store,
    ids: &[String],
) -> Result<HashMap<String, Option<Node>>, String> {
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let snap = store.read_snapshot(reads)?;
        if snap.results.len() != chunk.len() {
            return Err(format!(
                "batched node lookup returned {} results for {} ids",
                snap.results.len(),
                chunk.len()
            ));
        }
        for (id, item) in chunk.iter().zip(snap.results) {
            let StoreReadResult::Node(node) = item else {
                return Err(format!("unexpected non-node snapshot entry for '{id}'"));
            };
            out.insert(id.clone(), node);
        }
    }
    Ok(out)
}

/// Best-effort variant of [`fetch_nodes_batched`] that falls back to per-id `node_get` only for
/// chunks whose snapshot read fails, preserving per-id error reporting.
fn fetch_nodes_batched_best_effort(
    store: &Store,
    ids: &[String],
) -> HashMap<String, Result<Option<Node>, String>> {
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        match fetch_nodes_batched(store, chunk) {
            Ok(map) => out.extend(map.into_iter().map(|(k, v)| (k, Ok(v)))),
            Err(_) => {
                for id in chunk {
                    out.insert(id.clone(), store.node_get(id));
                }
            }
        }
    }
    out
}

/// Waits until `sub` reports a notification past `cursor`, `fallback` elapses, or `sub` closes
/// (clearing `sub` to `None` so subsequent iterations fall back to bounded polling instead of
/// spinning on a closed channel).
pub(crate) async fn wait_for_store_wake(
    sub: &mut Option<StoreSubscription>,
    cursor: u64,
    fallback: Duration,
) {
    let deadline = tokio::time::Instant::now() + fallback;
    loop {
        let Some(rx) = sub.as_mut() else {
            tokio::time::sleep_until(deadline).await;
            return;
        };
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return,
            note = rx.recv() => match note {
                Some(n) if n.head_seq == 0 || n.head_seq > cursor => return,
                Some(_) => {}
                None => {
                    *sub = None;
                    return;
                }
            }
        }
    }
}

/// Bounded, lazy per-sweep event lookup for `reconcile_role_slots`.
///
/// Reuses one shared `(min_seq, ...]` scan in the common case. When an old open slot pushes
/// `min_seq` more than [`MAX_RECONCILE_EVENTS`] behind `head_seq`, lazily scans a cached tail
/// window near `head_seq` (and a memoized per-slot window starting at `slot.dispatch_seq` when a
/// slot falls between the shared prefix and the tail) so newer tasks never lose recent verdicts or
/// status transitions to oldest-slot truncation.
struct ReconcileEventCache<'a> {
    dispatcher: &'a TaskDispatcher,
    shared_since: Option<u64>,
    shared: Option<(Vec<StoreEvent>, bool)>,
    head_seq: Option<u64>,
    tail: Option<(u64, Vec<StoreEvent>, bool)>,
    by_since: HashMap<u64, (Vec<StoreEvent>, bool)>,
}

impl<'a> ReconcileEventCache<'a> {
    fn new(dispatcher: &'a TaskDispatcher, min_seq: Option<u64>) -> Self {
        Self {
            dispatcher,
            shared_since: min_seq,
            shared: None,
            head_seq: None,
            tail: None,
            by_since: HashMap::new(),
        }
    }

    fn ensure_head_seq(&mut self) -> u64 {
        let store = &self.dispatcher.store;
        *self.head_seq.get_or_insert_with(|| store.head_seq().unwrap_or(0))
    }

    fn ensure_tail(&mut self) -> (u64, &[StoreEvent], bool) {
        if self.tail.is_none() {
            let prev = self.head_seq.unwrap_or(0);
            let latest_head = self.dispatcher.store.head_seq().unwrap_or(prev).max(prev);
            self.head_seq = Some(latest_head);
            let tail_since = latest_head.saturating_sub((MAX_RECONCILE_EVENTS - 1) as u64);
            let (evs, trunc) = self.dispatcher.read_events_since_bounded(tail_since);
            self.tail = Some((tail_since, evs, trunc));
        }
        let (since, ref evs, trunc) = *self.tail.as_ref().expect("populated above");
        (since, evs.as_slice(), trunc)
    }

    /// Evaluates `f(primary, extra_tail, still_truncated)` covering events after `since`,
    /// loading event windows lazily so steady-state sweeps perform zero `EventsSince` scans.
    fn with_events_since<R>(
        &mut self,
        since: u64,
        f: impl FnOnce(&[StoreEvent], &[StoreEvent], bool) -> R,
    ) -> R {
        if self.shared_since.is_some_and(|s| since >= s) {
            if let Some((ref evs, false)) = self.shared {
                return f(evs, &[], false);
            }
        }
        let head = self.ensure_head_seq();
        let tail_since_hint = head.saturating_sub((MAX_RECONCILE_EVENTS - 1) as u64);
        if let Some(s) = self.shared_since {
            if since >= s && s >= tail_since_hint && self.shared.is_none() {
                self.shared = Some(self.dispatcher.read_events_since_bounded(s));
                if let Some((ref evs, false)) = self.shared {
                    return f(evs, &[], false);
                }
            }
        }
        if since >= tail_since_hint {
            let (tail_since, tail_evs, tail_trunc) = self.ensure_tail();
            if since >= tail_since && !tail_trunc {
                return f(tail_evs, &[], false);
            }
        }
        if self.shared_since == Some(since) {
            if self.shared.is_none() {
                self.shared = Some(self.dispatcher.read_events_since_bounded(since));
            }
            if let Some((ref evs, false)) = self.shared {
                return f(evs, &[], false);
            }
            let _ = self.ensure_tail();
            let shared_evs = self.shared.as_ref().map_or(&[][..], |(evs, _)| evs.as_slice());
            let tail_evs = self.tail.as_ref().map_or(&[][..], |(_, evs, _)| evs.as_slice());
            return f(shared_evs, tail_evs, true);
        }
        let dispatcher = self.dispatcher;
        self.by_since
            .entry(since)
            .or_insert_with(|| dispatcher.read_events_since_bounded(since));
        if let Some((evs, false)) = self.by_since.get(&since) {
            return f(evs, &[], false);
        }
        let _ = self.ensure_tail();
        let slot_evs = self.by_since.get(&since).map_or(&[][..], |(evs, _)| evs.as_slice());
        let tail_evs = self.tail.as_ref().map_or(&[][..], |(_, evs, _)| evs.as_slice());
        f(slot_evs, tail_evs, true)
    }

    fn find_verdict_in_window(
        &mut self,
        task_id: &str,
        principal: &str,
        after_seq: u64,
    ) -> (Option<(RunOutcome, u64)>, bool) {
        self.with_events_since(after_seq, |primary, tail, truncated| {
            let a = find_verdict_in_events(primary, task_id, principal, after_seq);
            let b = find_verdict_in_events(tail, task_id, principal, after_seq);
            let latest = match (a, b) {
                (Some(x), Some(y)) => Some(if y.1 >= x.1 { y } else { x }),
                (x, y) => x.or(y),
            };
            (latest, truncated)
        })
    }

    fn find_reviewer_verdict(
        &mut self,
        task_id: &str,
        slot: &RoleSlotState,
    ) -> Option<(RunOutcome, Option<u64>)> {
        let (found, truncated) =
            self.find_verdict_in_window(task_id, &slot.principal, slot.dispatch_seq);
        if let Some((outcome, seq)) = found {
            return Some((outcome, Some(seq)));
        }
        if !truncated {
            return None;
        }
        self.dispatcher.find_reviewer_verdict_from_edges(task_id, slot)
    }

    fn has_changes_requested(&mut self, task_id: &str, slot: &RoleSlotState) -> bool {
        let (found, truncated) =
            self.with_events_since(slot.dispatch_seq, |primary, tail, truncated| {
                let hit = has_changes_requested_in_events(primary, task_id, slot.dispatch_seq)
                    || has_changes_requested_in_events(tail, task_id, slot.dispatch_seq);
                (hit, truncated)
            });
        if found || !truncated {
            return found;
        }
        let dst = format!("node:{task_id}");
        let since_ms = slot.dispatched_at_ms.unwrap_or(0);
        self.dispatcher
            .store
            .edge_list_kind(None, Some(&dst), Some(EDGE_REQUESTS_CHANGES))
            .is_ok_and(|edges| edges.iter().any(|e| e.created_at >= since_ms))
    }

    fn has_in_review_after(&mut self, task_id: &str, after_seq: u64) -> bool {
        self.with_events_since(after_seq, |primary, tail, _| {
            has_in_review_after_seq(primary, task_id, after_seq)
                || has_in_review_after_seq(tail, task_id, after_seq)
        })
    }

    fn has_non_in_review_status_after(&mut self, task_id: &str, after_seq: u64) -> bool {
        self.with_events_since(after_seq, |primary, tail, _| {
            has_non_in_review_status_after_seq(primary, task_id, after_seq)
                || has_non_in_review_status_after_seq(tail, task_id, after_seq)
        })
    }

    fn has_human_tool_access_resolved(&mut self, slot: &RoleSlotState) -> bool {
        self.with_events_since(slot.dispatch_seq, |primary, tail, _| {
            has_human_tool_access_resolved_in_events(primary, &slot.principal, slot.dispatch_seq)
                || has_human_tool_access_resolved_in_events(
                    tail,
                    &slot.principal,
                    slot.dispatch_seq,
                )
        })
    }
}

fn format_role_prompt(
    pool: &ResolvedRolePool,
    scope_kind: PoolScope,
    scope_id: &str,
    scope_node: Option<&Node>,
    principal: &str,
    round: u32,
    resumed: bool,
) -> String {
    let title = scope_node
        .and_then(|n| opt_trimmed_str(n.body.get("title").and_then(Value::as_str)))
        .unwrap_or(scope_id);
    let desc = scope_node
        .and_then(|n| {
            opt_trimmed_str(
                n.body
                    .get("description")
                    .or_else(|| n.body.get("summary"))
                    .or_else(|| n.body.get("text"))
                    .or_else(|| n.body.get("content"))
                    .and_then(Value::as_str),
            )
        })
        .unwrap_or("");
    let thread_id = scope_node.and_then(|n| {
        opt_trimmed_str(
            n.body
                .get("thread_id")
                .or_else(|| n.body.get("origin_thread_id"))
                .and_then(Value::as_str),
        )
    });
    let pending_cl = scope_node.and_then(|n| task_pending_cl(&n.body));
    let ws_path = scope_node
        .and_then(|n| opt_trimmed_str(n.body.get("workspace_path").and_then(Value::as_str)));
    let mut lines = Vec::new();
    match pool.binding {
        PoolBinding::TaskReview => {
            if resumed {
                lines.push(format!(
                    "Review round {round} (resumed session) for task `{scope_id}`: {title}"
                ));
                lines.push(
                    "The task re-entered `status:in_review`. Verify the updates addressing your prior review findings and record your verdict via `task_review` (`approve` or `changes`)."
                        .into(),
                );
            } else {
                lines.push(format!(
                    "Review round {round} for task `{scope_id}`: {title}"
                ));
                lines.push(
                    "Inspect the task, diff, acceptance criteria, and verification receipts, then record a verdict via `task_review` (`approve` or `changes`) before exiting."
                        .into(),
                );
            }
        }
        PoolBinding::GoalShepherd => {
            let resume_note = if resumed { " (resumed session)" } else { "" };
            lines.push(format!(
                "Shepherd task `{scope_id}` as `{principal}` round {round}{resume_note}: {title}"
            ));
            lines.push(format!(
                "Read parent task `{scope_id}` (`node_get`), its `subtask_of` child tasks (`edge_list`), and the originating thread (`store_conversation`). Own this multi-child parent task and reply directly to the human in-thread as `{principal}` (always passing `waiting_on=[\"human:<id>\"]` on `store_reply` when asking a question, confirmation, or decision, and omitting it or passing `[]` on routine updates); slice/delegate subtasks with `parent_id=\"{scope_id}\"`, troubleshoot stalls/blocks/errors without editing code or bypassing review/submit gates, and end your turn to sleep at zero tokens between Store wakes. Once all child tasks complete, post a concise plain-English closeout on the originating thread FIRST, then mark `{scope_id}` `done` via `task_update` so `TaskDispatcher` emits a compact completion receipt and retires `{principal}`."
            ));
        }
        PoolBinding::Role | PoolBinding::TaskClaim => {
            let resume_note = if resumed { " (resumed session)" } else { "" };
            lines.push(format!(
                "Dispatched `{}` (`{principal}`) round {round}{resume_note} for {} `{scope_id}`: {title}",
                pool.role,
                scope_kind.as_str(),
            ));
        }
    }
    lines.push(format!("Principal: `{principal}` | Role: `{}`", pool.role));
    if let Some(tid) = thread_id {
        lines.push(format!("Thread: `{tid}`"));
    }
    if let Some(cl) = pending_cl {
        lines.push(format!("Pending CL: `{cl}`"));
    }
    if let Some(ws) = ws_path {
        lines.push(format!("Workspace: `{ws}`"));
    }
    if !desc.is_empty() {
        lines.push(String::new());
        lines.push(desc.to_string());
    }
    lines.join("\n")
}

struct NonClaimDispatchCtx<'a> {
    caller: &'a Caller,
    cfg: &'a TaskDispatchConfig,
    pools: &'a BTreeMap<String, ResolvedRolePool>,
    nodes: &'a [Node],
    edges: &'a [Edge],
    supervisor_restarted: bool,
    now_ms: i64,
}

impl TaskDispatcher {
    pub fn new(
        store: Store,
        spawn: SpawnHandle,
        mut cfg: TaskDispatchConfig,
    ) -> Result<Self, String> {
        let config_path = spawn.config().config_path;
        if cfg.role_worker_model.is_none()
            || cfg.swarm_model.is_none()
            || cfg.models_default_model.is_none()
        {
            if let Some(cp) = config_path.as_ref().filter(|p| p.exists()) {
                let root: Value = try_load_config(cp)?;
                if cfg.role_worker_model.is_none() || cfg.swarm_model.is_none() {
                    let (role_m, swarm_m) = crate::agent_types::resolve_agent_and_swarm_models(
                        &root,
                        cp,
                        Some(&cfg.default_worker_role),
                    )?;
                    if cfg.role_worker_model.is_none() {
                        cfg.role_worker_model = role_m;
                    }
                    if cfg.swarm_model.is_none() {
                        cfg.swarm_model = swarm_m;
                    }
                }
                if cfg.models_default_model.is_none() {
                    cfg.models_default_model = resolve_models_default_from_root(&root, cp)?;
                }
            }
        }
        cfg.validate()?;
        let last_seen_bytes = config_path.as_ref().and_then(|p| std::fs::read(p).ok());
        let model_reload = Arc::new(std::sync::Mutex::new(ModelReloadState {
            models: DispatchModelConfig::from_cfg(&cfg),
            last_valid_bytes: last_seen_bytes.clone(),
            last_seen_bytes,
            last_error: None,
            removed_pools: BTreeSet::new(),
            disk_disabled: false,
        }));
        let boot_token = format!(
            "{}-{}-{}",
            std::process::id(),
            now_epoch_ms(),
            NEXT_BOOT_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let effective_promotion_rev =
            if let Some(rev) = opt_trimmed_str(cfg.promotion_rev.as_deref()) {
                Some(rev.to_string())
            } else if cfg.auto_clear_circuit_on_upgrade {
                current_exe_upgrade_fingerprint()
            } else {
                None
            };
        Ok(Self {
            store,
            spawn,
            cfg,
            config_path,
            model_reload,
            diff_provider: OptionalDiffProvider::default(),
            resource_probe: Arc::new(SystemResourceProbe),
            dag_reconcile: Arc::new(std::sync::Mutex::new(DagReconcileState::default())),
            fast_track_ineligible: Arc::new(std::sync::Mutex::new(HashMap::new())),
            boot_token,
            effective_promotion_rev,
            ledger_lock: Arc::new(std::sync::Mutex::new(())),
            gc_cooldown_until: Arc::new(std::sync::Mutex::new(HashMap::new())),
            last_gc_at_ms: Arc::new(std::sync::Mutex::new(None)),
            bg_gc_in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            bg_wake: Arc::new(tokio::sync::Notify::new()),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    pub(super) fn with_shared_dispatch_sync(
        mut self,
        ledger_lock: Arc<std::sync::Mutex<()>>,
        bg_wake: Arc<tokio::sync::Notify>,
    ) -> Self {
        self.ledger_lock = ledger_lock;
        self.bg_wake = bg_wake;
        self
    }

    /// Attaches an in-process [`DiffStatProvider`] for `[swarm.review_fast_track]` evaluation
    /// (overrides `review_fast_track.diff_cmd`).
    pub fn with_diff_provider(mut self, provider: Arc<dyn DiffStatProvider>) -> Self {
        self.diff_provider = OptionalDiffProvider(Some(provider));
        self
    }

    /// Overrides the host disk/memory [`ResourceProbe`] used by DAG reconciliation admission.
    pub fn with_resource_probe(mut self, probe: Arc<dyn ResourceProbe>) -> Self {
        self.resource_probe = probe;
        self
    }

    /// Returns the most recent executed [`DagReconcileSummary`], if any.
    pub fn last_dag_reconcile_summary(&self) -> Option<DagReconcileSummary> {
        lock_or_recover(&self.dag_reconcile).last_summary()
    }

    /// Overrides the config file watched for live worker-model hot-reload on each dispatch sweep.
    pub fn with_config_path(mut self, config_path: Option<PathBuf>) -> Self {
        if self.config_path != config_path {
            let last_seen_bytes = config_path.as_ref().and_then(|p| std::fs::read(p).ok());
            {
                let mut state = lock_or_recover(&self.model_reload);
                state.last_valid_bytes = last_seen_bytes.clone();
                state.last_seen_bytes = last_seen_bytes;
                state.last_error = None;
                state.removed_pools.clear();
                state.disk_disabled = false;
            }
            self.config_path = config_path;
        }
        self
    }

    /// Returns `self.cfg` with worker-model routing fields hot-reloaded from `self.config_path`
    /// whenever the file's bytes change on disk. Invalid, empty, or transiently unreadable edits
    /// emit a deduplicated warning and retain the last valid worker-model config.
    fn effective_config(&self) -> TaskDispatchConfig {
        let mut eff = self.cfg.clone();
        let mut state = lock_or_recover(&self.model_reload);
        if let Some(ref cp) = self.config_path {
            match std::fs::read(cp) {
                Ok(bytes) if state.last_seen_bytes.as_deref() == Some(bytes.as_slice()) => {}
                Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => {
                    state.warn_once(cp, "config file is empty".into());
                    state.last_seen_bytes = Some(bytes);
                }
                Ok(bytes) => match TaskDispatchConfig::load_existing_config_path(cp) {
                    Ok(reloaded) => {
                        let next = DispatchModelConfig::from_cfg(&reloaded);
                        if let Some(prev_cfg) = state
                            .last_valid_bytes
                            .as_deref()
                            .and_then(|b| std::str::from_utf8(b).ok())
                            .and_then(|s| {
                                let is_json = cp.extension().is_some_and(|e| e == "json" || e == "jsonc");
                                if is_json {
                                    serde_json::from_str::<Value>(s).ok()
                                } else {
                                    impromptu_core::config::parse_toml_str(s).ok()
                                }
                            })
                            .and_then(|v| TaskDispatchConfig::from_config_root(&v, cp).ok())
                        {
                            for role in prev_cfg.pools.keys() {
                                let low = role.to_ascii_lowercase();
                                if !next.pool_models.contains_key(&low) {
                                    state.removed_pools.insert(low);
                                }
                            }
                            if prev_cfg.enabled && !next.enabled {
                                state.disk_disabled = true;
                            }
                        }
                        for role in next.pool_models.keys() {
                            state.removed_pools.remove(role);
                        }
                        if next.enabled {
                            state.disk_disabled = false;
                        }
                        if next != state.models {
                            eprintln!(
                                "[task_dispatch] hot-reloaded worker model config from {} (role_worker_model={:?}, default_worker_model={:?}, models.default={:?})",
                                cp.display(),
                                next.role_worker_model,
                                next.default_worker_model,
                                next.models_default_model,
                            );
                            state.models = next;
                        }
                        state.last_valid_bytes = Some(bytes.clone());
                        state.last_seen_bytes = Some(bytes);
                        state.last_error = None;
                    }
                    Err(err) => {
                        state.warn_once(cp, err);
                        // Only suppress re-parsing when the file still holds the exact bytes we
                        // read, so a transient unlink/replace mid-read is retried next sweep.
                        if std::fs::read(cp).ok().as_deref() == Some(bytes.as_slice()) {
                            state.last_seen_bytes = Some(bytes);
                        }
                    }
                },
                Err(err)
                    if err.kind() == std::io::ErrorKind::NotFound
                        && state.last_seen_bytes.is_none() => {}
                Err(err) => {
                    state.warn_once(cp, format!("failed to read config: {err}"));
                }
            }
        }
        state.models.apply_to(&mut eff, &state.removed_pools, state.disk_disabled);
        eff
    }

    fn actor_last_turn_error(&self, principal: &str) -> Option<String> {
        canonical_actor_id(principal)
            .ok()
            .and_then(|aid| self.store.node_get(&aid).ok().flatten())
            .and_then(|node| {
                let err_obj = node.body.get("meta").and_then(|m| m.get("last_turn_error"))?;
                if err_obj.get("status").and_then(Value::as_str).map(str::trim) == Some("aborted") {
                    return None;
                }
                let raw = err_obj.get("error").or(Some(err_obj)).and_then(Value::as_str)?;
                let trimmed = opt_trimmed_str(Some(raw))?;
                Some(truncate_preview_chars(trimmed, MAX_WORKER_EXIT_ERROR_CHARS).0)
            })
    }

    fn worker_exit_reason(&self, worker_id: &str) -> String {
        let base = format!("worker '{worker_id}' exited without completing review handoff");
        match self.actor_last_turn_error(worker_id) {
            Some(err) => format!("{base}: {err}"),
            None => base,
        }
    }

    fn resolve_pool_workspace(
        &self,
        pool: &ResolvedRolePool,
        scope_id: &str,
        attempt: u32,
        prior_ws_path: Option<&str>,
    ) -> (Option<PathBuf>, Option<SpawnWorkspace>, bool) {
        let valid_prior = prior_ws_path.filter(|p| {
            let path = Path::new(p);
            path.is_dir() && self.spawn.allows_child_cwd(path)
        });
        match pool.workspace_mode {
            WorkspaceMode::Isolated => match valid_prior {
                Some(path) => (Some(PathBuf::from(path)), None, true),
                None => (
                    None,
                    pool.workspace.clone().map(|mut ws| {
                        ws.name = Some(workspace_name_for_task(scope_id, attempt));
                        ws
                    }),
                    false,
                ),
            },
            WorkspaceMode::Inherit => (valid_prior.map(PathBuf::from), None, valid_prior.is_some()),
            WorkspaceMode::None => (None, None, false),
        }
    }

    /// Spawns a pooled agent/process via the host-trusted `spawn_configured` path, deterministically
    /// disambiguating newly provisioned workspace names (`dev-<scope>-a<attempt>-r<k>`) if an
    /// orphan or prior-epoch workspace already exists, without deleting/mutating the pre-existing
    /// workspace or charging `consecutive_failures`.
    async fn spawn_with_workspace_disambiguation(
        &self,
        task_id: &str,
        attempt: u32,
        mut spec: ChildSpec,
        known_collided: &BTreeSet<String>,
    ) -> (Result<Value, String>, Vec<String>) {
        if spec.workspace.is_none() {
            return (self.spawn.spawn_configured(spec).await, Vec::new());
        }
        let mut newly_collided = Vec::new();
        let mut collision_idx = 0u32;
        while collision_idx < MAX_WORKSPACE_COLLISION_RETRIES {
            let cand = workspace_name_for_task_candidate(task_id, attempt, collision_idx);
            if !known_collided.contains(&cand) {
                break;
            }
            collision_idx += 1;
        }
        loop {
            let cand = workspace_name_for_task_candidate(task_id, attempt, collision_idx);
            if let Some(ref mut ws) = spec.workspace {
                ws.name = Some(cand.clone());
            }
            match self.spawn.spawn_configured(spec.clone()).await {
                Ok(reply) => return (Ok(reply), newly_collided),
                Err(err)
                    if is_workspace_already_exists_err(&err, &cand)
                        && collision_idx < MAX_WORKSPACE_COLLISION_RETRIES =>
                {
                    newly_collided.push(cand.clone());
                    collision_idx += 1;
                    while collision_idx < MAX_WORKSPACE_COLLISION_RETRIES
                        && known_collided.contains(&workspace_name_for_task_candidate(
                            task_id,
                            attempt,
                            collision_idx,
                        ))
                    {
                        collision_idx += 1;
                    }
                    let next = workspace_name_for_task_candidate(task_id, attempt, collision_idx);
                    eprintln!(
                        "[task_dispatch] task '{task_id}' workspace '{cand}' already exists; retrying with '{next}'"
                    );
                }
                Err(err) => {
                    if is_workspace_already_exists_err(&err, &cand) {
                        newly_collided.push(cand);
                    }
                    return (Err(err), newly_collided);
                }
            }
        }
    }

    fn caller(&self) -> Caller {
        let p = opt_trimmed_str(self.cfg.dispatcher_principal.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| self.spawn.config().self_principal);
        Caller::new(p)
    }

    fn ledger_node_id(&self, caller: &Caller) -> Result<String, String> {
        format_state_node_id(&caller.principal, STATE_TASK_DISPATCH_STATE)
    }

    pub fn load_ledger(&self) -> Result<DispatchLedger, String> {
        let caller = self.caller();
        let sid = self.ledger_node_id(&caller)?;
        match self.store.node_get(&sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => {
                let is_legacy = !is_v2_dispatch_state_body(&n.body);
                let ledger = load_dispatch_ledger_from_node(&self.store, &n, &caller.principal)?;
                if is_legacy {
                    try_migrate_legacy_dispatch_node(
                        &self.store,
                        &caller,
                        &sid,
                        n.version,
                        &ledger,
                    );
                    if let Some(migrated) = self.store.node_get(&sid)? {
                        if !migrated.deleted && is_v2_dispatch_state_body(&migrated.body) {
                            return load_dispatch_ledger_from_node(
                                &self.store,
                                &migrated,
                                &caller.principal,
                            );
                        }
                    }
                }
                Ok(ledger)
            }
            _ => Ok(DispatchLedger::default()),
        }
    }

    fn save_ledger(&self, ledger: &DispatchLedger) -> Result<(), String> {
        let caller = self.caller();
        let sid = self.ledger_node_id(&caller)?;
        save_dispatch_ledger_in_store(&self.store, &caller, &sid, ledger, None)
            .map_err(|e| e.to_string())
    }

    fn save_ledger_if_dirty(
        &self,
        ledger: &DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
    ) -> Result<(), String> {
        if saved_snapshot.as_ref() == Some(ledger) {
            return Ok(());
        }
        self.save_ledger(ledger)?;
        *saved_snapshot = Some(ledger.clone());
        Ok(())
    }

    fn release_lock_node(&self, caller: &Caller, lock_id: &str) {
        release_lock_node_in_store(&self.store, caller, lock_id);
    }

    fn release_task_lock(&self, caller: &Caller, task_id: &str) {
        release_task_lock_in_store(&self.store, caller, task_id);
    }

    fn rollback_deferred_claim(
        &self,
        caller: &Caller,
        task_id: &str,
        worker_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.release_task_lock(caller, task_id);
        if let Some(fresh) = self.store.node_get(task_id)? {
            let still_ours = !fresh.deleted
                && status_of(&fresh.tags, &fresh.body).as_deref() == Some("in_progress")
                && fresh.body.get("dispatched_worker").and_then(Value::as_str) == Some(worker_id);
            if still_ours {
                self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("dispatched_worker");
                        obj.remove("dispatched_model");
                        obj.remove("auto_dispatched");
                    }
                    body["last_dispatch_deferred"] = json!(reason);
                })?;
            }
        }
        Ok(())
    }

    fn transition_task_status(
        &self,
        caller: &Caller,
        task: &Node,
        next_status: &str,
        extra_tags: &[&str],
        patch_body: impl FnOnce(&mut Value),
    ) -> Result<(), String> {
        let mut tags = replace_status_tag(&task.tags, next_status);
        for t in extra_tags {
            if !tags.iter().any(|x| x == t) {
                tags.push((*t).to_string());
            }
        }
        let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
        body["status"] = json!(next_status);
        patch_body(&mut body);
        let pre = [Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
        let ops = [CommitOp::PutNode {
            id: Some(task.id.clone()),
            tags,
            owner: preserve_node_owner(task, caller),
            body,
        }];
        self.store
            .commit_as(caller, &pre, &ops)
            .map(|_| ())
            .map_err(|e| format!("failed updating task '{}': {e}", task.id))
    }

    /// Records deduped `body.last_dispatch_deferred` metadata and emits
    /// [`EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT`] only when a deferred task's conflict reason
    /// changes, and clears stale scope-conflict reasons on non-dispatched tasks whose hold lifted.
    fn record_deferred_scope_conflicts(
        &self,
        caller: &Caller,
        nodes: &[Node],
        conflicts: &[DeferredScopeConflict],
        dispatched: &[PlannedDispatch],
    ) {
        let by_id: HashMap<&str, &DeferredScopeConflict> =
            conflicts.iter().map(|c| (c.task_id.as_str(), c)).collect();
        let dispatched_ids: HashSet<&str> =
            dispatched.iter().map(|d| d.task_id.as_str()).collect();
        for task in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
            if dispatched_ids.contains(task.id.as_str()) {
                continue;
            }
            let current = task.body.get("last_dispatch_deferred").and_then(Value::as_str);
            if let Some(conflict) = by_id.get(task.id.as_str()) {
                let reason = conflict.format_reason();
                if current == Some(reason.as_str()) {
                    continue;
                }
                let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
                body["last_dispatch_deferred"] = json!(reason);
                let pre = [Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
                let ops = [CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags: task.tags.clone(),
                    owner: preserve_node_owner(task, caller),
                    body,
                }];
                if self.store.commit_as(caller, &pre, &ops).is_ok() {
                    let _ = self.store.emit_event(
                        caller,
                        EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT,
                        &format!("node:{}", task.id),
                        Some(json!({
                            "task_id": conflict.task_id,
                            "reason": reason,
                            "holder_task_id": conflict.holder_task_id,
                            "holder_status": conflict.holder_status,
                            "candidate_scope": conflict.candidate_scope,
                            "holder_scope": conflict.holder_scope,
                        })),
                    );
                }
            } else if current.is_some_and(is_scope_conflict_reason)
                && matches!(
                    status_of(&task.tags, &task.body).as_deref(),
                    Some("todo" | "in_progress")
                )
            {
                let mut body = task.body.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("last_dispatch_deferred");
                }
                let pre = [Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
                let ops = [CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags: task.tags.clone(),
                    owner: preserve_node_owner(task, caller),
                    body,
                }];
                let _ = self.store.commit_as(caller, &pre, &ops);
            }
        }
    }

    fn handle_task_failure(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        failure: TaskFailure<'_>,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let TaskFailure {
            now_ms,
            task_id,
            reason,
            kind,
            apply_backoff,
            release_lock,
            best_effort_node_update,
        } = failure;
        let is_submit_failure = kind == FailureKind::Submit;
        let fresh_before = self.store.node_get(task_id)?;
        if is_task_node_missing_or_terminal(fresh_before.as_ref()) {
            if let Some(rec) = ledger.tasks.get_mut(task_id) {
                rec.clear_terminal_park_state();
            }
            if release_lock {
                self.release_task_lock(caller, task_id);
            }
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
            return Ok(());
        }
        let submit_worker_running = is_submit_failure
            && fresh_before
                .as_ref()
                .filter(|n| !n.deleted)
                .and_then(|n| {
                    opt_trimmed_str(n.body.get("dispatched_worker").and_then(Value::as_str))
                })
                .is_some_and(|w| self.spawn.is_running(w));
        eprintln!("[task_dispatch] task '{task_id}' failure: {reason}");
        let (consecutive_failures, canary_failures, trip_circuit, global_failures) = {
            let rec = ledger.tasks.entry(task_id.to_string()).or_default();
            if let Some(ref node) = fresh_before {
                if !node.deleted {
                    rec.sync_from_task_body(&node.body);
                    rec.observe_circuit_reset(&node.body);
                }
            }
            let pools = self.cfg.resolved_pools();
            let def_role = self.cfg.default_worker_role.trim().to_ascii_lowercase();
            let max_failures = default_claim_pool(&pools, &def_role)
                .map_or(self.cfg.max_consecutive_failures, |p| p.max_consecutive_failures);
            rec.consecutive_failures = rec.consecutive_failures.saturating_add(1);
            let trip_circuit = rec.consecutive_failures >= max_failures;
            rec.last_error = Some(reason.to_string());
            if trip_circuit {
                rec.parked = true;
                rec.next_retry_at_ms = None;
                report.circuit_opened.push(task_id.to_string());
            } else {
                if apply_backoff && self.cfg.canary_retry_backoff_ms > 0 {
                    rec.next_retry_at_ms =
                        Some(now_ms.saturating_add(self.cfg.canary_retry_backoff_ms));
                }
                report.failed.push(task_id.to_string());
            }
            (
                rec.consecutive_failures,
                rec.canary_failures,
                trip_circuit,
                ledger.global_canary_failures,
            )
        };

        if release_lock && (!submit_worker_running || trip_circuit) {
            self.release_task_lock(caller, task_id);
        }

        // Persist ledger progress before any CAS update that could return Err.
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;

        if let Some(fresh) = fresh_before {
            let fresh_status = status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "todo".into());
            if !fresh.deleted && (!best_effort_node_update || fresh_status == "todo") {
                let update_res = if trip_circuit {
                    self.transition_task_status(
                        caller,
                        &fresh,
                        "blocked",
                        &[TAG_PARKED, TAG_CIRCUIT_OPEN],
                        |body| {
                            if let Some(obj) = body.as_object_mut() {
                                obj.remove("needs_redispatch");
                                obj.remove("last_canary_deferred");
                                obj.remove("next_canary_retry_at_ms");
                            }
                            body["circuit_open"] = json!(true);
                            body["parked_reason"] = json!(reason);
                            body["parked_stage"] = json!(kind.stage_name());
                            match kind {
                                FailureKind::Dispatch => body["last_dispatch_error"] = json!(reason),
                                FailureKind::Submit => body["last_submit_error"] = json!(reason),
                            }
                            body["consecutive_failures"] = json!(consecutive_failures);
                        },
                    )
                } else if is_submit_failure {
                    let auto_dispatched =
                        fresh.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true);
                    self.transition_task_status(caller, &fresh, "in_progress", &[], |body| {
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("last_canary_deferred");
                            obj.remove("next_canary_retry_at_ms");
                            obj.remove(BODY_FAST_TRACK_APPROVAL);
                            if auto_dispatched && !submit_worker_running {
                                obj.remove("dispatched_worker");
                                obj.insert("needs_redispatch".into(), json!(true));
                            }
                        }
                        body["last_submit_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                } else if !best_effort_node_update {
                    self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("dispatched_worker");
                            obj.remove("auto_dispatched");
                        }
                        body["last_dispatch_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                } else {
                    let cur_status =
                        status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "todo".into());
                    self.transition_task_status(caller, &fresh, &cur_status, &[], |body| {
                        body["last_dispatch_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                };
                if let Err(err) = update_res {
                    if best_effort_node_update {
                        eprintln!(
                            "[task_dispatch] best-effort failure annotation skipped for '{task_id}': {err}"
                        );
                    } else {
                        return Err(err);
                    }
                } else if is_submit_failure && !trip_circuit {
                    let review_principals: Vec<String> = ledger
                        .tasks
                        .get(task_id)
                        .into_iter()
                        .flat_map(|r| r.role_slots.values())
                        .filter(|s| s.binding == PoolBinding::TaskReview)
                        .map(|s| norm_actor_id(&s.principal))
                        .collect();
                    for actor_id in review_principals {
                        self.retract_actor_verdict_edges(task_id, &actor_id, &[EDGE_APPROVES]);
                    }
                }
            }
        }

        let event_kind =
            if trip_circuit { EVENT_TASK_CIRCUIT_OPEN } else { EVENT_TASK_DISPATCH_FAILED };
        let payload = json!({
            "task_id": task_id,
            "stage": kind.stage_name(),
            "reason": reason,
            "consecutive_failures": consecutive_failures,
            "canary_failures": canary_failures,
            "max_canary_failures": self.cfg.max_canary_failures,
            "global_canary_failures": global_failures,
            "circuit_open": trip_circuit,
            "global_circuit_open": ledger.circuit_open,
        });
        let esc_target = crate::task_shepherd::resolve_escalation_target_for_node(
            &self.store,
            task_id,
            &self.cfg.escalation_target,
            None,
        );
        let _ = self.store.emit_event(caller, event_kind, &esc_target, Some(payload));
        Ok(())
    }

    fn snapshot_graph(&self) -> Result<GraphSnapshot, String> {
        let mut nodes = self.store.node_query(NodeQuery {
            tags: vec![TAG_TASK.into()],
            exclude_tags: vec![TAG_STATUS_DONE.into()],
            limit: None,
            ..Default::default()
        })?;
        let locks = self.store.node_query(NodeQuery {
            tags: vec![TAG_LOCK.into()],
            limit: None,
            ..Default::default()
        })?;
        let mut seen_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        for l in locks {
            if seen_ids.insert(l.id.clone()) {
                nodes.push(l);
            }
        }
        let state_nodes = self.store.node_query(NodeQuery {
            tags: vec![TAG_STATE.into()],
            limit: None,
            ..Default::default()
        })?;
        let scale_nodes = QuotaScaleState::load_scale_nodes(&self.store, true)?;
        for sn in state_nodes.into_iter().chain(scale_nodes) {
            if !sn.deleted
                && (is_quota_state_node(&sn.id) || sn.id == STATE_ROLE_POOL_STOPPED_NODE_ID)
                && seen_ids.insert(sn.id.clone())
            {
                nodes.push(sn);
            }
        }
        let mut edges = self.store.edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON))?;
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_BLOCKS))?);
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_CLAIMS))?);
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF))?);
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_STEP_OF))?);
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_REQUESTS_CHANGES))?);
        for n in &nodes {
            if !n.deleted
                && has_tag(&n.tags, TAG_TASK)
                && task_is_diff_amend_fix(&n.tags, &n.body)
                && task_amend_reviewed_task_id(&n.body).is_none()
            {
                edges.extend(self.store.edge_list_kind(
                    Some(&n.id),
                    None,
                    Some(EDGE_KIND_RELATES_TO),
                )?);
            }
        }

        // Fetch any prerequisite nodes (e.g., `status:done` tasks or `goal` nodes) and hierarchy
        // endpoints (`subtask_of` / `step_of`) excluded from the active-task query.
        let mut missing_prereqs = Vec::new();
        for e in &edges {
            if let Some((_, prereq)) = dependency_pair(&e.src, &e.dst, &e.kind) {
                if seen_ids.insert(prereq.clone()) {
                    missing_prereqs.push(prereq);
                }
            }
            let kind = e.kind.trim();
            if kind == EDGE_KIND_SUBTASK_OF || kind == EDGE_KIND_STEP_OF {
                let child = e.src.trim();
                if !child.is_empty() && seen_ids.insert(child.to_string()) {
                    missing_prereqs.push(child.to_string());
                }
                if let Some(parent) = e.dst.trim().strip_prefix("node:").map(str::trim) {
                    if !parent.is_empty() && seen_ids.insert(parent.to_string()) {
                        missing_prereqs.push(parent.to_string());
                    }
                }
            }
        }
        for prereq_id in missing_prereqs {
            if let Some(n) = self.store.node_get(&prereq_id)? {
                if !n.deleted {
                    nodes.push(n);
                }
            }
        }

        let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX)?;
        let lock_index: LockIndex = match self.store.node_get(&locks_sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_LOCKS_INDEX}: {e}"))?,
            _ => LockIndex::default(),
        };
        let running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| c.principal)
            .collect();
        Ok((nodes, edges, lock_index, running_workers))
    }

    fn has_active_external_pause(&self, dispatcher_principal: &str) -> Result<bool, String> {
        for sid in effective_external_pause_ids(&self.store, dispatcher_principal)? {
            if let Some(node) = self.store.node_get(&sid)? {
                if !node.deleted && node.body.get("paused").and_then(Value::as_bool) == Some(true) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn apply_external_pause_override(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
    ) -> Result<bool, String> {
        let mut pending_resets: Vec<(String, (i64, u64))> = Vec::new();
        for sid in effective_external_pause_ids(&self.store, &caller.principal)? {
            if let Some(node) = self.store.node_get(&sid)? {
                if node.deleted {
                    continue;
                }
                match node.body.get("paused").and_then(Value::as_bool) {
                    Some(true) => {
                        let reason = node
                            .body
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("external pause override");
                        let was_open = ledger.circuit_open;
                        let was_ext = ledger.is_externally_paused();
                        if !was_open {
                            ledger.circuit_open = true;
                            ledger.circuit_opened_by_external_pause = true;
                            ledger.circuit_opened_at_ms = Some(now_ms);
                            ledger.circuit_reason = Some(reason.to_string());
                        }
                        ledger.external_pause_active = true;
                        self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                        if !was_open || !was_ext {
                            let _ = self.store.emit_event(
                                caller,
                                EVENT_TASK_CIRCUIT_OPEN,
                                &self.cfg.escalation_target,
                                Some(json!({
                                    "reason": reason,
                                    "source": "external_pause",
                                    "state_id": sid,
                                    "triggered_at_ms": now_ms,
                                })),
                            );
                        }
                        return Ok(true);
                    }
                    Some(false)
                        if node.body.get("reset_circuit").and_then(Value::as_bool)
                            == Some(true) =>
                    {
                        let stamp = (node.updated_at, node.version);
                        if ledger.consumed_circuit_resets.get(&sid).is_none_or(|prev| stamp > *prev)
                        {
                            pending_resets.push((sid, stamp));
                        }
                    }
                    _ => {}
                }
            }
        }
        if !pending_resets.is_empty() {
            let opened_at = ledger.circuit_opened_at_ms.unwrap_or(0);
            let mut reset_source: Option<String> = None;
            for (sid, stamp) in pending_resets {
                ledger.consumed_circuit_resets.insert(sid.clone(), stamp);
                if stamp.0 >= opened_at && reset_source.is_none() {
                    reset_source = Some(sid);
                }
            }
            if let Some(reset_sid) = reset_source {
                let was_open = ledger.circuit_open;
                if was_open || ledger.global_canary_failures > 0 || ledger.external_pause_active {
                    ledger.circuit_open = false;
                    ledger.circuit_opened_by_external_pause = false;
                    ledger.external_pause_active = false;
                    ledger.circuit_opened_at_ms = None;
                    ledger.circuit_reason = None;
                    ledger.global_canary_failures = 0;
                    if was_open {
                        clear_held_canary_backoffs(ledger);
                    }
                }
                self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                if was_open {
                    eprintln!("[task_dispatch] global circuit breaker reset via {reset_sid}");
                    let _ = self.store.emit_event(
                        caller,
                        EVENT_TASK_DISPATCH_RESUME,
                        &self.cfg.escalation_target,
                        Some(json!({
                            "source": "circuit_reset",
                            "state_id": reset_sid,
                            "resumed_at_ms": now_ms,
                        })),
                    );
                }
                return Ok(false);
            }
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
        }
        if ledger.circuit_open && ledger.circuit_opened_by_external_pause {
            ledger.circuit_open = false;
            ledger.circuit_opened_by_external_pause = false;
            ledger.external_pause_active = false;
            ledger.circuit_opened_at_ms = None;
            ledger.circuit_reason = None;
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
            let _ = self.store.emit_event(
                caller,
                EVENT_TASK_DISPATCH_RESUME,
                &self.cfg.escalation_target,
                Some(json!({
                    "source": "external_pause_cleared",
                    "resumed_at_ms": now_ms,
                })),
            );
        } else if ledger.external_pause_active {
            ledger.external_pause_active = false;
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
            let _ = self.store.emit_event(
                caller,
                EVENT_TASK_DISPATCH_RESUME,
                &self.cfg.escalation_target,
                Some(json!({
                    "source": "external_pause_cleared",
                    "canary_circuit_open": ledger.circuit_open,
                    "resumed_at_ms": now_ms,
                })),
            );
        }
        Ok(false)
    }

    fn apply_upgrade_circuit_auto_clear(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
    ) -> Result<bool, String> {
        let Some(cur_rev) = self.effective_promotion_rev.as_deref() else {
            return Ok(false);
        };
        if ledger.last_promotion_rev.as_deref() == Some(cur_rev) {
            return Ok(false);
        }
        let mut graph_changed = false;
        let should_clear = !ledger.is_externally_paused()
            && (ledger.circuit_open || ledger.global_canary_failures > 0);
        if should_clear {
            let was_open = ledger.circuit_open;
            ledger.circuit_open = false;
            ledger.circuit_opened_at_ms = None;
            ledger.circuit_reason = None;
            ledger.global_canary_failures = 0;

            if was_open {
                clear_held_canary_backoffs(ledger);
                let blocked_tasks = self.store.node_query(NodeQuery {
                    tags: vec![TAG_TASK.into(), TAG_CIRCUIT_OPEN.into()],
                    exclude_tags: vec![TAG_STATUS_DONE.into()],
                    limit: None,
                    ..Default::default()
                })?;
                for task in blocked_tasks {
                    if task.deleted
                        || status_of(&task.tags, &task.body).as_deref() != Some("blocked")
                        || !has_tag(&task.tags, TAG_PARKED)
                    {
                        continue;
                    }
                    let is_canary_parked =
                        task.body.get("parked_stage").and_then(Value::as_str) == Some("canary");
                    if !is_canary_parked {
                        continue;
                    }
                    if let Some(rec) = ledger.tasks.get_mut(&task.id) {
                        rec.parked = false;
                        rec.consecutive_failures = 0;
                        rec.canary_failures = 0;
                        rec.next_retry_at_ms = None;
                        rec.last_error = None;
                    }
                    let mut next_tags: Vec<String> = task
                        .tags
                        .iter()
                        .filter(|t| *t != TAG_PARKED && *t != TAG_CIRCUIT_OPEN)
                        .cloned()
                        .collect();
                    next_tags = replace_status_tag(&next_tags, "approved");
                    let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("circuit_open");
                        obj.remove("parked_reason");
                        obj.remove("parked_stage");
                        obj.remove("last_canary_error");
                        obj.remove("next_canary_retry_at_ms");
                        obj.insert("status".into(), json!("approved"));
                        obj.insert("consecutive_failures".into(), json!(0));
                        if obj.contains_key("canary_failures") {
                            obj.insert("canary_failures".into(), json!(0));
                        }
                    }
                    let pre = [Precondition::NodeVersion {
                        id: task.id.clone(),
                        expected: task.version,
                    }];
                    let ops = [CommitOp::PutNode {
                        id: Some(task.id.clone()),
                        tags: next_tags,
                        owner: preserve_node_owner(&task, caller),
                        body,
                    }];
                    match self.store.commit_as(caller, &pre, &ops) {
                        Ok(_) => graph_changed = true,
                        Err(err) => {
                            eprintln!(
                                "[task_dispatch] upgrade auto-clear failed to restore '{}': {err}",
                                task.id
                            );
                        }
                    }
                }

                eprintln!(
                    "[task_dispatch] global circuit breaker auto-cleared on upgrade ({:?} -> {cur_rev})",
                    ledger.last_promotion_rev
                );
                let _ = self.store.emit_event(
                    caller,
                    EVENT_TASK_DISPATCH_RESUME,
                    &self.cfg.escalation_target,
                    Some(json!({
                        "source": "upgrade_auto_clear",
                        "previous_rev": ledger.last_promotion_rev,
                        "promotion_rev": cur_rev,
                        "resumed_at_ms": now_ms,
                    })),
                );
            }
        }
        ledger.last_promotion_rev = Some(cur_rev.to_string());
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;
        Ok(graph_changed)
    }

    fn recover_interrupted_worker_task(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        task_id: &str,
        worker_id: &str,
    ) -> Result<(), String> {
        self.release_task_lock(caller, task_id);
        let fresh = self.store.node_get(task_id)?;
        if let Some(rec) = ledger.tasks.get_mut(task_id) {
            if let Some(ref node) = fresh {
                if !node.deleted {
                    rec.sync_from_task_body(&node.body);
                }
            }
            rec.next_retry_at_ms = None;
            rec.last_error = None;
        }
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;

        if let Some(fresh) = fresh {
            if !fresh.deleted && status_of(&fresh.tags, &fresh.body).as_deref() == Some("in_progress")
            {
                self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("dispatched_worker");
                        obj.remove("dispatched_model");
                        obj.remove("auto_dispatched");
                        obj.remove("parked_stage");
                    }
                    body["last_dispatch_deferred"] =
                        json!("supervisor restart recovery; re-queued");
                })?;
            }
        }

        let worker_bare = strip_agent_prefix(worker_id);
        if let Ok(Some(actor)) = crate::actors::actor_get(&self.store, worker_bare) {
            if crate::is_ephemeral_agent(&actor) && !is_paged_out_actor(&actor) {
                let _ = crate::actors::mark_actor_retired_as(
                    &self.store,
                    Some(&Caller::new(worker_bare)),
                    worker_bare,
                    Some("supervisor_restart_recovery"),
                );
                let has_other_active_task = match self.store.node_query(NodeQuery {
                    tags: vec![TAG_TASK.into()],
                    ..Default::default()
                }) {
                    Ok(nodes) => nodes.iter().any(|n| {
                        !n.deleted
                            && n.id != task_id
                            && matches!(
                                status_of(&n.tags, &n.body).as_deref(),
                                Some("in_progress" | "in_review" | "approved")
                            )
                            && (strip_agent_prefix(&n.owner) == worker_bare
                                || n.body
                                    .get("dispatched_worker")
                                    .and_then(Value::as_str)
                                    .map(strip_agent_prefix)
                                    == Some(worker_bare))
                    }),
                    Err(_) => true,
                };
                if !has_other_active_task {
                    let _ = crate::actors::actor_delete(
                        &self.store,
                        &Caller::new(worker_bare),
                        worker_bare,
                    );
                }
            }
        }
        Ok(())
    }

    fn live_task_thread_id(&self, task: &Node) -> Result<Option<String>, String> {
        let Some(tid) = opt_trimmed_str(task.body.get("thread_id").and_then(Value::as_str)) else {
            return Ok(None);
        };
        Ok(self.store.node_get(tid)?.filter(|n| !n.deleted).map(|n| n.id))
    }

    fn effective_fast_track_config(
        &self,
        cfg: &TaskDispatchConfig,
        now_ms: i64,
    ) -> ReviewFastTrackConfig {
        let base = &cfg.review_fast_track;
        if !base.enabled || !base.calibration.enabled {
            return base.clone();
        }
        match measure_review_calibration_from_store(
            &self.store,
            base.calibration.window_ms,
            now_ms,
        ) {
            Ok(report) => calibrate_fast_track_config(base, report).effective,
            Err(_) => base.clone(),
        }
    }

    async fn verify_fast_track_before_submit(&self, approved_task: &Node) -> Result<(), String> {
        let Some(receipt) = FastTrackReceipt::from_task_body(&approved_task.body)? else {
            return Ok(());
        };
        let eff_cfg = self.effective_config();
        let ft_cfg = self.effective_fast_track_config(&eff_cfg, now_epoch_ms());
        let req = DiffInspectRequest::from_task_body(&approved_task.id, &approved_task.body)
            .ok_or_else(|| {
                "fast-tracked task is missing a valid pending_cl before submit".to_string()
            })?;
        if req.change_id != receipt.change_id {
            return Err(format!(
                "pending_cl '{}' does not match fast-track change_id '{}'",
                req.change_id, receipt.change_id
            ));
        }
        let verified = inspect_and_evaluate(
            &ft_cfg,
            self.diff_provider.0.as_ref(),
            &req,
            receipt.approved_at_ms,
        )
        .await
        .map_err(|e| format!("pre-submit fast-track re-verification failed: {e}"))?;
        if !receipt.matches_verified(&verified) {
            return Err(format!(
                "pending change '{}' snapshot changed after fast-track approval (approved {}, current {})",
                receipt.change_id, receipt.snapshot_hash, verified.snapshot_hash
            ));
        }
        Ok(())
    }

    fn invalidate_fast_track_task(
        &self,
        caller: &Caller,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, String> {
        let Some(fresh) = self.store.node_get(task_id)? else {
            return Ok(false);
        };
        if fresh.deleted
            || status_of(&fresh.tags, &fresh.body).as_deref() != Some("approved")
            || task_has_submitted_change(&fresh.body)
        {
            return Ok(false);
        }
        let prev_receipt = FastTrackReceipt::from_task_body(&fresh.body).ok().flatten();
        let change_id = prev_receipt
            .as_ref()
            .map(|r| r.change_id.clone())
            .or_else(|| task_pending_cl(&fresh.body));
        let prev_snapshot = prev_receipt.as_ref().map(|r| r.snapshot_hash.clone());
        let tags = replace_status_tag(&fresh.tags, "in_review");
        let mut body = if fresh.body.is_object() { fresh.body.clone() } else { json!({}) };
        body["status"] = json!("in_review");
        if let Some(obj) = body.as_object_mut() {
            obj.remove(BODY_FAST_TRACK_APPROVAL);
        }
        let inv_payload = json!({
            "task_id": fresh.id,
            "change_id": change_id,
            "previous_snapshot_hash": prev_snapshot,
            "scope": prev_receipt.as_ref().map(|r| r.scope.as_str()).filter(|s| !s.is_empty()),
            "reason": reason,
            "invalidated_at_ms": now_ms,
        });
        body[BODY_FAST_TRACK_INVALIDATED] = json!({
            "change_id": change_id,
            "previous_snapshot_hash": prev_snapshot,
            "reason": reason,
            "invalidated_at_ms": now_ms,
        });
        let mut ops = vec![
            CommitOp::PutNode {
                id: Some(fresh.id.clone()),
                tags,
                owner: preserve_node_owner(&fresh, caller),
                body,
            },
            CommitOp::EmitEvent {
                kind: EVENT_REVIEW_FAST_TRACK_INVALIDATED.into(),
                target: fresh.id.clone(),
                payload: inv_payload,
                actor: caller.principal.clone(),
            },
        ];
        if let Some(tid) = self.live_task_thread_id(&fresh)? {
            let aid = next_node_id(now_ms);
            let channel = current_task_channel(&fresh);
            let text = format!(
                "[task] {} fast-track approval invalidated; falling back to 1/1 review: {reason}",
                fresh.id
            );
            append_audit_post_ops(
                &mut ops,
                &caller.principal,
                &aid,
                &fresh.id,
                Some(tid.as_str()),
                channel.as_deref(),
                text,
            )
            .map_err(|e| format!("failed building fast-track invalidation audit post: {e}"))?;
        }
        let pre = [Precondition::NodeVersion { id: fresh.id.clone(), expected: fresh.version }];
        self.store
            .commit_as(caller, &pre, &ops)
            .map_err(|e| format!("failed invalidating fast-track approval on '{task_id}': {e}"))?;
        Ok(true)
    }

    /// Evaluates eligible `status:in_review` tasks against `[swarm.review_fast_track]` before
    /// promotions and `task_review` pool dispatch. Fails closed (returning `false` and leaving the
    /// task in `status:in_review` for normal `1/1` reviewer dispatch) on any error or ambiguity.
    async fn try_fast_track_in_review(
        &self,
        caller: &Caller,
        cfg: &TaskDispatchConfig,
        nodes: &[Node],
        ledger: &DispatchLedger,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<bool, String> {
        if !cfg.review_fast_track.enabled || ledger.is_externally_paused() {
            return Ok(false);
        }
        let mut in_review: Vec<&Node> = nodes
            .iter()
            .filter(|n| {
                !n.deleted
                    && has_tag(&n.tags, TAG_TASK)
                    && status_of(&n.tags, &n.body).as_deref() == Some("in_review")
            })
            .collect();
        {
            let active_ids: HashSet<&str> = in_review.iter().map(|n| n.id.as_str()).collect();
            lock_or_recover(&self.fast_track_ineligible)
                .retain(|id, _| active_ids.contains(id.as_str()));
        }
        if in_review.is_empty() {
            return Ok(false);
        }
        let effective_ft = self.effective_fast_track_config(cfg, now_ms);
        in_review.sort_by(|a, b| {
            (task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
                task_priority(&b.body),
                task_created_ms(b),
                b.id.as_str(),
            ))
        });
        let review_roles: HashSet<String> = cfg
            .resolved_pools()
            .into_values()
            .filter(|p| p.binding == PoolBinding::TaskReview)
            .map(|p| p.role)
            .collect();

        let mut graph_changed = false;
        for task in in_review {
            if has_tag(&task.tags, TAG_MANUAL)
                || task_is_parked(task, ledger)
                || task_has_submitted_change(&task.body)
                || task_submitted_cl(&task.body).is_some()
                || task_is_terminal_done_resolved(&task.body)
                || task_is_diff_amend_mode(&task.body)
            {
                continue;
            }
            let explicit_req =
                task.body.get("required_approvals").and_then(Value::as_u64).map(|n| n as usize);
            if explicit_req == Some(0) {
                continue;
            }
            let desired = explicit_req.unwrap_or(cfg.default_required_approvals).max(1);
            if desired > 1 {
                continue;
            }
            let rec = ledger.tasks.get(&task.id);
            let has_review_slot = rec.is_some_and(|r| {
                r.role_slots.values().any(|s| {
                    review_roles.contains(&s.role)
                        || s.last_outcome == Some(RunOutcome::ChangesRequested)
                })
            });
            if has_review_slot {
                continue;
            }
            let review_ctx = self.collect_task_review_context(task, rec)?;
            if review_ctx.pinned_standing > 0 || !review_ctx.approvers.is_empty() {
                continue;
            }
            let task_dst = format!("node:{}", task.id);
            if !self
                .store
                .edge_list_kind(None, Some(&task_dst), Some(EDGE_REQUESTS_CHANGES))?
                .is_empty()
            {
                continue;
            }
            let Some(req) = DiffInspectRequest::from_task_body(&task.id, &task.body) else {
                continue;
            };
            if is_fast_track_invalidated_for(&task.body, &req.change_id) {
                continue;
            }
            let already_ineligible = lock_or_recover(&self.fast_track_ineligible)
                .get(&task.id)
                .is_some_and(|(ver, cid, mnt, mt)| {
                    *ver == task.version
                        && cid == &req.change_id
                        && *mnt == effective_ft.max_non_test_lines
                        && *mt == effective_ft.max_total_lines
                });
            if already_ineligible {
                continue;
            }

            let receipt = match inspect_and_evaluate(
                &effective_ft,
                self.diff_provider.0.as_ref(),
                &req,
                now_ms,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => {
                    lock_or_recover(&self.fast_track_ineligible).insert(
                        task.id.clone(),
                        (
                            task.version,
                            req.change_id,
                            effective_ft.max_non_test_lines,
                            effective_ft.max_total_lines,
                        ),
                    );
                    continue;
                }
            };

            let state_receipt = match FastTrackStateReceipt::build(
                &task.id,
                task.version,
                &effective_ft,
                &caller.principal,
                receipt.clone(),
            ) {
                Ok(sr) => sr,
                Err(_) => continue,
            };
            if commit_fast_track_state_receipt(&self.store, caller, &state_receipt).is_err() {
                continue;
            }

            let tags = replace_status_tag(&task.tags, "approved");
            let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
            body["status"] = json!("approved");
            body[BODY_FAST_TRACK_APPROVAL] = json!(receipt);
            let ft_payload = json!({
                "task_id": task.id,
                "owner": task.owner,
                "receipt": receipt,
                "summary": receipt.summary,
            });
            let approved_payload = json!({
                "task_id": task.id,
                "owner": task.owner,
                "approvers": Vec::<String>::new(),
                "required_approvals": desired,
                "fast_track": true,
                "change_id": receipt.change_id,
                "snapshot_hash": receipt.snapshot_hash,
                "summary": receipt.summary,
            });
            let mut ops = vec![
                CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags,
                    owner: preserve_node_owner(task, caller),
                    body,
                },
                CommitOp::EmitEvent {
                    kind: EVENT_REVIEW_FAST_TRACK_APPROVED.into(),
                    target: task.id.clone(),
                    payload: ft_payload,
                    actor: caller.principal.clone(),
                },
                CommitOp::EmitEvent {
                    kind: EVENT_TASK_APPROVED.into(),
                    target: task.id.clone(),
                    payload: approved_payload,
                    actor: caller.principal.clone(),
                },
            ];
            if let Some(tid) = self.live_task_thread_id(task)? {
                let aid = next_node_id(now_ms);
                let channel = current_task_channel(task);
                let text = format!(
                    "[task] {} {} (change_id={}, snapshot={})",
                    task.id, receipt.summary, receipt.change_id, receipt.snapshot_hash
                );
                if let Err(e) = append_audit_post_ops(
                    &mut ops,
                    &caller.principal,
                    &aid,
                    &task.id,
                    Some(tid.as_str()),
                    channel.as_deref(),
                    text,
                ) {
                    eprintln!(
                        "[task_dispatch] fast-track audit post build failed for '{}': {e}; falling back to 1/1 review",
                        task.id
                    );
                    lock_or_recover(&self.fast_track_ineligible).insert(
                        task.id.clone(),
                        (
                            task.version,
                            req.change_id,
                            effective_ft.max_non_test_lines,
                            effective_ft.max_total_lines,
                        ),
                    );
                    continue;
                }
            }
            let pre = vec![Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
            let store = self.store.clone();
            let commit_caller = caller.clone();
            let commit_res =
                tokio::task::spawn_blocking(move || store.commit_as(&commit_caller, &pre, &ops))
                    .await
                    .map_err(|e| format!("fast-track commit task panicked: {e}"))?;
            match commit_res {
                Ok(_) => {
                    report.fast_tracked.push(task.id.clone());
                    graph_changed = true;
                }
                Err(CommitError::PreconditionFailed(_)) => {
                    graph_changed = true;
                }
                Err(err) => {
                    eprintln!(
                        "[task_dispatch] fast-track commit rejected for '{}': {err}; falling back to 1/1 review",
                        task.id
                    );
                    lock_or_recover(&self.fast_track_ineligible).insert(
                        task.id.clone(),
                        (
                            task.version,
                            req.change_id,
                            effective_ft.max_non_test_lines,
                            effective_ft.max_total_lines,
                        ),
                    );
                }
            }
        }
        Ok(graph_changed)
    }

    fn commit_done_without_submit(
        &self,
        caller: &Caller,
        fresh: &Node,
        resolution: Option<&str>,
    ) -> Result<(), String> {
        let pinned = pinned_tags_for_caller(
            &self.store,
            &fresh.id,
            &caller.principal,
            &fresh.tags,
            &[TAG_PARKED, TAG_CIRCUIT_OPEN],
        );
        let parked_pinned = pinned.contains(TAG_PARKED);
        let circuit_pinned = pinned.contains(TAG_CIRCUIT_OPEN);
        let mut tags = replace_status_tag(&fresh.tags, "done");
        if !parked_pinned {
            tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
        }
        if !circuit_pinned {
            tags.retain(|t| !t.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN));
        }
        if (resolution == Some(RESOLUTION_SUPERSEDED) || task_superseded_by(&fresh.body).is_some())
            && !has_tag(&tags, crate::dedup::TAG_SUPERSEDED)
        {
            tags.push(crate::dedup::TAG_SUPERSEDED.to_string());
        }
        let cur_waits = crate::waiting::collect_waiting_tags(&fresh.tags);
        let wait_delta = crate::waiting::WaitTagDelta::from_sets(&cur_waits, &BTreeSet::new())?;
        let wait_tag_sources = if wait_delta.removed.is_empty() {
            BTreeMap::new()
        } else {
            crate::waiting::load_waiting_tag_sources(&self.store, &fresh.id)
        };
        wait_delta.apply_to_tags(&mut tags);
        tags.retain(|t| !crate::waiting::is_attention_tag(t));
        tags = normalize_tags(&tags).unwrap_or(tags);
        let mut body = if fresh.body.is_object() { fresh.body.clone() } else { json!({}) };
        if let Some(obj) = body.as_object_mut() {
            for key in [
                "last_canary_deferred",
                "next_canary_retry_at_ms",
                "last_submit_error",
                "needs_redispatch",
                "promotion_receipt",
                "active_form",
                "active_form_at_ms",
                "blocked_kind",
                "blocked_reason",
            ] {
                obj.remove(key);
            }
            if !parked_pinned {
                obj.remove("parked_reason");
                obj.remove("parked_stage");
            }
            if !circuit_pinned {
                obj.remove("circuit_open");
            }
        }
        let completed_ms = now_epoch_ms();
        body["status"] = json!("done");
        if let Some(res) = resolution {
            body["resolution"] = json!(res);
        }
        body["completed_at_ms"] = json!(completed_ms);
        body["updated_at_ms"] = json!(completed_ms);
        let pre = [Precondition::NodeVersion { id: fresh.id.clone(), expected: fresh.version }];
        let mut ops = vec![CommitOp::PutNode {
            id: Some(fresh.id.clone()),
            tags,
            owner: preserve_node_owner(fresh, caller),
            body,
        }];
        if !wait_delta.is_empty() {
            let fallback = crate::waiting::node_wait_requester(fresh);
            ops.extend(wait_delta.event_ops(&crate::waiting::WaitEventCtx {
                node_id: &fresh.id,
                actor: &caller.principal,
                resolved_by: None,
                open_reason: None,
                resolve_reason: Some(crate::waiting::WAIT_REASON_CLOSED),
                tag_sources: Some(&wait_tag_sources),
                fallback_requester: fallback.as_deref(),
                wake_via_lifecycle: false,
            }));
        }
        self.store
            .commit_as(caller, &pre, &ops)
            .map(|_| ())
            .map_err(|e| format!("failed updating task '{}': {e}", fresh.id))
    }

    /// Completes an approved task directly to `status:done` in-process (zero subprocess promotion
    /// gate; submission and canary/LKG promotion belong solely to `flywheel::promote_train`).
    async fn complete_approved_task(
        &self,
        approved_task: &Node,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let task_id = approved_task.id.as_str();
        let sub_cl = task_effective_submitted_cl(approved_task, ledger);
        if sub_cl.is_none() {
            if let Some(resolution) = task_terminal_done_resolution(&approved_task.body) {
                let _lg = lock_or_recover(&self.ledger_lock);
                if task_has_already_shipped_pending_conflict(approved_task, resolution) {
                    let reason = format!(
                        "task '{task_id}' sets resolution=\"{RESOLUTION_ALREADY_SHIPPED}\" while pending_cl is still set; clear pending_cl or resolution"
                    );
                    return self.handle_task_failure(
                        caller,
                        ledger,
                        saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id,
                            reason: &reason,
                            kind: FailureKind::Submit,
                            apply_backoff: true,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        report,
                    );
                }
                let mut closed = false;
                if let Some(fresh) = self.store.node_get(task_id)? {
                    let fresh_status = status_of(&fresh.tags, &fresh.body);
                    let still_closeable = fresh_status.as_deref() == Some("approved")
                        || (!self.cfg.require_review_approval
                            && fresh_status.as_deref() == Some("in_review"));
                    if !fresh.deleted
                        && still_closeable
                        && task_submitted_cl(&fresh.body).is_none()
                        && task_terminal_done_resolution(&fresh.body) == Some(resolution)
                        && !task_has_already_shipped_pending_conflict(&fresh, resolution)
                    {
                        self.commit_done_without_submit(caller, &fresh, Some(resolution))?;
                        closed = true;
                    }
                }
                if closed {
                    if let Some(rec) = ledger.tasks.get_mut(task_id) {
                        rec.clear_terminal_park_state();
                        rec.last_error = None;
                        rec.pending_cl = None;
                    }
                    self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                    self.release_task_lock(caller, task_id);
                    if resolution == RESOLUTION_ALREADY_SHIPPED {
                        report.skipped_already_shipped.push(task_id.to_string());
                    } else {
                        report.skipped_terminal_resolution.push(task_id.to_string());
                    }
                }
                return Ok(());
            }
            if !task_has_submitted_change(&approved_task.body)
                && task_is_diff_amend_mode(&approved_task.body)
            {
                let _lg = lock_or_recover(&self.ledger_lock);
                let Some(fresh) = self.store.node_get(task_id)? else {
                    return Ok(());
                };
                let fresh_status = status_of(&fresh.tags, &fresh.body);
                let still_closeable = fresh_status.as_deref() == Some("approved")
                    || (!self.cfg.require_review_approval
                        && fresh_status.as_deref() == Some("in_review"));
                if fresh.deleted
                    || !still_closeable
                    || task_has_submitted_change(&fresh.body)
                    || task_submitted_cl(&fresh.body).is_some()
                    || !task_is_diff_amend_mode(&fresh.body)
                {
                    return Ok(());
                }
                let check = validate_diff_amend_closeout(&fresh.tags, &fresh.body)
                    .and_then(|()| verify_amend_hold_pending_authorized(&self.store, &fresh, ledger));
                if let Err(err) = check {
                    let reason = format!("task '{task_id}' failed amend closeout: {err}");
                    return self.handle_task_failure(
                        caller,
                        ledger,
                        saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id,
                            reason: &reason,
                            kind: FailureKind::Submit,
                            apply_backoff: true,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        report,
                    );
                }
                self.commit_done_without_submit(caller, &fresh, None)?;
                if let Some(rec) = ledger.tasks.get_mut(task_id) {
                    rec.clear_terminal_park_state();
                    rec.last_error = None;
                    rec.pending_cl = None;
                }
                self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                self.release_task_lock(caller, task_id);
                report.skipped_amend_closeout.push(task_id.to_string());
                return Ok(());
            }
        }

        let fast_track_err = if sub_cl.is_none() {
            if task_has_submitted_change(&approved_task.body) {
                None
            } else if self.has_active_external_pause(&caller.principal).unwrap_or(true) {
                report.deferred_promotions.push(task_id.to_string());
                return Ok(());
            } else {
                self.verify_fast_track_before_submit(approved_task).await.err()
            }
        } else {
            None
        };
        let _lg = lock_or_recover(&self.ledger_lock);
        if let Some(reason) = fast_track_err {
            if self.invalidate_fast_track_task(caller, task_id, &reason, now_ms)? {
                report.fast_track_invalidated.push(task_id.to_string());
            }
            return Ok(());
        }

        if let Some(rec) = ledger.tasks.get_mut(task_id) {
            rec.clear_terminal_park_state();
            rec.last_error = None;
            if let Some(cl) = sub_cl {
                rec.submitted_cl = Some(cl);
                rec.pending_cl = None;
            } else if task_has_submitted_change(&approved_task.body) {
                rec.pending_cl = None;
            }
        }
        ledger.global_canary_failures = 0;
        let cleared_canary_circuit =
            ledger.circuit_open && !ledger.circuit_opened_by_external_pause;
        if cleared_canary_circuit {
            let ext_paused = ledger.external_pause_active
                || self.has_active_external_pause(&caller.principal).unwrap_or(false);
            if ext_paused {
                ledger.external_pause_active = true;
                ledger.circuit_opened_by_external_pause = true;
            } else {
                ledger.circuit_open = false;
                ledger.circuit_opened_at_ms = None;
                ledger.circuit_reason = None;
            }
            clear_held_canary_backoffs(ledger);
        }
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;
        if cleared_canary_circuit && !ledger.is_externally_paused() {
            let _ = self.store.emit_event(
                caller,
                EVENT_TASK_DISPATCH_RESUME,
                &self.cfg.escalation_target,
                Some(json!({
                    "source": "canary_repair_promoted",
                    "task_id": task_id,
                    "resumed_at_ms": now_ms,
                })),
            );
        }
        if let Some(fresh) = self.store.node_get(task_id)? {
            if !fresh.deleted {
                self.transition_task_status(caller, &fresh, "done", &[], |body| {
                    let has_sub = sub_cl.is_some() || task_has_submitted_change(body);
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("last_canary_deferred");
                        obj.remove("last_canary_error");
                        obj.remove("next_canary_retry_at_ms");
                        obj.remove("last_submit_error");
                        obj.remove("needs_redispatch");
                        obj.remove("parked_stage");
                        if obj.contains_key("canary_failures") {
                            obj.insert("canary_failures".into(), json!(0));
                        }
                        if has_sub {
                            obj.remove("pending_change");
                            obj.remove("pending_cl");
                        }
                        if sub_cl.is_some() {
                            obj.remove("submitted_cl");
                        }
                    }
                    if let Some(cl) = sub_cl {
                        body["submitted_change"] = json!(cl);
                        body["cl_verified"] = json!(true);
                    }
                    body["promoted_at_ms"] = json!(now_epoch_ms());
                })?;
            }
        }
        self.release_task_lock(caller, task_id);
        let mut ev_payload = json!({ "task_id": task_id });
        if let Some(cl) = sub_cl {
            ev_payload["submitted_change"] = json!(cl);
        }
        let _ = self.store.emit_event(
            caller,
            EVENT_TASK_PROMOTED,
            &format!("node:{task_id}"),
            Some(ev_payload),
        );
        report.promoted.push(task_id.to_string());
        Ok(())
    }

    /// Runs one bounded dispatch & promotion sweep.
    pub async fn run_once(&self) -> Result<DispatchSweepReport, String> {
        self.run_sweep(false, now_epoch_ms()).await
    }

    /// Runs one bounded dispatch & promotion sweep evaluated at an explicit epoch-ms clock.
    pub async fn run_once_at(&self, now_ms: i64) -> Result<DispatchSweepReport, String> {
        self.run_sweep(false, now_ms).await
    }

    async fn run_sweep(
        &self,
        spawn_bg_maintenance: bool,
        now_ms: i64,
    ) -> Result<DispatchSweepReport, String> {
        let res = self.run_sweep_inner(spawn_bg_maintenance, now_ms).await;
        if let Err(ref err) = res {
            lock_or_recover(&self.dag_reconcile).note_sweep_error(err);
        }
        res
    }

    async fn run_sweep_inner(
        &self,
        spawn_bg_maintenance: bool,
        now_ms: i64,
    ) -> Result<DispatchSweepReport, String> {
        let caller = self.caller();
        let eff_cfg = self.effective_config();
        let dispatch_disabled = self.cfg.enabled && !eff_cfg.enabled;
        let spawn_state_dir = self.spawn.config().state_dir;
        let (
            mut nodes,
            mut edges,
            mut ledger,
            mut saved_snapshot,
            mut plan,
            mut report,
            supervisor_restarted,
            cancelled_stops,
            mut dag_session,
        ) = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let (mut nodes, mut edges, mut lock_index, mut running_workers) =
                self.snapshot_graph()?;
            let mut ledger = self.load_ledger()?;
            let mut saved_snapshot = Some(ledger.clone());
            let pre_paused = ledger.is_externally_paused();
            let pre_circuit_open = ledger.is_canary_circuit_open();
            self.apply_external_pause_override(&caller, &mut ledger, &mut saved_snapshot, now_ms)?;
            if self.apply_upgrade_circuit_auto_clear(
                &caller,
                &mut ledger,
                &mut saved_snapshot,
                now_ms,
            )? {
                let fresh = self.snapshot_graph()?;
                nodes = fresh.0;
                edges = fresh.1;
                lock_index = fresh.2;
                running_workers = fresh.3;
            }

            let supervisor_restarted =
                ledger.active_boot_token.as_deref() != Some(self.boot_token.as_str());
            let mut report = DispatchSweepReport {
                swept_at_ms: now_ms,
                ..Default::default()
            };
            let resolved_pools = eff_cfg.resolved_pools();
            let mut released_resume_locks = Vec::new();
            let mut cancelled_stops = Vec::new();
            self.ingest_role_wake_events(&resolved_pools, &mut ledger)?;
            // Consume any fresh authorized `circuit_reset_at_ms` before `reconcile_role_slots` so a
            // manually stopped task retried by an operator clears its worker stop latch first
            // instead of re-parking on the stale `user_stopped` bit.
            self.reconcile_terminal_park_state(&mut ledger, &mut released_resume_locks);
            self.reconcile_role_slots(ReconcileCtx {
                caller: &caller,
                cfg: &eff_cfg,
                pools: &resolved_pools,
                ledger: &mut ledger,
                running_workers: &mut running_workers,
                supervisor_restarted,
                now_ms,
                report: &mut report,
                released_resume_locks: &mut released_resume_locks,
                cancelled_stops: &mut cancelled_stops,
            })?;
            self.reconcile_terminal_park_state(&mut ledger, &mut released_resume_locks);
            for tid in released_resume_locks {
                self.release_task_lock(&caller, &tid);
            }
            let mut dag_session =
                lock_or_recover(&self.dag_reconcile).begin_sweep(BeginReconcileInput {
                    cfg: &eff_cfg,
                    pools: &resolved_pools,
                    nodes: &nodes,
                    edges: &edges,
                    ledger: &ledger,
                    pre_paused,
                    pre_circuit_open,
                    state_dir: spawn_state_dir.as_deref(),
                    probe: &self.resource_probe,
                    now_ms,
                });
            if let Some(trigger) = dag_session.trigger.filter(|_| !dispatch_disabled) {
                let (changed, rel) = run_unlock_pass(
                    UnlockPassInput {
                        store: &self.store,
                        caller: &caller,
                        cfg: &eff_cfg,
                        nodes: &nodes,
                        edges: &edges,
                        ledger: &ledger,
                        running_workers: &running_workers,
                        trigger,
                        recover_workerless_in_progress: supervisor_restarted
                            || trigger.is_boot_or_recovery(),
                    },
                    &mut dag_session,
                );
                for tid in rel {
                    self.release_task_lock(&caller, &tid);
                }
                if changed {
                    (nodes, edges, lock_index, running_workers) = self.snapshot_graph()?;
                    self.augment_live_slot_pids(&ledger, &mut running_workers);
                }
            }

            let plan = plan_dispatch_cycle(
                now_ms,
                &eff_cfg,
                &nodes,
                &lock_index,
                &edges,
                &running_workers,
                &ledger,
            );
            if supervisor_restarted
                && (!plan.stale_failures.is_empty()
                    || !plan.promotions.is_empty()
                    || !plan.dispatches.is_empty()
                    || ledger != DispatchLedger::default())
            {
                ledger.active_boot_token = Some(self.boot_token.clone());
            }
            self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
            report.active_in_flight = plan.active_in_flight;
            report.deferred_lock_conflicts = plan.deferred_lock_conflicts.clone();
            report.deferred_scope_conflicts = plan.deferred_scope_conflicts.clone();
            report.deferred_wip_cap = plan.deferred_wip_cap.clone();
            report.deferred_blocked = plan.deferred_blocked.clone();
            report.deferred_cooldown = plan.deferred_cooldown.clone();
            report.quota_scale_caps = plan.quota_scale_caps.clone();
            report.global_circuit_open = ledger.circuit_open;
            report.global_circuit_reason = ledger.circuit_reason.clone();
            (
                nodes,
                edges,
                ledger,
                saved_snapshot,
                plan,
                report,
                supervisor_restarted,
                cancelled_stops,
                dag_session,
            )
        };

        if !cancelled_stops.is_empty() {
            let spawn_cfg = self.spawn.config();
            let grace = spawn_cfg.stop_grace;
            let stop_state_dir = spawn_cfg.state_dir;
            for (principal, pid, trace_id, preserve_ckpt) in cancelled_stops {
                let reason = if preserve_ckpt {
                    STOP_REASON_SUPERVISOR_CONTROL
                } else {
                    "task_cancelled_or_blocked"
                };
                if self.spawn.is_running(&principal) {
                    let _ = self
                        .spawn
                        .tool_stop(AgentStopArgs {
                            principal: principal.clone(),
                            delete: Some(false),
                            reason: Some(reason.into()),
                        })
                        .await;
                } else if let Some(trace_id) = trace_id {
                    let resolved_pid = pid.or_else(|| {
                        canonical_actor_id(&principal)
                            .ok()
                            .and_then(|aid| self.store.node_get(&aid).ok().flatten())
                            .and_then(|n| n.body.pointer("/meta/pid").and_then(Value::as_u64))
                            .and_then(|p| u32::try_from(p).ok())
                    });
                    if let Some(pid) = resolved_pid {
                        let _ = tokio::task::spawn_blocking(move || {
                            terminate_pool_child_pid(pid, &trace_id, grace)
                        })
                        .await;
                    }
                }
                if !preserve_ckpt {
                    remove_checkpoint_for_principal(stop_state_dir.as_deref(), &principal);
                }
            }
        }

        for orphan_lock_id in &plan.orphan_locks {
            self.release_lock_node(&caller, orphan_lock_id);
        }

        if !plan.stale_failures.is_empty() {
            let _lg = lock_or_recover(&self.ledger_lock);
            ledger = self.load_ledger()?;
            saved_snapshot = Some(ledger.clone());
            for stale in &plan.stale_failures {
                if self
                    .store
                    .node_get(&stale.task_id)
                    .ok()
                    .flatten()
                    .is_some_and(|n| is_task_user_stopped(&n))
                {
                    continue;
                }
                let slot_outcome = ledger
                    .tasks
                    .get(&stale.task_id)
                    .and_then(|r| r.role_slots.values().find(|s| s.principal == stale.worker_id))
                    .and_then(|s| s.last_outcome);
                let slot_explicitly_failed = slot_outcome == Some(RunOutcome::Failed);
                let slot_interrupted = slot_outcome == Some(RunOutcome::Interrupted);
                if !slot_explicitly_failed
                    && task_has_pending_tool_access(&self.store, &stale.task_id)?
                {
                    continue;
                }
                if (supervisor_restarted && !slot_explicitly_failed) || slot_interrupted {
                    self.recover_interrupted_worker_task(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        &stale.task_id,
                        &stale.worker_id,
                    )?;
                    dag_session.record_recovered_ip(&stale.task_id);
                } else {
                    let reason = ledger
                        .tasks
                        .get(&stale.task_id)
                        .and_then(|r| {
                            r.role_slots.values().find(|s| s.principal == stale.worker_id)
                        })
                        .and_then(|s| s.last_error.clone())
                        .filter(|e| e.contains("pause-checkpoint resumes"))
                        .unwrap_or_else(|| self.worker_exit_reason(&stale.worker_id));
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &stale.task_id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: false,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        &mut report,
                    )?;
                }
            }
        }

        // Evaluate diff-verified small-UI/doc review fast-track BEFORE promotions and reviewer
        // pool dispatch so eligible `status:in_review` tasks advance straight to `submit ->
        // canary -> promote` in this same sweep without spawning a `reviewer-task-*` process.
        if self
            .try_fast_track_in_review(&caller, &eff_cfg, &nodes, &ledger, now_ms, &mut report)
            .await?
        {
            let _lg = lock_or_recover(&self.ledger_lock);
            let fresh = self.snapshot_graph()?;
            nodes = fresh.0;
            edges = fresh.1;
            let lock_index = fresh.2;
            let mut running_workers = fresh.3;
            ledger = self.load_ledger()?;
            saved_snapshot = Some(ledger.clone());
            self.augment_live_slot_pids(&ledger, &mut running_workers);
            plan = plan_dispatch_cycle(
                now_ms,
                &eff_cfg,
                &nodes,
                &lock_index,
                &edges,
                &running_workers,
                &ledger,
            );
            report.active_in_flight = plan.active_in_flight;
            report.deferred_lock_conflicts = plan.deferred_lock_conflicts.clone();
            report.deferred_scope_conflicts = plan.deferred_scope_conflicts.clone();
            report.deferred_wip_cap = plan.deferred_wip_cap.clone();
            report.deferred_blocked = plan.deferred_blocked.clone();
            report.deferred_cooldown = plan.deferred_cooldown.clone();
            report.quota_scale_caps = plan.quota_scale_caps.clone();
        }

        for approved_task in &plan.promotions {
            if ledger.is_externally_paused() {
                break;
            }
            if !task_promotion_allowed(approved_task, &eff_cfg, &ledger) {
                continue;
            }
            self.complete_approved_task(
                approved_task,
                &caller,
                &mut ledger,
                &mut saved_snapshot,
                now_ms,
                &mut report,
            )
            .await?;
        }

        // If Phase 1 cleaned orphan locks, promoted tasks, or processed stale failures, re-plan
        // Phase 2 dispatches against the updated graph and ledger state.
        if !plan.orphan_locks.is_empty()
            || !plan.promotions.is_empty()
            || !plan.stale_failures.is_empty()
        {
            let _lg = lock_or_recover(&self.ledger_lock);
            let mut lock_index;
            let mut running_workers;
            (nodes, edges, lock_index, running_workers) = self.snapshot_graph()?;
            self.augment_live_slot_pids(&ledger, &mut running_workers);
            let circuit_cleared =
                dag_session.pre_circuit_open && !ledger.is_canary_circuit_open();
            if eff_cfg.dag_reconcile.enabled && dag_session.trigger.is_none() && circuit_cleared {
                dag_session.trigger = Some(DagReconcileReason::CircuitRecovery);
            }
            if let Some(trigger) = dag_session
                .trigger
                .filter(|_| !dispatch_disabled && (!report.promoted.is_empty() || circuit_cleared))
            {
                let (changed, _) = run_unlock_pass(
                    UnlockPassInput {
                        store: &self.store,
                        caller: &caller,
                        cfg: &eff_cfg,
                        nodes: &nodes,
                        edges: &edges,
                        ledger: &ledger,
                        running_workers: &running_workers,
                        trigger,
                        recover_workerless_in_progress: false,
                    },
                    &mut dag_session,
                );
                if changed {
                    (nodes, edges, lock_index, running_workers) = self.snapshot_graph()?;
                    self.augment_live_slot_pids(&ledger, &mut running_workers);
                }
            }
            plan = plan_dispatch_cycle(
                now_ms,
                &eff_cfg,
                &nodes,
                &lock_index,
                &edges,
                &running_workers,
                &ledger,
            );
            report.active_in_flight = plan.active_in_flight;
            report.deferred_lock_conflicts = plan.deferred_lock_conflicts.clone();
            report.deferred_scope_conflicts = plan.deferred_scope_conflicts.clone();
            report.deferred_wip_cap = plan.deferred_wip_cap.clone();
            report.deferred_blocked = plan.deferred_blocked.clone();
            report.deferred_cooldown = plan.deferred_cooldown.clone();
            report.quota_scale_caps = plan.quota_scale_caps.clone();
        }
        report.global_circuit_open = ledger.circuit_open;
        report.global_circuit_reason = ledger.circuit_reason.clone();

        let resolved_pools = eff_cfg.resolved_pools();
        let default_role = opt_trimmed_str(Some(&eff_cfg.default_worker_role))
            .unwrap_or("worker")
            .to_ascii_lowercase();
        let dispatch_quota_scale = QuotaScaleState::from_nodes_filtered(
            &nodes,
            !eff_cfg.quota_scale_disabled,
            &eff_cfg.disabled_quota_overlays,
        );
        let pool_ctrl = load_role_pool_control_state(&self.store)?;
        let node_by_id: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        for mut item in plan.dispatches {
            if (self.cfg.enabled && !eff_cfg.enabled) || ledger.is_externally_paused() {
                break;
            }
            let Some(task) = node_by_id.get(item.task_id.as_str()).copied() else {
                continue;
            };
            if ledger.is_canary_circuit_open() && !task_is_p0(task) {
                continue;
            }
            let Some(claim_pool) = item
                .role
                .as_deref()
                .and_then(|r| resolved_pools.get(r))
                .or_else(|| select_claim_pool(task, &resolved_pools, &default_role))
                .cloned()
            else {
                continue;
            };
            if pool_ctrl.blocks_pool(&claim_pool) {
                continue;
            }
            if !dag_session.can_admit_workers() {
                report.deferred_resource.push(item.task_id.clone());
                continue;
            }
            let model = item.model.clone().or_else(|| {
                let is_rework =
                    task_has_review_changes(&task.id, ledger.tasks.get(&task.id), &edges);
                claim_pool.resolve_model_for_node_with_rework(task, &eff_cfg, is_rework)
            });
            let lock_id = lock_node_id_for_task(&task.id);
            let mut next_tags = replace_status_tag(&task.tags, "in_progress");
            next_tags = normalize_tags(&next_tags).unwrap_or(next_tags);
            let mut next_body = if task.body.is_object() { task.body.clone() } else { json!({}) };
            let prior_rec = ledger.tasks.get(&task.id).cloned();
            let ledger_failures = prior_rec.as_ref().map_or(0, |r| r.consecutive_failures);
            let has_submitted_change = task_has_submitted_change(&task.body);
            let carried_pending_cl = task_pending_cl(&task.body).or_else(|| {
                if task_is_terminal_done_resolved(&task.body)
                    || task_submitted_cl(&task.body).is_some()
                {
                    None
                } else {
                    prior_rec
                        .as_ref()
                        .filter(|_| !has_submitted_change)
                        .and_then(|r| r.pending_cl.clone())
                }
            });
            let prior_ws_id = opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str))
                .map(str::to_string)
                .or_else(|| prior_rec.as_ref().and_then(|r| r.last_workspace_id.clone()));
            let prior_ws_path =
                opt_trimmed_str(task.body.get("workspace_path").and_then(Value::as_str))
                    .map(str::to_string)
                    .or_else(|| prior_rec.as_ref().and_then(|r| r.last_workspace_path.clone()));
            let prior_error = opt_trimmed_str(
                task.body.get("last_submit_error").and_then(Value::as_str),
            )
            .or_else(|| opt_trimmed_str(task.body.get("last_dispatch_error").and_then(Value::as_str)))
            .map(str::to_string)
            .or_else(|| prior_rec.as_ref().and_then(|r| r.last_error.clone()))
            .or_else(|| {
                last_claim_budget_exhaustion(task, &claim_pool.role, prior_rec.as_ref())
                    .map(|(_, summary)| summary.to_string())
            });
            let slot_key = role_slot_key(&claim_pool.role, 1);
            let prior_slot = prior_rec.as_ref().and_then(|r| r.role_slots.get(&slot_key)).cloned();
            let (mut resolved_worker_id, mut round, mut attempt, mut want_resume) =
                compute_claim_identity(&claim_pool, &task.id, prior_rec.as_ref());
            let mut resume_target = if want_resume {
                prior_slot
                    .as_ref()
                    .and_then(|s| {
                        resolve_resume_target(
                            s,
                            spawn_state_dir.as_deref(),
                            &claim_pool.target_scheme,
                            claim_pool.is_custom_cmd(),
                        )
                    })
                    .filter(|tp| {
                        claim_pool.is_custom_cmd()
                            || !is_local_tape_scheme(&claim_pool.target_scheme)
                            || is_readable_tape_file(Path::new(tp))
                    })
            } else {
                None
            };
            let mut resume_ckpt = if want_resume && resume_target.is_some() {
                prior_slot
                    .as_ref()
                    .filter(|s| s.last_outcome == Some(RunOutcome::Interrupted))
                    .and_then(|s| {
                        self.load_valid_slot_checkpoint(spawn_state_dir.as_deref(), s, &task.id)
                    })
            } else {
                None
            };
            let eff_ws_id = prior_ws_id.clone().or_else(|| {
                resume_ckpt.as_ref().and_then(|(_, c)| c.workspace_id.clone())
            });
            let eff_ws_path = prior_ws_path
                .as_deref()
                .filter(|p| Path::new(p).is_dir())
                .map(str::to_string)
                .or_else(|| resume_ckpt.as_ref().and_then(|(_, c)| c.cwd.clone()))
                .or_else(|| prior_ws_path.clone());
            let workspace_missing = claim_pool.workspace_mode != WorkspaceMode::None
                && eff_ws_path.as_deref().is_some_and(|p| {
                    let path = Path::new(p);
                    !(path.is_dir() && self.spawn.allows_child_cwd(path))
                });
            let is_aod_resume = prior_slot
                .as_ref()
                .and_then(|s| s.last_error.as_deref())
                == Some(AWAITING_TOOL_ACCESS_SUMMARY);
            if want_resume && (resume_target.is_none() || workspace_missing) {
                resume_target = None;
                resume_ckpt = None;
                if !is_aod_resume || workspace_missing {
                    let (fresh_id, fresh_round, fresh_attempt) =
                        compute_fresh_claim_identity(&claim_pool, &task.id, prior_rec.as_ref());
                    resolved_worker_id = fresh_id;
                    round = fresh_round;
                    attempt = fresh_attempt;
                    want_resume = false;
                }
            }
            item.worker_id = resolved_worker_id;
            if let Some(obj) = next_body.as_object_mut() {
                obj.remove("last_dispatch_deferred");
                obj.remove("needs_redispatch");
                obj.remove("circuit_open");
                obj.remove("parked_reason");
                obj.remove("parked_stage");
                if ledger_failures == 0 {
                    obj.remove("last_dispatch_error");
                    obj.remove("last_submit_error");
                    obj.remove("consecutive_failures");
                }
                if let Some(ref cl) = carried_pending_cl {
                    set_canonical_pending_change(obj, cl);
                }
                if let Some(ref ws_id) = prior_ws_id {
                    obj.entry("workspace_id").or_insert_with(|| json!(ws_id));
                }
                if let Some(ref ws_path) = prior_ws_path {
                    obj.entry("workspace_path").or_insert_with(|| json!(ws_path));
                }
            }
            next_body["status"] = json!("in_progress");
            next_body["auto_dispatched"] = json!(true);
            next_body["dispatched_worker"] = json!(item.worker_id);
            let mut prev_workers: Vec<String> = next_body
                .get("dispatched_workers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|s| opt_trimmed_str(Some(s)).map(str::to_string))
                .collect();
            if !prev_workers.iter().any(|w| w == &item.worker_id) {
                prev_workers.push(item.worker_id.clone());
            }
            next_body["dispatched_workers"] = json!(prev_workers);
            if let Some(ref m) = model {
                next_body["dispatched_model"] = json!(m);
            }
            next_body["sandbox_tier"] = json!(claim_pool.sandbox_tier());
            next_body["file_scopes"] = json!(item.scopes);

            let lock_mode =
                if claim_pool.is_isolated() { LockMode::Shared } else { LockMode::Exclusive };
            let mut lock_body = json!({
                "paths": item.scopes,
                "mode": lock_mode,
                "task_id": task.id,
                "worker": item.worker_id,
                "ttl_ms": self.cfg.lock_ttl_ms,
            });
            if self.cfg.lock_ttl_ms > 0 {
                lock_body["expires_at_ms"] = json!(now_ms.saturating_add(self.cfg.lock_ttl_ms));
            }
            let ops = vec![
                CommitOp::PutNode {
                    id: Some(lock_id.clone()),
                    tags: vec![TAG_LOCK.into()],
                    owner: caller.principal.clone(),
                    body: lock_body,
                },
                CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: caller.principal.clone(),
                    dst: Handle::Node(lock_id),
                    kind: Some(EDGE_KIND_CLAIMS.into()),
                },
                CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags: next_tags,
                    owner: preserve_node_owner(task, &caller),
                    body: next_body,
                },
            ];
            let pre =
                vec![Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
            match self.store.commit_as(&caller, &pre, &ops) {
                Ok(_) => {}
                Err(CommitError::PreconditionFailed(msg)) => {
                    eprintln!(
                        "[task_dispatch] task '{}' claim CAS conflict skipped ({msg}); will re-read on next sweep",
                        task.id
                    );
                    continue;
                }
                Err(err) => {
                    let moved_past_todo = match self.store.node_get(&task.id)? {
                        None => true,
                        Some(fresh) => {
                            let st = status_of(&fresh.tags, &fresh.body);
                            let st = st.as_deref().unwrap_or("todo");
                            fresh.deleted
                                || !(st == "todo"
                                    || (st == "in_progress"
                                        && (task_needs_redispatch(&fresh.body)
                                            || item.resumed
                                            || is_pending_claim_resume(
                                                &fresh.id,
                                                &HashSet::new(),
                                                &ledger,
                                            ))))
                        }
                    };
                    if moved_past_todo {
                        eprintln!(
                            "[task_dispatch] task '{}' claim race skipped ({err}); task moved past todo",
                            task.id
                        );
                        continue;
                    }
                    let err_str = err.to_string();
                    if let Some(deferral) = classify_transient_veto(&err_str) {
                        eprintln!("[task_dispatch] task '{}' claim deferred ({err_str})", task.id);
                        match deferral {
                            DispatchDeferral::PoolCap => {
                                report.deferred_pool_cap.push(task.id.clone());
                            }
                            DispatchDeferral::Cooldown => {
                                report.deferred_cooldown.push(task.id.clone());
                            }
                            DispatchDeferral::Resource => {
                                dag_session.record_resource_error(&err_str);
                                report.deferred_resource.push(task.id.clone());
                            }
                        }
                        continue;
                    }
                    let reason = format!("claim commit failed: {err_str}");
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &task.id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: true,
                            release_lock: false,
                            best_effort_node_update: true,
                        },
                        &mut report,
                    )?;
                    continue;
                }
            }

            if !want_resume || resume_target.is_none() {
                if let Some(ref ps) = prior_slot {
                    remove_checkpoint_for_principal(spawn_state_dir.as_deref(), &ps.principal);
                }
            }
            let eff_pending_cl = if task_is_terminal_done_resolved(&task.body)
                || task_submitted_cl(&task.body).is_some()
                || has_submitted_change
            {
                None
            } else {
                resume_ckpt
                    .as_ref()
                    .and_then(|(_, c)| c.pending_cl.clone())
                    .or_else(|| carried_pending_cl.clone())
            };
            let session_id = if want_resume && resume_target.is_some() {
                prior_slot
                    .as_ref()
                    .and_then(|s| s.session_id.clone())
                    .unwrap_or_else(|| item.worker_id.clone())
            } else {
                item.worker_id.clone()
            };
            let trace_id = next_role_trace_id(&item.worker_id, round, now_ms);
            item.resumed = resume_target.is_some();
            let (mut cwd, workspace, reused_ws) = self.resolve_pool_workspace(
                &claim_pool,
                &task.id,
                attempt,
                eff_ws_path.as_deref(),
            );
            if cwd.is_none() && workspace.is_none() {
                cwd = resume_ckpt
                    .as_ref()
                    .and_then(|(_, c)| c.cwd.as_deref())
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir() && self.spawn.allows_child_cwd(p));
            }
            let reused_ws_path = reused_ws.then_some(eff_ws_path.as_deref()).flatten();
            let retry_ctx = RetryContext {
                attempt,
                pending_cl: eff_pending_cl.as_deref(),
                workspace_id: eff_ws_id.as_deref(),
                workspace_path: eff_ws_path.as_deref(),
                reused_workspace: reused_ws,
                last_error: prior_error.as_deref(),
            };
            let mut prompt = format_worker_prompt(
                task,
                &item.worker_id,
                &item.scopes,
                self.cfg.require_review_approval,
                &retry_ctx,
            );
            if want_resume {
                let ctx_note =
                    if resume_target.is_some() { "resumed" } else { "unavailable; fresh tape" };
                let was_interrupted = prior_slot
                    .as_ref()
                    .and_then(|s| s.last_outcome)
                    == Some(RunOutcome::Interrupted);
                prompt = if was_interrupted {
                    let brief = resume_ckpt
                        .as_ref()
                        .map(|(_, c)| format!("\n\n{}", format_rehydration_brief(c)))
                        .unwrap_or_default();
                    let aod_note = if prior_slot
                        .as_ref()
                        .and_then(|s| s.last_error.as_deref())
                        == Some(AWAITING_TOOL_ACCESS_SUMMARY)
                    {
                        " Pending `tool_access_request` approval is no longer open; inspect its resolved inbox decision (`node_query`/`node_get`) and retry within the granted scope or adapt on denial/expiry."
                    } else {
                        ""
                    };
                    format!(
                        "Round {round} continuation on task `{}` (prior worker was cleanly interrupted; prior session context {ctx_note}).\nContinue from your existing workspace edits and prior session without repeating completed work, verify, and move the task to `status:in_review`.{aod_note}{brief}\n\n{prompt}",
                        task.id,
                    )
                } else if matches!(
                    prior_slot.as_ref().and_then(|s| s.last_outcome),
                    Some(RunOutcome::Failed | RunOutcome::Retired)
                ) {
                    format!(
                        "Round {round} continuation on task `{}` (prior worker exited before review handoff; prior session context {ctx_note}).\nContinue from your existing workspace edits and prior session without repeating completed work, address any prior failure noted below, verify, and move the task to `status:in_review`.\n\n{prompt}",
                        task.id,
                    )
                } else {
                    format!(
                        "Round {round} follow-up on task `{}` (returned to `in_progress` after review; prior session context {ctx_note}).\nInspect the latest review feedback/comments on the task thread, address all requested changes, re-verify, and move the task back to `status:in_review`.\n\n{prompt}",
                        task.id,
                    )
                };
            }
            let mut consumed_prior_pp_ckpt = None;
            if let Some(ref ps) = prior_slot {
                if ps.principal != item.worker_id
                    && !matches!(
                        ps.last_outcome,
                        Some(RunOutcome::Completed | RunOutcome::HandedOff)
                    )
                {
                    if let Ok(Some(pp_ckpt)) =
                        crate::actor_bridge::load_unconsumed_pre_promote_checkpoint(
                            &self.store,
                            &ps.principal,
                        )
                    {
                        if pp_ckpt.active_task_id.as_deref() == Some(task.id.as_str()) {
                            prompt = format!(
                                "{}\n\n{prompt}",
                                crate::actor_bridge::format_pre_promote_resume_brief(&pp_ckpt)
                            );
                            consumed_prior_pp_ckpt = Some((ps.principal.clone(), pp_ckpt.key()));
                        }
                    }
                }
            }
            let forwarded_tags = collect_forwarded_scope_tags(task);
            let spec_res = build_pool_child_spec(PoolSpawnRequest {
                pool: &claim_pool,
                scope_kind: PoolScope::Task,
                scope_id: &task.id,
                principal: &item.worker_id,
                seat: 1,
                round,
                attempt,
                trace_id: &trace_id,
                session_id: &session_id,
                resume_target: resume_target.as_deref(),
                model: model.as_deref(),
                prompt,
                cwd,
                workspace,
                reused_workspace_id: reused_ws.then_some(eff_ws_id.as_deref()).flatten(),
                pending_cl: eff_pending_cl.as_deref(),
                file_scopes: &item.scopes,
                channel: extract_task_channel(task),
                extra_tags: &forwarded_tags,
            });
            let known_collided = prior_rec
                .as_ref()
                .map(|r| r.collided_workspace_ids.clone())
                .unwrap_or_default();
            let pre_spawn_seq = self.store.head_seq().unwrap_or(0);
            let (spawn_res, newly_collided) = match spec_res {
                Ok(spec) => {
                    if want_resume && self.actor_last_turn_error(&item.worker_id).is_some() {
                        let _ = crate::actors::actor_patch_meta(
                            &self.store,
                            &Caller::new(&item.worker_id),
                            &item.worker_id,
                            [("last_turn_error".into(), None)],
                            None,
                        );
                    }
                    self.spawn_with_workspace_disambiguation(
                        &task.id,
                        attempt,
                        spec,
                        &known_collided,
                    )
                    .await
                }
                Err(err) => (Err(err), Vec::new()),
            };
            match spawn_res {
                Ok(reply) => {
                    if let Some((ref ckpt_path, ref ckpt)) = resume_ckpt {
                        remove_checkpoint_if_trace(ckpt_path, &ckpt.trace_id);
                    }
                    if let Some((ref pp_principal, pp_key)) = consumed_prior_pp_ckpt {
                        let _ = crate::actor_bridge::mark_pre_promote_checkpoint_consumed(
                            &self.store,
                            pp_principal,
                            pp_key,
                        );
                    }
                    let spawned_pid = reply.get("pid").and_then(Value::as_u64).map(|p| p as u32);
                    let spawned_ws_id = opt_trimmed_str(
                        reply
                            .get("workspace_id")
                            .or_else(|| reply.get("workspace").and_then(|w| w.get("id")))
                            .and_then(Value::as_str),
                    )
                    .map(str::to_string)
                    .or_else(|| reused_ws_path.and(eff_ws_id.as_deref()).map(str::to_string));
                    let spawned_ws_path = opt_trimmed_str(
                        reply
                            .get("workspace")
                            .and_then(|w| w.get("path"))
                            .or_else(|| {
                                (spawned_ws_id.is_some() || reused_ws_path.is_some())
                                    .then(|| reply.get("cwd"))
                                    .flatten()
                            })
                            .and_then(Value::as_str),
                    )
                    .map(str::to_string)
                    .or_else(|| reused_ws_path.map(str::to_string));
                    let dispatched_claim_slot = {
                        let _lg = lock_or_recover(&self.ledger_lock);
                        ledger = self.load_ledger()?;
                        saved_snapshot = Some(ledger.clone());
                        let receipt = RoleRunReceipt {
                            role: claim_pool.role.clone(),
                            scope_kind: PoolScope::Task,
                            scope_id: task.id.clone(),
                            scope_title: opt_trimmed_str(
                                task.body.get("title").and_then(Value::as_str),
                            )
                            .map(str::to_string),
                            thread_id: opt_trimmed_str(
                                task.body.get("thread_id").and_then(Value::as_str),
                            )
                            .map(str::to_string),
                            seat: 1,
                            principal: item.worker_id.clone(),
                            round,
                            attempt,
                            resumed: resume_target.is_some(),
                            resumed_from: resume_target.clone(),
                            session_id: Some(session_id.clone()),
                            tape_path: resume_target
                                .as_ref()
                                .filter(|_| {
                                    !claim_pool.is_custom_cmd()
                                        && is_local_tape_scheme(&claim_pool.target_scheme)
                                })
                                .cloned()
                                .or_else(|| {
                                    resume_target
                                        .is_some()
                                        .then(|| {
                                            prior_slot.as_ref().and_then(|s| s.tape_path.clone())
                                        })
                                        .flatten()
                                }),
                            trace_id: trace_id.clone(),
                            model: model.clone(),
                            started_at_ms: now_ms,
                            finished_at_ms: None,
                            outcome: RunOutcome::Running,
                            summary: None,
                        };
                        let rec = ledger.tasks.entry(task.id.clone()).or_default();
                        rec.dispatch_attempts = rec.dispatch_attempts.max(attempt);
                        rec.next_retry_at_ms = None;
                        rec.last_worker = Some(item.worker_id.clone());
                        rec.last_dispatched_ms = Some(now_ms);
                        if let Some(ref cl) = eff_pending_cl {
                            rec.pending_cl = Some(cl.clone());
                        }
                        rec.collided_workspace_ids.extend(newly_collided);
                        rec.record_workspace(spawned_ws_id.as_deref(), spawned_ws_path.as_deref());
                        rec.observe_circuit_reset(&task.body);
                        let new_claim_slot = RoleSlotState {
                            role: claim_pool.role.clone(),
                            seat: 1,
                            binding: PoolBinding::TaskClaim,
                            lifecycle: claim_pool.lifecycle,
                            principal: item.worker_id.clone(),
                            attempt,
                            round,
                            active: true,
                            resumable: false,
                            pending_resume: false,
                            retired: false,
                            parked: false,
                            consecutive_failures: prior_slot
                                .as_ref()
                                .map_or(0, |s| s.consecutive_failures),
                            consecutive_checkpoint_resumes: if resume_ckpt.is_some() {
                                prior_slot
                                    .as_ref()
                                    .map_or(0, |s| s.consecutive_checkpoint_resumes)
                            } else {
                                0
                            },
                            scheme: Some(claim_pool.target_scheme.clone()),
                            pid: spawned_pid,
                            session_id: Some(session_id.clone()),
                            tape_path: receipt.tape_path.clone(),
                            trace_id: Some(trace_id.clone()),
                            model: model.clone(),
                            dispatched_at_ms: Some(now_ms),
                            dispatch_seq: pre_spawn_seq,
                            last_trigger_seq: pre_spawn_seq,
                            last_status_seen: Some("in_progress".into()),
                            last_outcome: Some(RunOutcome::Running),
                            last_error: None,
                            next_retry_at_ms: None,
                            completed_at_ms: None,
                            orphan_rewake_key: None,
                            orphan_rewakes: 0,
                            awaiting_tool_access: false,
                        };
                        rec.role_slots.insert(slot_key, new_claim_slot.clone());
                        push_bounded_receipt(&mut rec.runs, receipt.clone());
                        ledger.latest_runs.insert(claim_pool.role.clone(), receipt);
                        self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
                        new_claim_slot
                    };
                    if spawned_ws_id.is_some() || spawned_ws_path.is_some() {
                        if let Ok(Some(fresh)) = self.store.node_get(&task.id) {
                            let id_changed = spawned_ws_id.as_deref().is_some_and(|id| {
                                fresh.body.get("workspace_id").and_then(Value::as_str) != Some(id)
                            });
                            let path_changed = spawned_ws_path.as_deref().is_some_and(|p| {
                                fresh.body.get("workspace_path").and_then(Value::as_str) != Some(p)
                            });
                            if !fresh.deleted && (id_changed || path_changed) {
                                let cur_status = status_of(&fresh.tags, &fresh.body)
                                    .unwrap_or_else(|| "in_progress".into());
                                let _ = self.transition_task_status(
                                    &caller,
                                    &fresh,
                                    &cur_status,
                                    &[],
                                    |body| {
                                        if let Some(ref id) = spawned_ws_id {
                                            body["workspace_id"] = json!(id);
                                        }
                                        if let Some(ref p) = spawned_ws_path {
                                            body["workspace_path"] = json!(p);
                                        }
                                    },
                                );
                            }
                        }
                    }
                    let mut payload = json!({
                        "task_id": task.id,
                        "worker_id": item.worker_id,
                        "role": claim_pool.role,
                        "round": round,
                        "attempt": attempt,
                        "resumed": resume_target.is_some(),
                        "trace_id": trace_id,
                        "session_id": session_id,
                        "scopes": item.scopes,
                        "sandbox_tier": claim_pool.sandbox_tier(),
                    });
                    if let Some(ref m) = model {
                        payload["model"] = json!(m);
                    }
                    pool_effective_quota_cap(
                        dispatch_quota_scale.as_ref(),
                        &claim_pool,
                        model.as_deref(),
                        Some(task),
                    )
                    .enrich_trace_payload(&mut payload);
                    let _ = self.store.emit_event(
                        &caller,
                        EVENT_TASK_DISPATCHED,
                        &format!("node:{}", task.id),
                        Some(payload),
                    );
                    let _ = emit_role_slot_dispatched(
                        &self.store,
                        &caller,
                        &dispatched_claim_slot,
                        PoolScope::Task,
                        &task.id,
                        resume_target.is_some(),
                        model.as_deref(),
                    );
                    if crate::actors::actor_get(&self.store, &item.worker_id)
                        .ok()
                        .flatten()
                        .is_some()
                    {
                        let _ = crate::actors::set_working_on(
                            &self.store,
                            &Caller::new(&item.worker_id),
                            Some(&task.id),
                        );
                    }
                    if supervisor_restarted
                        && status_of(&task.tags, &task.body).as_deref() == Some("in_progress")
                    {
                        dag_session.record_recovered_ip(&task.id);
                    }
                    report.dispatched.push(item);
                }
                Err(spawn_err) => {
                    if let Some(deferral) = classify_transient_veto(&spawn_err) {
                        eprintln!(
                            "[task_dispatch] task '{}' spawn deferred ({spawn_err})",
                            task.id
                        );
                        self.rollback_deferred_claim(
                            &caller,
                            &task.id,
                            &item.worker_id,
                            &spawn_err,
                        )?;
                        match deferral {
                            DispatchDeferral::PoolCap => {
                                report.deferred_pool_cap.push(task.id.clone());
                            }
                            DispatchDeferral::Cooldown => {
                                report.deferred_cooldown.push(task.id.clone());
                            }
                            DispatchDeferral::Resource => {
                                dag_session.record_resource_error(&spawn_err);
                                report.deferred_resource.push(task.id.clone());
                            }
                        }
                        continue;
                    }
                    let _lg = lock_or_recover(&self.ledger_lock);
                    ledger = self.load_ledger()?;
                    saved_snapshot = Some(ledger.clone());
                    let rec = ledger.tasks.entry(task.id.clone()).or_default();
                    rec.dispatch_attempts = rec.dispatch_attempts.max(attempt);
                    rec.collided_workspace_ids.extend(newly_collided);
                    if let Some(slot) = rec.role_slots.get_mut(&slot_key) {
                        slot.active = false;
                        slot.resumable = false;
                        slot.pending_resume = false;
                        slot.awaiting_tool_access = false;
                        slot.consecutive_checkpoint_resumes = 0;
                        slot.last_outcome = Some(RunOutcome::Failed);
                        remove_checkpoint_for_principal(
                            spawn_state_dir.as_deref(),
                            &slot.principal,
                        );
                    }
                    let reason = format!("worker spawn failed: {spawn_err}");
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &task.id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: true,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        &mut report,
                    )?;
                }
            }
        }

        if (!self.cfg.enabled || eff_cfg.enabled) && !ledger.is_externally_paused() {
            self.record_deferred_scope_conflicts(
                &caller,
                &nodes,
                &plan.deferred_scope_conflicts,
                &report.dispatched,
            );
        }
        {
            let _lg = lock_or_recover(&self.ledger_lock);
            self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
        }
        if dag_session.can_admit_workers() {
            self.dispatch_non_claim_pools(
                NonClaimDispatchCtx {
                    caller: &caller,
                    cfg: &eff_cfg,
                    pools: &resolved_pools,
                    nodes: &nodes,
                    edges: &edges,
                    supervisor_restarted,
                    now_ms,
                },
                &mut report,
                &mut dag_session,
            )
            .await?;
        }
        let pending_stage_cleanups = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let mut end_ledger = self.load_ledger()?;
            let mut end_snap = Some(end_ledger.clone());
            self.retire_terminal_role_slots(
                &caller,
                &eff_cfg.escalation_target,
                &mut end_ledger,
                now_ms,
                &mut report,
            );
            let mut end_released_locks = Vec::new();
            self.reconcile_terminal_park_state(&mut end_ledger, &mut end_released_locks);
            for tid in end_released_locks {
                self.release_task_lock(&caller, &tid);
            }
            let pending = self.collect_pending_stage_cleanups(
                &eff_cfg,
                &mut end_ledger,
                &report.circuit_opened,
            );
            if end_ledger.active_boot_token.as_deref() != Some(self.boot_token.as_str())
                && end_ledger != DispatchLedger::default()
            {
                end_ledger.active_boot_token = Some(self.boot_token.clone());
            }
            self.save_ledger_if_dirty(&end_ledger, &mut end_snap)?;
            if eff_cfg.dag_reconcile.enabled {
                let need_fresh = dag_session.trigger.is_some()
                    || (dag_session.pre_circuit_open && !end_ledger.is_canary_circuit_open())
                    || !report.dispatched.is_empty()
                    || !report.failed.is_empty()
                    || !report.role_dispatched.is_empty()
                    || !report.role_failed.is_empty()
                    || !report.role_escalated.is_empty();
                let mut end_running = HashSet::new();
                if need_fresh {
                    if let Ok((fnodes, fedges, _, mut frun)) = self.snapshot_graph() {
                        self.augment_live_slot_pids(&end_ledger, &mut frun);
                        nodes = fnodes;
                        edges = fedges;
                        end_running = frun;
                    }
                }
                report.dag_reconcile = lock_or_recover(&self.dag_reconcile).finish_sweep(
                    FinishReconcileInput {
                        store: &self.store,
                        spawn: &self.spawn,
                        caller: &caller,
                        cfg: &eff_cfg,
                        pools: &resolved_pools,
                        nodes: &nodes,
                        edges: &edges,
                        ledger: &end_ledger,
                        running_workers: &end_running,
                        report: &report,
                        dispatch_disabled,
                        now_ms,
                    },
                    dag_session,
                );
            }
            pending
        };
        Self::execute_stage_cleanups(
            eff_cfg.stage_cleanup_cmd.clone(),
            pending_stage_cleanups,
            stage_cleanup_timeout(&eff_cfg),
            spawn_bg_maintenance,
        )
        .await;
        if let Err(err) = self.reap_stale_ephemeral_workers(now_ms, &mut report).await {
            eprintln!("[task_dispatch] ephemeral worker reap sweep skipped: {err}");
        }
        if spawn_bg_maintenance {
            self.maybe_spawn_bg_workspace_gc(now_ms);
        } else if let Err(err) = self.gc_stale_workspaces(now_ms, &mut report).await {
            eprintln!("[task_dispatch] workspace GC sweep skipped: {err}");
        }
        Ok(report)
    }

    fn collect_pending_stage_cleanups(
        &self,
        cfg: &TaskDispatchConfig,
        ledger: &mut DispatchLedger,
        circuit_opened: &[String],
    ) -> Vec<String> {
        if cfg.stage_cleanup_cmd.is_empty() {
            return Vec::new();
        }
        let tripped: HashSet<&str> = circuit_opened.iter().map(String::as_str).collect();
        let task_ids: Vec<String> = ledger.tasks.keys().cloned().collect();
        let mut fetched_nodes = fetch_nodes_batched_best_effort(&self.store, &task_ids);
        let mut pending = Vec::new();
        for task_id in task_ids {
            let node = match fetched_nodes.remove(&task_id).unwrap_or(Ok(None)) {
                Ok(n) => n.filter(|n| !n.deleted),
                Err(err) => {
                    eprintln!(
                        "[task_dispatch] stage_cleanup_cmd lookup skipped for '{task_id}': {err}"
                    );
                    continue;
                }
            };
            let Some(rec) = ledger.tasks.get_mut(&task_id) else {
                continue;
            };
            let was_tripped = tripped.contains(task_id.as_str());
            let was_dispatched = rec.dispatch_attempts > 0
                || rec.last_worker.is_some()
                || rec.last_workspace_id.is_some()
                || !rec.role_slots.is_empty()
                || was_tripped
                || node.as_ref().is_some_and(|n| {
                    n.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
                });
            if !was_dispatched {
                continue;
            }
            let cur_status = node
                .as_ref()
                .and_then(|n| status_of(&n.tags, &n.body))
                .map(|s| s.trim().to_ascii_lowercase());
            let has_circuit_open = was_tripped
                || node.as_ref().is_some_and(|n| {
                    has_tag(&n.tags, TAG_CIRCUIT_OPEN)
                        || n.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
                });
            let is_done = cur_status.as_deref() == Some("done");
            let is_abandoned = !is_done
                && (matches!(cur_status.as_deref(), Some("blocked" | "cancelled" | "canceled"))
                    || has_circuit_open);
            if is_abandoned {
                if !rec.stage_cleaned || was_tripped {
                    rec.stage_cleaned = true;
                    pending.push(task_id);
                }
            } else if rec.stage_cleaned
                && matches!(
                    cur_status.as_deref(),
                    Some("todo" | "in_progress" | "in_review" | "approved")
                )
            {
                rec.stage_cleaned = false;
            }
        }
        pending
    }

    async fn execute_stage_cleanups(
        argv: Vec<String>,
        task_ids: Vec<String>,
        timeout: Duration,
        background: bool,
    ) {
        if argv.is_empty() || task_ids.is_empty() {
            return;
        }
        let fut = async move {
            for task_id in task_ids {
                run_stage_cleanup_cmd(&argv, &task_id, timeout).await;
            }
        };
        if background {
            tokio::spawn(fut);
        } else {
            fut.await;
        }
    }

    fn read_events_since_bounded(&self, since: u64) -> (Vec<StoreEvent>, bool) {
        let mut out = Vec::new();
        let mut cursor = since;
        let mut truncated = false;
        loop {
            let Ok(batch) = self.store.events_since(cursor, Some(EVENT_SCAN_BATCH)) else {
                return (out, true);
            };
            if batch.is_empty() {
                break;
            }
            let batch_len = batch.len();
            for ev in batch {
                if ev.seq > cursor {
                    cursor = ev.seq;
                }
                out.push(ev);
                if out.len() >= MAX_RECONCILE_EVENTS {
                    truncated = true;
                    break;
                }
            }
            if truncated || batch_len < EVENT_SCAN_BATCH {
                break;
            }
        }
        (out, truncated)
    }

    fn is_actor_marked_offline_or_retired(&self, principal: &str) -> bool {
        canonical_actor_id(principal)
            .ok()
            .and_then(|aid| self.store.node_get(&aid).ok().flatten())
            .is_some_and(|n| n.deleted || n.has_tag(TAG_OFFLINE) || n.has_tag(TAG_RETIRED))
    }

    fn is_slot_live(&self, slot: &RoleSlotState, running_workers: &HashSet<String>) -> bool {
        if running_workers.contains(&slot.principal) {
            return true;
        }
        if !slot.active || self.spawn.saved_spec(&slot.principal).is_some() {
            return false;
        }
        let actor_node = canonical_actor_id(&slot.principal)
            .ok()
            .and_then(|aid| self.store.node_get(&aid).ok().flatten());
        let retired_or_stopped = actor_node.as_ref().is_some_and(|n| {
            n.deleted
                || n.has_tag(TAG_RETIRED)
                || n.body
                    .get("meta")
                    .and_then(|m| m.get(META_MANUALLY_STOPPED))
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        if retired_or_stopped {
            return false;
        }
        let trace_id = slot.trace_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let candidate_pid = slot.pid.or_else(|| {
            // Fall back to `actor.meta.pid` if a crash occurred before the ledger persisted `pid`,
            // guarded strictly by `trace_id` + detached-pool `/proc` identity below.
            trace_id.and_then(|_| {
                actor_node
                    .as_ref()?
                    .body
                    .pointer("/meta/pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok())
            })
        });
        let Some(pid) = candidate_pid else {
            return false;
        };
        // A trace-ID-verified live detached pool child survives transient `TAG_OFFLINE` (e.g. a
        // heartbeat gap during Store/supervisor restart) so we never double-spawn into its
        // workspace while it is still executing.
        if let Some(tid) = trace_id {
            if is_live_detached_pool_child_pid(pid, Some(tid)) {
                return true;
            }
        }
        slot.pid == Some(pid)
            && is_live_pool_child_pid(pid, trace_id)
            && !self.is_actor_marked_offline_or_retired(&slot.principal)
    }

    fn augment_live_slot_pids(
        &self,
        ledger: &DispatchLedger,
        running_workers: &mut HashSet<String>,
    ) {
        let slots = ledger
            .tasks
            .values()
            .flat_map(|r| r.role_slots.values())
            .chain(ledger.thread_scopes.values().flat_map(|r| r.role_slots.values()))
            .chain(ledger.goal_scopes.values().flat_map(|r| r.role_slots.values()));
        for slot in slots {
            if self.is_slot_live(slot, running_workers) {
                running_workers.insert(slot.principal.clone());
            }
        }
    }

    fn ingest_role_wake_events(
        &self,
        pools: &BTreeMap<String, ResolvedRolePool>,
        ledger: &mut DispatchLedger,
    ) -> Result<(), String> {
        let has_role_pool =
            pools.values().any(|p| p.lifecycle.is_ephemeral() && p.binding == PoolBinding::Role);
        if !has_role_pool {
            return Ok(());
        }
        // Enabling a `binding = "role"` pool on an already-initialized ledger must not replay
        // historical `role:<name>` events from `seq = 0`; a brand-new ledger (`active_boot_token`
        // unset) still scans from `0` on its first sweep.
        if ledger.role_event_cursor == 0 && ledger.active_boot_token.is_some() {
            ledger.role_event_cursor = self.store.head_seq()?;
            return Ok(());
        }
        let (events, _) = self.read_events_since_bounded(ledger.role_event_cursor);
        for ev in events {
            if ev.seq > ledger.role_event_cursor {
                ledger.role_event_cursor = ev.seq;
            }
            if ev.kind.starts_with("role_pool.") {
                continue;
            }
            let Some(raw_role) = ev.target.trim().strip_prefix("role:") else {
                continue;
            };
            let role = raw_role.trim().to_ascii_lowercase();
            let Some(pool) = pools.get(&role) else {
                continue;
            };
            if !pool.lifecycle.is_ephemeral() || pool.binding != PoolBinding::Role {
                continue;
            }
            let scope_id = match pool.scope {
                PoolScope::Task => opt_trimmed_str(
                    ev.payload
                        .get("task_id")
                        .or_else(|| ev.payload.get("scope_id"))
                        .or_else(|| ev.payload.get("node_id"))
                        .and_then(Value::as_str),
                )
                .map(str::to_string),
                PoolScope::Thread => opt_trimmed_str(
                    ev.payload
                        .get("thread_id")
                        .or_else(|| ev.payload.get("scope_id"))
                        .or_else(|| ev.payload.get("node_id"))
                        .or_else(|| ev.payload.get("task_id"))
                        .and_then(Value::as_str),
                )
                .map(str::to_string)
                .or_else(|| {
                    (pool.lifecycle == RoleLifecycle::Oneshot).then(|| format!("ev-{}", ev.seq))
                }),
                PoolScope::Goal => opt_trimmed_str(
                    ev.payload
                        .get("goal_id")
                        .or_else(|| ev.payload.get("scope_id"))
                        .or_else(|| ev.payload.get("node_id"))
                        .and_then(Value::as_str),
                )
                .map(str::to_string),
            };
            if let Some(sid) = scope_id {
                let key = role_wake_key(&role, pool.scope, &sid);
                let entry = ledger.pending_role_wakes.entry(key).or_insert(0);
                if ev.seq > *entry {
                    *entry = ev.seq;
                }
            }
        }
        Ok(())
    }

    fn retire_ephemeral_actor(
        &self,
        principal: &str,
        reason: &str,
        report: &mut DispatchSweepReport,
    ) {
        let retire_caller = Caller::new(principal);
        if let Ok(true) = mark_actor_retired_as(&self.store, Some(&retire_caller), principal, Some(reason))
        {
            if !report.retired_principals.iter().any(|p| p == principal) {
                report.retired_principals.push(principal.to_string());
            }
        }
    }

    fn slot_exit_error(&self, principal: &str) -> (Option<String>, bool) {
        let turn_err = self.actor_last_turn_error(principal);
        let overflow = turn_err.as_deref().is_some_and(is_context_overflow_error);
        if let Some(err) = turn_err {
            let msg = if overflow { format!("context overflow: {err}") } else { err };
            return (Some(msg), true);
        }
        if let Some(exit) = self.spawn.last_exit(principal) {
            if !exit.clean {
                let msg = match exit.exit_code {
                    Some(c) => format!("exited with status {c} ({})", exit.summary),
                    None => format!("exited uncleanly ({})", exit.summary),
                };
                return (Some(msg), true);
            }
        }
        (None, false)
    }

    fn find_reviewer_verdict_from_edges(
        &self,
        task_id: &str,
        slot: &RoleSlotState,
    ) -> Option<(RunOutcome, Option<u64>)> {
        let cid = norm_actor_id(&slot.principal);
        let dst = format!("node:{task_id}");
        let since_ms = slot.dispatched_at_ms.unwrap_or(0);
        for (kind, outcome) in [
            (EDGE_REQUESTS_CHANGES, RunOutcome::ChangesRequested),
            (EDGE_APPROVES, RunOutcome::Approved),
        ] {
            if let Ok(edges) = self.store.edge_list_kind(Some(&cid), Some(&dst), Some(kind)) {
                if edges.iter().any(|e| e.created_at >= since_ms) {
                    return Some((outcome, None));
                }
            }
        }
        None
    }

    fn is_slot_stopped_by_parent(&self, principal: &str) -> bool {
        if self.spawn.last_exit(principal).is_some_and(|e| e.stopped_by_parent) {
            return true;
        }
        canonical_actor_id(principal)
            .ok()
            .and_then(|aid| self.store.node_get(&aid).ok().flatten())
            .is_some_and(|node| {
                node.body
                    .get("meta")
                    .and_then(|m| m.get(META_MANUALLY_STOPPED))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
    }

    fn is_clean_slot_shutdown_interrupt(
        &self,
        slot: &RoleSlotState,
        runs: &[RoleRunReceipt],
        supervisor_restarted: bool,
        had_error: bool,
        stopped_by_parent: bool,
    ) -> bool {
        if stopped_by_parent {
            return false;
        }
        if supervisor_restarted && !had_error {
            return true;
        }
        self.actor_last_turn_error(&slot.principal).is_none()
            && self
                .spawn
                .last_exit(&slot.principal)
                .is_some_and(|e| is_clean_shutdown_signal_exit(&e))
            && (supervisor_restarted || !prev_slot_run_interrupted(runs, slot))
    }

    fn load_slot_checkpoint_checked(
        &self,
        state_dir: Option<&Path>,
        slot: &RoleSlotState,
        scope_id: &str,
    ) -> (Option<(PathBuf, Box<PauseCheckpoint>)>, bool) {
        let Some(path) = state_dir.and_then(|sd| checkpoint_path_for_principal(sd, &slot.principal))
        else {
            return (None, false);
        };
        match load_matching_checkpoint(
            &path,
            CheckpointExpectation {
                principal: &slot.principal,
                role: &slot.role,
                scope_id,
                trace_id: slot.trace_id.as_deref(),
            },
        ) {
            CheckpointLoad::Missing => (None, false),
            CheckpointLoad::Valid(ckpt) => (Some((path, ckpt)), false),
            CheckpointLoad::Invalid(reason) => {
                eprintln!(
                    "[task_dispatch] discarding invalid pause checkpoint for '{}': {reason}",
                    slot.principal
                );
                remove_checkpoint(&path);
                (None, true)
            }
        }
    }

    fn load_valid_slot_checkpoint(
        &self,
        state_dir: Option<&Path>,
        slot: &RoleSlotState,
        scope_id: &str,
    ) -> Option<(PathBuf, Box<PauseCheckpoint>)> {
        self.load_slot_checkpoint_checked(state_dir, slot, scope_id).0
    }

    fn evaluate_slot_checkpoint(
        &self,
        state_dir: Option<&Path>,
        slot: &mut RoleSlotState,
        scope_id: &str,
        scope_eligible: bool,
        stopped_by_parent: bool,
    ) -> CheckpointDecision {
        if stopped_by_parent || !scope_eligible || slot.lifecycle != RoleLifecycle::Scoped {
            remove_checkpoint_for_principal(state_dir, &slot.principal);
            return CheckpointDecision::None { rejected: false };
        }
        let (loaded, rejected) = self.load_slot_checkpoint_checked(state_dir, slot, scope_id);
        let Some((ckpt_path, ckpt)) = loaded else {
            return CheckpointDecision::None { rejected };
        };
        if self.actor_last_turn_error(&slot.principal).is_some() {
            remove_checkpoint(&ckpt_path);
            return CheckpointDecision::None { rejected: true };
        }
        if let Some(exit) = self.spawn.last_exit(&slot.principal) {
            let clean_pause_exit = exit.clean
                || matches!(exit.exit_code, Some(0 | 129 | 130 | 143))
                || (exit.exit_code.is_none()
                    && matches!(exit.summary.as_str(), "signal=1" | "signal=2" | "signal=15"));
            if !clean_pause_exit {
                remove_checkpoint(&ckpt_path);
                return CheckpointDecision::None { rejected: true };
            }
        }
        let scheme = slot.scheme.as_deref().unwrap_or(&self.cfg.worker_target_scheme);
        if is_local_tape_scheme(scheme) {
            if let (Some(sd), Some(tp)) = (state_dir, ckpt.tape_path.as_deref()) {
                if is_tape_path_within_principal_state(sd, &slot.principal, Path::new(tp)) {
                    slot.tape_path = Some(tp.to_string());
                }
            }
            if !slot.tape_path.as_deref().is_some_and(|p| is_non_empty_file(Path::new(p))) {
                remove_checkpoint(&ckpt_path);
                return CheckpointDecision::None { rejected: true };
            }
        } else if slot.session_id.is_none() && ckpt.session_id.is_none() {
            remove_checkpoint(&ckpt_path);
            return CheckpointDecision::None { rejected: true };
        }
        if slot.session_id.is_none() {
            slot.session_id = ckpt.session_id.clone();
        }
        let next_streak = if ckpt.made_forward_progress() {
            1
        } else {
            slot.consecutive_checkpoint_resumes.saturating_add(1)
        };
        if next_streak > MAX_CONSECUTIVE_CHECKPOINT_RESUMES {
            remove_checkpoint(&ckpt_path);
            return CheckpointDecision::Exhausted(format!(
                "'{}' exceeded {MAX_CONSECUTIVE_CHECKPOINT_RESUMES} consecutive pause-checkpoint resumes without forward progress",
                slot.principal
            ));
        }
        CheckpointDecision::Resume { ckpt, next_streak }
    }

    fn should_resume_inactive_interrupted_slot(
        &self,
        state_dir: Option<&Path>,
        slot: &mut RoleSlotState,
        scope_id: &str,
        rec_workspace: Option<&mut TaskDispatchRecord>,
    ) -> bool {
        if slot.last_outcome != Some(RunOutcome::Interrupted)
            || slot.lifecycle != RoleLifecycle::Scoped
            || self.is_slot_stopped_by_parent(&slot.principal)
        {
            return false;
        }
        match self.evaluate_slot_checkpoint(state_dir, slot, scope_id, true, false) {
            CheckpointDecision::Resume { ckpt, next_streak } => {
                if let Some(rec) = rec_workspace {
                    if rec.submitted_cl.is_none() {
                        if let Some(ref cl) = ckpt.pending_cl {
                            rec.pending_cl = Some(cl.clone());
                        }
                    }
                    let valid_ckpt_cwd = ckpt.cwd.as_deref().filter(|p| {
                        let path = Path::new(p);
                        path.is_dir() && self.spawn.allows_child_cwd(path)
                    });
                    if rec.last_workspace_path.is_none()
                        && (ckpt.workspace_id.is_some() || valid_ckpt_cwd.is_some())
                    {
                        rec.record_workspace(ckpt.workspace_id.as_deref(), valid_ckpt_cwd);
                    }
                }
                slot.retired = false;
                slot.resumable = true;
                slot.consecutive_checkpoint_resumes = next_streak;
                true
            }
            CheckpointDecision::Exhausted(_) | CheckpointDecision::None { rejected: true } => {
                slot.resumable = false;
                slot.pending_resume = false;
                false
            }
            CheckpointDecision::None { rejected: false } => {
                let has_tape = slot
                    .tape_path
                    .as_deref()
                    .is_some_and(|p| is_readable_tape_file(Path::new(p)));
                if !slot.retired
                    && slot.resumable
                    && has_tape
                    && self.actor_last_turn_error(&slot.principal).is_none()
                    && slot.consecutive_checkpoint_resumes < MAX_CONSECUTIVE_CHECKPOINT_RESUMES
                {
                    slot.consecutive_checkpoint_resumes =
                        slot.consecutive_checkpoint_resumes.saturating_add(1);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn emit_slot_exit(
        &self,
        caller: &Caller,
        runs: &mut [RoleRunReceipt],
        latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
        exit: RoleSlotExit<'_>,
    ) {
        if let Some(ev) = finalize_role_slot_run(runs, latest_runs, exit) {
            let _ = ev.emit(&self.store, caller);
        }
    }

    fn apply_checkpoint_resume(
        &self,
        scope: (&Caller, PoolScope, &str),
        slot: &mut RoleSlotState,
        receipts: (&mut [RoleRunReceipt], &mut BTreeMap<String, RoleRunReceipt>),
        resume: (&PauseCheckpoint, u32, i64),
        report: &mut DispatchSweepReport,
    ) {
        let (ckpt, next_streak, now_ms) = resume;
        slot.resumable = true;
        slot.pending_resume = true;
        slot.consecutive_checkpoint_resumes = next_streak;
        slot.last_outcome = Some(RunOutcome::Interrupted);
        let summary = format!(
            "paused with checkpoint (reason={}, step={}, phase={})",
            ckpt.shutdown_reason.as_str(),
            ckpt.step,
            ckpt.phase.as_str(),
        );
        slot.last_error = Some(summary.clone());
        self.emit_slot_exit(
            scope.0,
            receipts.0,
            receipts.1,
            RoleSlotExit {
                slot,
                scope_kind: scope.1,
                scope_id: scope.2,
                outcome: RunOutcome::Interrupted,
                summary: Some(summary),
                now_ms,
            },
        );
        self.retire_ephemeral_actor(&slot.principal, RunOutcome::Interrupted.as_str(), report);
    }

    fn record_role_slot_failure(
        &self,
        ctx: SlotFailureCtx<'_>,
        slot: &mut RoleSlotState,
        runs: &mut [RoleRunReceipt],
        latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
        report: &mut DispatchSweepReport,
    ) {
        slot.active = false;
        slot.pid = None;
        slot.resumable = false;
        slot.pending_resume = false;
        slot.awaiting_tool_access = false;
        slot.consecutive_checkpoint_resumes = 0;
        slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
        remove_checkpoint_for_principal(self.spawn.config().state_dir.as_deref(), &slot.principal);
        slot.last_outcome = Some(RunOutcome::Failed);
        slot.last_error = Some(ctx.reason.to_string());
        slot.completed_at_ms = Some(ctx.now_ms);
        slot.next_retry_at_ms = ctx.backoff_ms.filter(|b| *b > 0).map(|b| ctx.now_ms.saturating_add(b));
        finalize_receipt(
            runs,
            latest_runs,
            slot,
            RunOutcome::Failed,
            Some(ctx.reason.to_string()),
            ctx.now_ms,
        );
        let tag = format!("{}:{}", slot.role, ctx.scope_id);
        report.role_failed.push(tag.clone());
        let _ = self.store.emit_event(
            ctx.caller,
            EVENT_ROLE_FAILED,
            &format!("node:{}", ctx.scope_id),
            Some(json!({
                "role": slot.role,
                "binding": slot.binding.as_str(),
                "lifecycle": slot.lifecycle.as_str(),
                "scope_kind": ctx.scope_kind.as_str(),
                "scope_id": ctx.scope_id,
                "seat": slot.seat,
                "principal": slot.principal,
                "round": slot.round,
                "attempt": slot.attempt,
                "outcome": RunOutcome::Failed.as_str(),
                "consecutive_failures": slot.consecutive_failures,
                "max_consecutive_failures": ctx.max_failures,
                "trace_id": slot.trace_id,
                "session_id": slot.session_id,
                "reason": ctx.reason,
            })),
        );
        if slot.consecutive_failures >= ctx.max_failures {
            slot.parked = true;
            slot.retired = true;
            report.role_escalated.push(tag);
            let esc_target = crate::task_shepherd::resolve_escalation_target_for_node(
                &self.store,
                ctx.scope_id,
                ctx.escalation_target,
                Some(&slot.principal),
            );
            let _ = self.store.emit_event(
                ctx.caller,
                EVENT_ROLE_ESCALATED,
                &esc_target,
                Some(json!({
                    "role": slot.role,
                    "scope_kind": ctx.scope_kind.as_str(),
                    "scope_id": ctx.scope_id,
                    "task_id": (ctx.scope_kind == PoolScope::Task).then_some(ctx.scope_id),
                    "goal_id": (ctx.scope_kind == PoolScope::Goal).then_some(ctx.scope_id),
                    "seat": slot.seat,
                    "principal": slot.principal,
                    "consecutive_failures": slot.consecutive_failures,
                    "trace_id": slot.trace_id,
                    "reason": ctx.reason,
                    "text": format!(
                        "[role_pool] '{}' for {} `{}` hit retry cap ({}/{}) and was parked: {}",
                        slot.role,
                        if ctx.scope_kind == PoolScope::Goal { "task" } else { ctx.scope_kind.as_str() },
                        ctx.scope_id,
                        slot.consecutive_failures,
                        ctx.max_failures,
                        ctx.reason,
                    ),
                })),
            );
        }
    }

    fn refresh_slot_tape(&self, slot: &mut RoleSlotState, state_dir: Option<&Path>) {
        refresh_slot_tape_in_dir(slot, state_dir, &self.cfg.worker_target_scheme);
    }

    fn reconcile_role_slots(&self, ctx: ReconcileCtx<'_>) -> Result<(), String> {
        let ReconcileCtx {
            caller,
            cfg,
            pools,
            ledger,
            running_workers,
            supervisor_restarted,
            now_ms,
            report,
            released_resume_locks,
            cancelled_stops,
        } = ctx;
        self.augment_live_slot_pids(ledger, running_workers);

        let min_seq = ledger
            .tasks
            .values()
            .flat_map(|r| r.role_slots.values())
            .filter(|s| s.active || !s.retired)
            .map(|s| s.dispatch_seq)
            .min();
        let mut event_cache = ReconcileEventCache::new(self, min_seq);
        let state_dir = self.spawn.config().state_dir;

        let task_ids: Vec<String> = ledger
            .tasks
            .iter()
            .filter(|(_, r)| !r.role_slots.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        let mut task_nodes = fetch_nodes_batched(&self.store, &task_ids)?;
        for task_id in task_ids {
            let node = task_nodes.remove(&task_id).flatten().filter(|n| !n.deleted);
            let cur_status = node
                .as_ref()
                .map(|n| status_of(&n.tags, &n.body).unwrap_or_else(|| "todo".into()));
            let user_stopped = node.as_ref().is_some_and(is_task_user_stopped);
            let is_terminal =
                !user_stopped && cur_status.as_deref().is_none_or(is_scope_terminal_status);
            let Some(rec) = ledger.tasks.get_mut(&task_id) else {
                continue;
            };
            if !rec.has_park_or_failure_state() {
                if let Some(ref n) = node {
                    rec.observe_circuit_reset(&n.body);
                }
            }
            let slot_keys: Vec<String> = rec.role_slots.keys().cloned().collect();
            for key in slot_keys {
                let Some(mut slot) = rec.role_slots.remove(&key) else {
                    continue;
                };
                if running_workers.contains(&slot.principal) {
                    if matches!(cur_status.as_deref(), Some("cancelled" | "canceled" | "blocked")) {
                        cancelled_stops.push((
                            slot.principal.clone(),
                            slot.pid,
                            slot.trace_id.clone(),
                            user_stopped,
                        ));
                    }
                    slot.awaiting_tool_access = false;
                    slot.last_status_seen = cur_status.clone();
                    rec.role_slots.insert(key, slot);
                    continue;
                }
                if slot.active || (slot.resumable && slot.tape_path.is_none()) {
                    self.refresh_slot_tape(&mut slot, state_dir.as_deref());
                }
                let max_failures = pools
                    .get(&slot.role)
                    .map_or(cfg.max_consecutive_failures, |p| p.max_consecutive_failures);
                let (err_msg, had_error) = if slot.active {
                    self.slot_exit_error(&slot.principal)
                } else {
                    (None, false)
                };

                if user_stopped {
                    rec.parked = true;
                    if let Some(ref n) = node {
                        rec.observe_circuit_reset(&n.body);
                    }
                    if slot.binding == PoolBinding::TaskClaim {
                        slot.parked = true;
                    }
                    slot.pending_resume = false;
                    slot.awaiting_tool_access = false;
                    slot.next_retry_at_ms = None;
                    if slot.active {
                        slot.active = false;
                        slot.pid = None;
                        slot.completed_at_ms = Some(now_ms);
                        slot.last_outcome = Some(RunOutcome::Interrupted);
                        slot.retired = false;
                        slot.resumable = slot.lifecycle == RoleLifecycle::Scoped;
                        let summary = node
                            .as_ref()
                            .and_then(|n| opt_trimmed_str(n.body.get("parked_reason").and_then(Value::as_str)))
                            .unwrap_or("stopped by operator")
                            .to_string();
                        self.emit_slot_exit(
                            caller,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            RoleSlotExit {
                                slot: &slot,
                                scope_kind: PoolScope::Task,
                                scope_id: &task_id,
                                outcome: RunOutcome::Interrupted,
                                summary: Some(summary),
                                now_ms,
                            },
                        );
                    }
                } else if is_terminal {
                    remove_checkpoint_for_principal(state_dir.as_deref(), &slot.principal);
                    slot.consecutive_checkpoint_resumes = 0;
                    if slot.active {
                        let outcome = match slot.binding {
                            PoolBinding::TaskReview => event_cache
                                .find_reviewer_verdict(&task_id, &slot)
                                .map_or(RunOutcome::Retired, |(o, _)| o),
                            PoolBinding::TaskClaim => {
                                if matches!(cur_status.as_deref(), Some("approved" | "done")) {
                                    RunOutcome::HandedOff
                                } else {
                                    RunOutcome::Retired
                                }
                            }
                            PoolBinding::Role | PoolBinding::GoalShepherd => {
                                if had_error {
                                    RunOutcome::Failed
                                } else {
                                    RunOutcome::Completed
                                }
                            }
                        };
                        slot.active = false;
                        slot.pid = None;
                        slot.last_outcome = Some(outcome);
                        slot.last_error = err_msg.clone();
                        slot.completed_at_ms = Some(now_ms);
                        self.emit_slot_exit(
                            caller,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            RoleSlotExit {
                                slot: &slot,
                                scope_kind: PoolScope::Task,
                                scope_id: &task_id,
                                outcome,
                                summary: err_msg.or_else(|| cur_status.clone()),
                                now_ms,
                            },
                        );
                    }
                    if !slot.retired {
                        slot.resumable = false;
                        slot.pending_resume = false;
                        slot.awaiting_tool_access = false;
                        slot.retired = true;
                        self.retire_ephemeral_actor(&slot.principal, "scope_terminal", report);
                    }
                } else if slot.active {
                    slot.active = false;
                    slot.pid = None;
                    slot.completed_at_ms = Some(now_ms);
                    let stopped_by_parent = self.is_slot_stopped_by_parent(&slot.principal);
                    match slot.binding {
                        PoolBinding::TaskClaim => {
                            let st = cur_status.as_deref().unwrap_or("todo");
                            let returned_from_review = st == "in_progress"
                                && event_cache.has_changes_requested(&task_id, &slot);
                            if st == "in_review" || returned_from_review {
                                remove_checkpoint_for_principal(
                                    state_dir.as_deref(),
                                    &slot.principal,
                                );
                                slot.consecutive_checkpoint_resumes = 0;
                                slot.resumable = slot.lifecycle == RoleLifecycle::Scoped
                                    && !err_msg
                                        .as_deref()
                                        .is_some_and(is_unrecoverable_resume_error);
                                slot.pending_resume = returned_from_review;
                                slot.consecutive_failures = 0;
                                rec.consecutive_failures = 0;
                                slot.last_outcome = Some(RunOutcome::HandedOff);
                                slot.last_error = err_msg.clone();
                                if slot.lifecycle == RoleLifecycle::Oneshot {
                                    slot.retired = true;
                                }
                                self.emit_slot_exit(
                                    caller,
                                    &mut rec.runs,
                                    &mut ledger.latest_runs,
                                    RoleSlotExit {
                                        slot: &slot,
                                        scope_kind: PoolScope::Task,
                                        scope_id: &task_id,
                                        outcome: RunOutcome::HandedOff,
                                        summary: err_msg,
                                        now_ms,
                                    },
                                );
                                self.retire_ephemeral_actor(&slot.principal, "round_done", report);
                                if returned_from_review {
                                    released_resume_locks.push(task_id.clone());
                                }
                            } else {
                                match self.evaluate_slot_checkpoint(
                                    state_dir.as_deref(),
                                    &mut slot,
                                    &task_id,
                                    st == "in_progress",
                                    stopped_by_parent,
                                ) {
                                    CheckpointDecision::Resume { ckpt, next_streak } => {
                                        if rec.submitted_cl.is_none() {
                                            if let Some(ref cl) = ckpt.pending_cl {
                                                rec.pending_cl = Some(cl.clone());
                                            }
                                        }
                                        let valid_ckpt_cwd = ckpt.cwd.as_deref().filter(|p| {
                                            let path = Path::new(p);
                                            path.is_dir() && self.spawn.allows_child_cwd(path)
                                        });
                                        if rec.last_workspace_path.is_none()
                                            && (ckpt.workspace_id.is_some()
                                                || valid_ckpt_cwd.is_some())
                                        {
                                            rec.record_workspace(
                                                ckpt.workspace_id.as_deref(),
                                                valid_ckpt_cwd,
                                            );
                                        }
                                        self.apply_checkpoint_resume(
                                            (caller, PoolScope::Task, &task_id),
                                            &mut slot,
                                            (&mut rec.runs, &mut ledger.latest_runs),
                                            (&ckpt, next_streak, now_ms),
                                            report,
                                        );
                                        released_resume_locks.push(task_id.clone());
                                    }
                                    CheckpointDecision::Exhausted(reason) => {
                                        slot.resumable = false;
                                        slot.pending_resume = false;
                                        slot.consecutive_checkpoint_resumes = 0;
                                        slot.last_outcome = Some(RunOutcome::Failed);
                                        slot.last_error = Some(reason.clone());
                                        self.emit_slot_exit(
                                            caller,
                                            &mut rec.runs,
                                            &mut ledger.latest_runs,
                                            RoleSlotExit {
                                                slot: &slot,
                                                scope_kind: PoolScope::Task,
                                                scope_id: &task_id,
                                                outcome: RunOutcome::Failed,
                                                summary: Some(reason),
                                                now_ms,
                                            },
                                        );
                                        self.retire_ephemeral_actor(
                                            &slot.principal,
                                            "checkpoint_resume_exhausted",
                                            report,
                                        );
                                    }
                                    CheckpointDecision::None { rejected } => {
                                        slot.consecutive_checkpoint_resumes = 0;
                                        let clean_in_progress =
                                            st == "in_progress" && !had_error && !stopped_by_parent;
                                        let pending_aod = clean_in_progress
                                            && task_has_pending_tool_access(&self.store, &task_id)?;
                                        let resolved_aod_resume = !pending_aod
                                            && !rejected
                                            && clean_in_progress
                                            && slot.lifecycle == RoleLifecycle::Scoped
                                            && event_cache.has_human_tool_access_resolved(&slot);
                                        let clean_sigterm = !stopped_by_parent
                                            && self.actor_last_turn_error(&slot.principal).is_none()
                                            && self
                                                .spawn
                                                .last_exit(&slot.principal)
                                                .is_some_and(|e| is_clean_shutdown_signal_exit(&e));
                                        let prev_was_interrupted =
                                            prev_slot_run_interrupted(&rec.runs, &slot);
                                        let interrupted = pending_aod
                                            || resolved_aod_resume
                                            || (supervisor_restarted && !stopped_by_parent)
                                            || (clean_sigterm && !prev_was_interrupted);
                                        let outcome = if interrupted {
                                            RunOutcome::Interrupted
                                        } else {
                                            RunOutcome::Failed
                                        };
                                        let has_tape = slot
                                            .tape_path
                                            .as_deref()
                                            .is_some_and(|p| is_readable_tape_file(Path::new(p)));
                                        let slot_scheme = slot
                                            .scheme
                                            .as_deref()
                                            .unwrap_or(&cfg.worker_target_scheme);
                                        let slot_custom_cmd = pools
                                            .get(&slot.role)
                                            .is_some_and(ResolvedRolePool::is_custom_cmd);
                                        let has_readable_session = if !slot_custom_cmd
                                            && is_local_tape_scheme(slot_scheme)
                                        {
                                            has_tape
                                        } else {
                                            slot_has_readable_session(
                                                &slot,
                                                slot_scheme,
                                                slot_custom_cmd,
                                            )
                                        };
                                        let can_resume_interrupted = !pending_aod
                                            && (resolved_aod_resume
                                                || (!rejected
                                                    && interrupted
                                                    && slot.lifecycle == RoleLifecycle::Scoped
                                                    && (!had_error || clean_sigterm)
                                                    && has_tape
                                                    && st == "in_progress"
                                                    && (supervisor_restarted
                                                        || !prev_was_interrupted)));
                                        let exit_summary = if pending_aod || resolved_aod_resume {
                                            Some(AWAITING_TOOL_ACCESS_SUMMARY.to_string())
                                        } else {
                                            err_msg
                                        };
                                        // Resume-first on non-corrupt retries (still leaving
                                        // `pending_resume = false` on `Failed` so
                                        // `handle_task_failure` charges `consecutive_failures`).
                                        // Fall back to fresh when a resumed run exits uncleanly
                                        // without a recorded turn-level error (e.g. startup/tape
                                        // crash or repeated SIGTERM) to prevent resume loops.
                                        let has_turn_error = had_error
                                            && self.actor_last_turn_error(&slot.principal).is_some();
                                        let resumed_unclean_crash = had_error
                                            && !has_turn_error
                                            && last_slot_run_was_resumed(&rec.runs, &slot);
                                        let can_resume_on_retry = !pending_aod
                                            && !rejected
                                            && !stopped_by_parent
                                            && slot.lifecycle == RoleLifecycle::Scoped
                                            && has_readable_session
                                            && !resumed_unclean_crash
                                            && !exit_summary
                                                .as_deref()
                                                .is_some_and(is_unrecoverable_resume_error);
                                        slot.awaiting_tool_access = pending_aod;
                                        slot.resumable = if pending_aod {
                                            slot.lifecycle == RoleLifecycle::Scoped
                                        } else {
                                            can_resume_interrupted || can_resume_on_retry
                                        };
                                        slot.pending_resume = can_resume_interrupted;
                                        slot.last_outcome = Some(outcome);
                                        slot.last_error = exit_summary.clone();
                                        self.emit_slot_exit(
                                            caller,
                                            &mut rec.runs,
                                            &mut ledger.latest_runs,
                                            RoleSlotExit {
                                                slot: &slot,
                                                scope_kind: PoolScope::Task,
                                                scope_id: &task_id,
                                                outcome,
                                                summary: exit_summary,
                                                now_ms,
                                            },
                                        );
                                        if !pending_aod {
                                            self.retire_ephemeral_actor(
                                                &slot.principal,
                                                outcome.as_str(),
                                                report,
                                            );
                                        }
                                        if can_resume_interrupted {
                                            released_resume_locks.push(task_id.clone());
                                        }
                                    }
                                }
                            }
                        }
                        PoolBinding::TaskReview => {
                            if let Some((verdict, verdict_seq)) =
                                event_cache.find_reviewer_verdict(&task_id, &slot)
                            {
                                remove_checkpoint_for_principal(
                                    state_dir.as_deref(),
                                    &slot.principal,
                                );
                                slot.consecutive_checkpoint_resumes = 0;
                                slot.resumable =
                                    slot.lifecycle == RoleLifecycle::Scoped && !had_error;
                                slot.consecutive_failures = 0;
                                slot.orphan_rewake_key = None;
                                slot.orphan_rewakes = 0;
                                slot.last_outcome = Some(verdict);
                                slot.last_error = err_msg.clone();
                                slot.pending_resume = cur_status.as_deref() == Some("in_review")
                                    && verdict_seq.is_some_and(|vs| match verdict {
                                        RunOutcome::ChangesRequested => {
                                            event_cache.has_in_review_after(&task_id, vs)
                                        }
                                        RunOutcome::Approved => event_cache
                                            .has_non_in_review_status_after(&task_id, vs),
                                        _ => false,
                                    });
                                if slot.lifecycle == RoleLifecycle::Oneshot {
                                    slot.retired = true;
                                }
                                self.emit_slot_exit(
                                    caller,
                                    &mut rec.runs,
                                    &mut ledger.latest_runs,
                                    RoleSlotExit {
                                        slot: &slot,
                                        scope_kind: PoolScope::Task,
                                        scope_id: &task_id,
                                        outcome: verdict,
                                        summary: err_msg,
                                        now_ms,
                                    },
                                );
                                self.retire_ephemeral_actor(&slot.principal, "round_done", report);
                            } else {
                                let orphan_backoff = (slot.orphan_rewakes > 0
                                    && node.as_ref().is_some_and(|n| {
                                        slot.orphan_rewake_key.as_deref()
                                            == Some(
                                                orphan_review_rev_key(n, task_updated_ms(n))
                                                    .as_str(),
                                            )
                                    }))
                                .then_some(DEFAULT_ORPHAN_REVIEW_GRACE_MS);
                                match self.evaluate_slot_checkpoint(
                                    state_dir.as_deref(),
                                    &mut slot,
                                    &task_id,
                                    cur_status.as_deref() == Some("in_review"),
                                    stopped_by_parent,
                                ) {
                                    CheckpointDecision::Resume { ckpt, next_streak } => {
                                        self.apply_checkpoint_resume(
                                            (caller, PoolScope::Task, &task_id),
                                            &mut slot,
                                            (&mut rec.runs, &mut ledger.latest_runs),
                                            (&ckpt, next_streak, now_ms),
                                            report,
                                        );
                                    }
                                    CheckpointDecision::Exhausted(reason) => {
                                        self.retire_ephemeral_actor(
                                            &slot.principal,
                                            "checkpoint_resume_exhausted",
                                            report,
                                        );
                                        self.record_role_slot_failure(
                                            SlotFailureCtx {
                                                caller,
                                                escalation_target: &cfg.escalation_target,
                                                scope_kind: PoolScope::Task,
                                                scope_id: &task_id,
                                                max_failures,
                                                reason: &reason,
                                                backoff_ms: orphan_backoff,
                                                now_ms,
                                            },
                                            &mut slot,
                                            &mut rec.runs,
                                            &mut ledger.latest_runs,
                                            report,
                                        );
                                    }
                                    CheckpointDecision::None { rejected }
                                        if self.is_clean_slot_shutdown_interrupt(
                                            &slot,
                                            &rec.runs,
                                            supervisor_restarted,
                                            had_error,
                                            stopped_by_parent,
                                        ) =>
                                    {
                                        let has_tape = slot
                                            .tape_path
                                            .as_deref()
                                            .is_some_and(|p| is_non_empty_file(Path::new(p)));
                                        let can_resume = !rejected
                                            && slot.lifecycle == RoleLifecycle::Scoped
                                            && has_tape;
                                        slot.resumable = can_resume;
                                        slot.pending_resume = can_resume
                                            && orphan_backoff.is_none()
                                            && cur_status.as_deref() == Some("in_review");
                                        slot.consecutive_checkpoint_resumes = 0;
                                        slot.last_outcome = Some(RunOutcome::Interrupted);
                                        slot.next_retry_at_ms =
                                            orphan_backoff.map(|b| now_ms.saturating_add(b));
                                        let (note, retire_reason) = if supervisor_restarted {
                                            (
                                                "supervisor restarted mid-review",
                                                "supervisor_restarted",
                                            )
                                        } else {
                                            (
                                                "reviewer interrupted by shutdown signal mid-review",
                                                "interrupted",
                                            )
                                        };
                                        self.emit_slot_exit(
                                            caller,
                                            &mut rec.runs,
                                            &mut ledger.latest_runs,
                                            RoleSlotExit {
                                                slot: &slot,
                                                scope_kind: PoolScope::Task,
                                                scope_id: &task_id,
                                                outcome: RunOutcome::Interrupted,
                                                summary: Some(note.into()),
                                                now_ms,
                                            },
                                        );
                                        self.retire_ephemeral_actor(
                                            &slot.principal,
                                            retire_reason,
                                            report,
                                        );
                                    }
                                    CheckpointDecision::None { .. } => {
                                        let reason = match err_msg {
                                            Some(e) => format!(
                                                "reviewer '{}' exited without verdict: {e}",
                                                slot.principal
                                            ),
                                            None => format!(
                                                "reviewer '{}' exited without recording a verdict",
                                                slot.principal
                                            ),
                                        };
                                        self.retire_ephemeral_actor(
                                            &slot.principal,
                                            "exited_without_verdict",
                                            report,
                                        );
                                        self.record_role_slot_failure(
                                            SlotFailureCtx {
                                                caller,
                                                escalation_target: &cfg.escalation_target,
                                                scope_kind: PoolScope::Task,
                                                scope_id: &task_id,
                                                max_failures,
                                                reason: &reason,
                                                backoff_ms: orphan_backoff,
                                                now_ms,
                                            },
                                            &mut slot,
                                            &mut rec.runs,
                                            &mut ledger.latest_runs,
                                            report,
                                        );
                                    }
                                }
                            }
                        }
                        PoolBinding::Role | PoolBinding::GoalShepherd => {
                            match self.evaluate_slot_checkpoint(
                                state_dir.as_deref(),
                                &mut slot,
                                &task_id,
                                true,
                                stopped_by_parent,
                            ) {
                                CheckpointDecision::Resume { ckpt, next_streak } => {
                                    self.apply_checkpoint_resume(
                                        (caller, PoolScope::Task, &task_id),
                                        &mut slot,
                                        (&mut rec.runs, &mut ledger.latest_runs),
                                                                        (&ckpt, next_streak, now_ms),
                                        report,
                                    );
                                }
                                CheckpointDecision::Exhausted(reason) => {
                                    self.retire_ephemeral_actor(
                                        &slot.principal,
                                        "checkpoint_resume_exhausted",
                                        report,
                                    );
                                    self.record_role_slot_failure(
                                        SlotFailureCtx {
                                            caller,
                                            escalation_target: &cfg.escalation_target,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task_id,
                                            max_failures,
                                            reason: &reason,
                                            backoff_ms: None,
                                            now_ms,
                                        },
                                        &mut slot,
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        report,
                                    );
                                }
                                CheckpointDecision::None { rejected }
                                    if self.is_clean_slot_shutdown_interrupt(
                                        &slot,
                                        &rec.runs,
                                        supervisor_restarted,
                                        had_error,
                                        stopped_by_parent,
                                    ) =>
                                {
                                    let has_tape = slot
                                        .tape_path
                                        .as_deref()
                                        .is_some_and(|p| is_non_empty_file(Path::new(p)));
                                    slot.resumable = !rejected
                                        && slot.lifecycle == RoleLifecycle::Scoped
                                        && has_tape;
                                    slot.pending_resume = slot.resumable;
                                    if slot.lifecycle == RoleLifecycle::Oneshot {
                                        slot.retired = true;
                                    }
                                    slot.consecutive_checkpoint_resumes = 0;
                                    slot.last_outcome = Some(RunOutcome::Interrupted);
                                    let (note, retire_reason) = if supervisor_restarted {
                                        ("supervisor restarted", "supervisor_restarted")
                                    } else {
                                        ("interrupted by shutdown signal", "interrupted")
                                    };
                                    self.emit_slot_exit(
                                        caller,
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        RoleSlotExit {
                                            slot: &slot,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task_id,
                                            outcome: RunOutcome::Interrupted,
                                            summary: Some(note.into()),
                                            now_ms,
                                        },
                                    );
                                    self.retire_ephemeral_actor(
                                        &slot.principal,
                                        retire_reason,
                                        report,
                                    );
                                }
                                CheckpointDecision::None { .. } if had_error => {
                                    let reason = err_msg.unwrap_or_else(|| {
                                        format!("'{}' exited with error", slot.principal)
                                    });
                                    self.retire_ephemeral_actor(&slot.principal, "failed", report);
                                    self.record_role_slot_failure(
                                        SlotFailureCtx {
                                            caller,
                                            escalation_target: &cfg.escalation_target,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task_id,
                                            max_failures,
                                            reason: &reason,
                                            backoff_ms: None,
                                            now_ms,
                                        },
                                        &mut slot,
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        report,
                                    );
                                }
                                CheckpointDecision::None { .. } => {
                                    slot.consecutive_failures = 0;
                                    slot.consecutive_checkpoint_resumes = 0;
                                    slot.last_outcome = Some(RunOutcome::Completed);
                                    slot.last_error = None;
                                    slot.resumable = slot.lifecycle == RoleLifecycle::Scoped;
                                    if slot.lifecycle == RoleLifecycle::Oneshot {
                                        slot.retired = true;
                                    }
                                    self.emit_slot_exit(
                                        caller,
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        RoleSlotExit {
                                            slot: &slot,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task_id,
                                            outcome: RunOutcome::Completed,
                                            summary: None,
                                            now_ms,
                                        },
                                    );
                                    self.retire_ephemeral_actor(
                                        &slot.principal,
                                        "completed",
                                        report,
                                    );
                                }
                            }
                        }
                    }
                } else if !slot.parked {
                    match slot.binding {
                        PoolBinding::TaskClaim if !slot.retired => {
                            if cur_status.as_deref() != Some("in_progress") {
                                slot.awaiting_tool_access = false;
                            } else if slot.awaiting_tool_access {
                                if !task_has_pending_tool_access(&self.store, &task_id)? {
                                    slot.awaiting_tool_access = false;
                                    if slot.lifecycle == RoleLifecycle::Scoped && slot.resumable {
                                        slot.pending_resume = true;
                                        released_resume_locks.push(task_id.clone());
                                    }
                                }
                            } else if !slot.pending_resume {
                                let returned_from_review = slot.last_outcome
                                    == Some(RunOutcome::HandedOff)
                                    && (slot.last_status_seen.as_deref() == Some("in_review")
                                        || event_cache.has_changes_requested(&task_id, &slot));
                                if returned_from_review
                                    || self.should_resume_inactive_interrupted_slot(
                                        state_dir.as_deref(),
                                        &mut slot,
                                        &task_id,
                                        Some(rec),
                                    )
                                {
                                    slot.pending_resume = true;
                                    released_resume_locks.push(task_id.clone());
                                }
                            }
                        }
                        PoolBinding::TaskClaim
                            if slot.retired
                                && slot.lifecycle == RoleLifecycle::Scoped
                                && matches!(
                                    slot.last_status_seen.as_deref(),
                                    Some("approved" | "blocked")
                                )
                                && matches!(cur_status.as_deref(), Some("todo" | "in_progress")) =>
                        {
                            if slot.tape_path.is_none() {
                                self.refresh_slot_tape(&mut slot, state_dir.as_deref());
                            }
                            let slot_scheme =
                                slot.scheme.as_deref().unwrap_or(&cfg.worker_target_scheme);
                            let slot_custom_cmd = pools
                                .get(&slot.role)
                                .is_some_and(ResolvedRolePool::is_custom_cmd);
                            let has_readable_session =
                                slot_has_readable_session(&slot, slot_scheme, slot_custom_cmd);
                            let stopped_by_parent = self.is_slot_stopped_by_parent(&slot.principal);
                            if can_rearm_retired_claim_slot(
                                &slot,
                                &rec.runs,
                                cur_status.as_deref(),
                                stopped_by_parent,
                                has_readable_session,
                            ) {
                                slot.retired = false;
                                slot.resumable = true;
                                if cur_status.as_deref() == Some("in_progress")
                                    && (node.as_ref().is_some_and(|n| task_needs_redispatch(&n.body))
                                        || event_cache.has_changes_requested(&task_id, &slot))
                                {
                                    slot.pending_resume = true;
                                    released_resume_locks.push(task_id.clone());
                                }
                            }
                        }
                        PoolBinding::TaskReview => {
                            if cur_status.as_deref() == Some("in_review") && !slot.pending_resume {
                                let reentered_after_changes = slot.last_outcome
                                    == Some(RunOutcome::ChangesRequested)
                                    && (slot.last_status_seen.as_deref() != Some("in_review")
                                        || event_cache
                                            .find_verdict_in_window(
                                                &task_id,
                                                &slot.principal,
                                                slot.dispatch_seq,
                                            )
                                            .0
                                            .is_some_and(|(_, vs)| {
                                                event_cache.has_in_review_after(&task_id, vs)
                                            }));
                                // Re-run an approved or retired review seat whenever the task left
                                // `in_review` and re-entered (including `retired == false` when a
                                // submit failure reverted `approved -> in_progress` before the R1
                                // process exit was reconciled, and between-sweep transitions).
                                let reentered_after_approval_or_retire = match slot.last_outcome {
                                    Some(RunOutcome::Approved) => {
                                        slot.last_status_seen.as_deref() != Some("in_review")
                                            || event_cache
                                                .find_verdict_in_window(
                                                    &task_id,
                                                    &slot.principal,
                                                    slot.dispatch_seq,
                                                )
                                                .0
                                                .is_some_and(|(_, vs)| {
                                                    event_cache.has_non_in_review_status_after(
                                                        &task_id, vs,
                                                    )
                                                })
                                    }
                                    Some(RunOutcome::Retired) => {
                                        slot.last_status_seen.as_deref() != Some("in_review")
                                            || event_cache.has_non_in_review_status_after(
                                                &task_id,
                                                slot.dispatch_seq,
                                            )
                                    }
                                    _ => false,
                                };
                                let resumed_interrupt = !slot.retired
                                    && self.should_resume_inactive_interrupted_slot(
                                        state_dir.as_deref(),
                                        &mut slot,
                                        &task_id,
                                        None,
                                    );
                                if reentered_after_changes
                                    || reentered_after_approval_or_retire
                                    || resumed_interrupt
                                {
                                    slot.pending_resume = true;
                                }
                            }
                        }
                        PoolBinding::Role if !slot.retired => {
                            let want_status =
                                pools.get(&slot.role).and_then(|p| p.on_status.as_deref());
                            if !slot.pending_resume
                                && want_status.is_none_or(|want| cur_status.as_deref() == Some(want))
                                && self.should_resume_inactive_interrupted_slot(
                                    state_dir.as_deref(),
                                    &mut slot,
                                    &task_id,
                                    None,
                                )
                            {
                                slot.pending_resume = true;
                            } else if let Some(want) = want_status {
                                if cur_status.as_deref() == Some(want)
                                    && slot.last_status_seen.as_deref() != Some(want)
                                    && slot.last_outcome == Some(RunOutcome::Completed)
                                {
                                    slot.pending_resume = true;
                                }
                            }
                        }
                        PoolBinding::TaskClaim | PoolBinding::Role | PoolBinding::GoalShepherd => {}
                    }
                } else if slot.binding == PoolBinding::TaskReview
                    && cur_status.as_deref() == Some("in_review")
                {
                    let reentered =
                        slot.last_status_seen.as_deref().is_some_and(|prev| prev != "in_review");
                    let cur_rev_key =
                        node.as_ref().map(|n| orphan_review_rev_key(n, task_updated_ms(n)));
                    let orphan_cap_new_rev = slot.orphan_rewakes
                        >= DEFAULT_MAX_ORPHAN_REVIEW_REWAKES
                        && cur_rev_key.is_some()
                        && cur_rev_key.as_deref() != slot.orphan_rewake_key.as_deref();
                    if reentered || orphan_cap_new_rev {
                        slot.parked = false;
                        slot.consecutive_failures = 0;
                        slot.orphan_rewakes = 0;
                        slot.orphan_rewake_key = None;
                        slot.next_retry_at_ms = None;
                        if reentered {
                            slot.pending_resume = true;
                        } else {
                            slot.last_outcome = Some(RunOutcome::Retired);
                        }
                    }
                }
                slot.last_status_seen = cur_status.clone();
                rec.role_slots.insert(key, slot);
            }
        }

        // Reconcile non-task (`PoolScope::Thread`) scopes with the same lifecycle rules.
        let scope_ids: Vec<String> = ledger.thread_scopes.keys().cloned().collect();
        let mut scope_nodes = fetch_nodes_batched(&self.store, &scope_ids)?;
        for scope_id in scope_ids {
            let node = scope_nodes.remove(&scope_id).flatten();
            let is_deleted = node.as_ref().is_some_and(|n| n.deleted);
            let cur_status = node
                .as_ref()
                .filter(|n| !n.deleted)
                .and_then(|n| status_of(&n.tags, &n.body));
            let is_terminal = is_deleted || cur_status.as_deref().is_some_and(is_scope_terminal_status);
            let Some(rec) = ledger.thread_scopes.get_mut(&scope_id) else {
                continue;
            };
            let slot_keys: Vec<String> = rec.role_slots.keys().cloned().collect();
            for key in slot_keys {
                let Some(mut slot) = rec.role_slots.remove(&key) else {
                    continue;
                };
                if running_workers.contains(&slot.principal) {
                    if is_deleted
                        || matches!(
                            cur_status.as_deref(),
                            Some("cancelled" | "canceled" | "blocked")
                        )
                    {
                        cancelled_stops.push((
                            slot.principal.clone(),
                            slot.pid,
                            slot.trace_id.clone(),
                            false,
                        ));
                    }
                    slot.last_status_seen = cur_status.clone();
                    rec.role_slots.insert(key, slot);
                    continue;
                }
                if slot.active || (slot.resumable && slot.tape_path.is_none()) {
                    self.refresh_slot_tape(&mut slot, state_dir.as_deref());
                }
                let max_failures = pools
                    .get(&slot.role)
                    .map_or(cfg.max_consecutive_failures, |p| p.max_consecutive_failures);
                let (err_msg, had_error) = if slot.active {
                    self.slot_exit_error(&slot.principal)
                } else {
                    (None, false)
                };
                if is_terminal {
                    remove_checkpoint_for_principal(state_dir.as_deref(), &slot.principal);
                    slot.consecutive_checkpoint_resumes = 0;
                    if slot.active {
                        let outcome = if had_error { RunOutcome::Failed } else { RunOutcome::Retired };
                        slot.active = false;
                        slot.pid = None;
                        slot.last_outcome = Some(outcome);
                        slot.completed_at_ms = Some(now_ms);
                        self.emit_slot_exit(
                            caller,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            RoleSlotExit {
                                slot: &slot,
                                scope_kind: PoolScope::Thread,
                                scope_id: &scope_id,
                                outcome,
                                summary: err_msg,
                                now_ms,
                            },
                        );
                    }
                    if !slot.retired {
                        slot.resumable = false;
                        slot.pending_resume = false;
                        slot.awaiting_tool_access = false;
                        slot.retired = true;
                        self.retire_ephemeral_actor(&slot.principal, "scope_terminal", report);
                    }
                } else if slot.active {
                    slot.active = false;
                    slot.pid = None;
                    slot.completed_at_ms = Some(now_ms);
                    let stopped_by_parent = self.is_slot_stopped_by_parent(&slot.principal);
                    match self.evaluate_slot_checkpoint(
                        state_dir.as_deref(),
                        &mut slot,
                        &scope_id,
                        true,
                        stopped_by_parent,
                    ) {
                        CheckpointDecision::Resume { ckpt, next_streak } => {
                            self.apply_checkpoint_resume(
                                (caller, PoolScope::Thread, &scope_id),
                                &mut slot,
                                (&mut rec.runs, &mut ledger.latest_runs),
                                                                (&ckpt, next_streak, now_ms),
                                report,
                            );
                        }
                        CheckpointDecision::Exhausted(reason) => {
                            self.retire_ephemeral_actor(
                                &slot.principal,
                                "checkpoint_resume_exhausted",
                                report,
                            );
                            self.record_role_slot_failure(
                                SlotFailureCtx {
                                    caller,
                                    escalation_target: &cfg.escalation_target,
                                    scope_kind: PoolScope::Thread,
                                    scope_id: &scope_id,
                                    max_failures,
                                    reason: &reason,
                                    backoff_ms: None,
                                    now_ms,
                                },
                                &mut slot,
                                &mut rec.runs,
                                &mut ledger.latest_runs,
                                report,
                            );
                        }
                        CheckpointDecision::None { rejected }
                            if self.is_clean_slot_shutdown_interrupt(
                                &slot,
                                &rec.runs,
                                supervisor_restarted,
                                had_error,
                                stopped_by_parent,
                            ) =>
                        {
                            let has_tape = slot
                                .tape_path
                                .as_deref()
                                .is_some_and(|p| is_non_empty_file(Path::new(p)));
                            slot.resumable =
                                !rejected && slot.lifecycle == RoleLifecycle::Scoped && has_tape;
                            slot.pending_resume = slot.resumable;
                            if slot.lifecycle == RoleLifecycle::Oneshot {
                                slot.retired = true;
                            }
                            slot.consecutive_checkpoint_resumes = 0;
                            slot.last_outcome = Some(RunOutcome::Interrupted);
                            let (note, retire_reason) = if supervisor_restarted {
                                ("supervisor restarted", "supervisor_restarted")
                            } else {
                                ("interrupted by shutdown signal", "interrupted")
                            };
                            self.emit_slot_exit(
                                caller,
                                &mut rec.runs,
                                &mut ledger.latest_runs,
                                RoleSlotExit {
                                    slot: &slot,
                                    scope_kind: PoolScope::Thread,
                                    scope_id: &scope_id,
                                    outcome: RunOutcome::Interrupted,
                                    summary: Some(note.into()),
                                    now_ms,
                                },
                            );
                            self.retire_ephemeral_actor(&slot.principal, retire_reason, report);
                        }
                        CheckpointDecision::None { .. } if had_error => {
                            let reason = err_msg
                                .unwrap_or_else(|| format!("'{}' exited with error", slot.principal));
                            self.retire_ephemeral_actor(&slot.principal, "failed", report);
                            self.record_role_slot_failure(
                                SlotFailureCtx {
                                    caller,
                                    escalation_target: &cfg.escalation_target,
                                    scope_kind: PoolScope::Thread,
                                    scope_id: &scope_id,
                                    max_failures,
                                    reason: &reason,
                                    backoff_ms: None,
                                    now_ms,
                                },
                                &mut slot,
                                &mut rec.runs,
                                &mut ledger.latest_runs,
                                report,
                            );
                        }
                        CheckpointDecision::None { .. } => {
                            slot.consecutive_failures = 0;
                            slot.consecutive_checkpoint_resumes = 0;
                            slot.last_outcome = Some(RunOutcome::Completed);
                            slot.last_error = None;
                            slot.resumable = slot.lifecycle == RoleLifecycle::Scoped;
                            if slot.lifecycle == RoleLifecycle::Oneshot {
                                slot.retired = true;
                            }
                            self.emit_slot_exit(
                                caller,
                                &mut rec.runs,
                                &mut ledger.latest_runs,
                                RoleSlotExit {
                                    slot: &slot,
                                    scope_kind: PoolScope::Thread,
                                    scope_id: &scope_id,
                                    outcome: RunOutcome::Completed,
                                    summary: None,
                                    now_ms,
                                },
                            );
                            self.retire_ephemeral_actor(&slot.principal, "completed", report);
                        }
                    }
                } else if !slot.parked
                    && !slot.retired
                    && !slot.pending_resume
                    && self.should_resume_inactive_interrupted_slot(
                        state_dir.as_deref(),
                        &mut slot,
                        &scope_id,
                        None,
                    )
                {
                    slot.pending_resume = true;
                }
                slot.last_status_seen = cur_status.clone();
                rec.role_slots.insert(key, slot);
            }
        }
        self.reconcile_goal_role_slots(
            ReconcileCtx {
                caller,
                cfg,
                pools,
                ledger,
                running_workers,
                supervisor_restarted,
                now_ms,
                report,
                released_resume_locks,
                cancelled_stops,
            },
            state_dir.as_deref(),
        )?;
        Ok(())
    }

    fn reconcile_goal_role_slots(
        &self,
        ctx: ReconcileCtx<'_>,
        state_dir: Option<&Path>,
    ) -> Result<(), String> {
        /// Upper bound on waiting for a terminal PM shepherd's active closeout turn before
        /// stopping it so a wedged turn cannot leak a `keep_alive` process indefinitely.
        const GOAL_PM_CLOSEOUT_GRACE_MS: i64 = 300_000;
        let ReconcileCtx {
            caller,
            cfg,
            pools,
            ledger,
            running_workers,
            supervisor_restarted,
            now_ms,
            report,
            cancelled_stops,
            ..
        } = ctx;
        let goal_ids: Vec<String> = ledger.goal_scopes.keys().cloned().collect();
        for goal_id in goal_ids {
            let node = self.store.node_get(&goal_id)?;
            let is_missing_or_deleted = node.as_ref().is_none_or(|n| n.deleted);
            let cur_status = node
                .as_ref()
                .filter(|n| !n.deleted)
                .and_then(|n| status_of(&n.tags, &n.body));
            let is_terminal = is_missing_or_deleted
                || cur_status.as_deref().is_some_and(crate::task_shepherd::is_shepherd_terminal_status);
            let declared_owner = node.as_ref().and_then(crate::task_shepherd::task_declared_pm_owner);
            let below_multi_child = !is_terminal
                && !node.as_ref().is_some_and(|n| {
                    crate::task_shepherd::is_multi_child_parent_sync(&self.store, n).unwrap_or(false)
                });
            let Some(rec) = ledger.goal_scopes.get_mut(&goal_id) else {
                continue;
            };
            let slot_keys: Vec<String> = rec.role_slots.keys().cloned().collect();
            for key in slot_keys {
                let Some(mut slot) = rec.role_slots.remove(&key) else {
                    continue;
                };
                let owner_changed = !is_terminal
                    && declared_owner.as_deref() != Some(norm_actor_id(&slot.principal).as_str());
                let should_retire = is_terminal || owner_changed || below_multi_child;
                let actor = crate::actors::actor_get(&self.store, &slot.principal).ok().flatten();
                if running_workers.contains(&slot.principal) {
                    // Re-adopt a shepherd paged back in on demand by `ActorBridge`.
                    if !slot.active {
                        slot.active = true;
                        slot.retired = false;
                        slot.pending_resume = false;
                    }
                    if should_retire {
                        let waiting_closeout = is_terminal
                            && !is_missing_or_deleted
                            && actor.as_ref().is_some_and(|a| {
                                a.is_turn_active()
                                    && a.meta
                                        .get(crate::activity::META_ACTIVE_TURN_STARTED_MS)
                                        .and_then(Value::as_i64)
                                        .is_none_or(|started| {
                                            now_ms.saturating_sub(started)
                                                < GOAL_PM_CLOSEOUT_GRACE_MS
                                        })
                            });
                        if !waiting_closeout {
                            cancelled_stops.push((
                                slot.principal.clone(),
                                slot.pid,
                                slot.trace_id.clone(),
                                false,
                            ));
                        }
                    }
                    slot.last_status_seen = cur_status.clone();
                    rec.role_slots.insert(key, slot);
                    continue;
                }
                if slot.active || (slot.resumable && slot.tape_path.is_none()) {
                    self.refresh_slot_tape(&mut slot, state_dir);
                }
                let max_failures = pools
                    .get(&slot.role)
                    .map_or(cfg.max_consecutive_failures, |p| p.max_consecutive_failures);
                let (err_msg, had_error) = if slot.active {
                    self.slot_exit_error(&slot.principal)
                } else {
                    (None, false)
                };
                if should_retire {
                    self.finalize_retired_goal_slot(
                        GoalRetireCtx {
                            caller,
                            escalation_target: &cfg.escalation_target,
                            goal_id: &goal_id,
                            goal_node: node.as_ref(),
                            cur_status: cur_status.as_deref(),
                            is_terminal,
                            had_error: had_error
                                && !self.is_slot_stopped_by_parent(&slot.principal),
                            err_msg,
                            state_dir,
                            now_ms,
                        },
                        &mut slot,
                        rec,
                        &mut ledger.latest_runs,
                        report,
                    );
                } else if slot.active {
                    slot.active = false;
                    slot.pid = None;
                    slot.completed_at_ms = Some(now_ms);
                    let last_exit = self.spawn.last_exit(&slot.principal);
                    let is_paged_out = actor.as_ref().is_some_and(is_paged_out_actor)
                        || last_exit.as_ref().is_some_and(|e| {
                            e.stopped_by_parent
                                && e.stop_reason.as_deref()
                                    == Some(crate::actor_bridge::watchdog::REASON_IDLE_PAGE_OUT)
                        });
                    let parent_shutdown = last_exit.as_ref().is_some_and(|e| {
                        e.stopped_by_parent && e.stop_reason.as_deref() == Some("parent_shutdown")
                    });
                    let manually_stopped = !is_paged_out
                        && (actor.as_ref().is_some_and(|a| {
                            a.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true)
                        }) || last_exit
                            .as_ref()
                            .is_some_and(|e| e.stopped_by_parent && !parent_shutdown));
                    if is_paged_out {
                        slot.resumable = true;
                        slot.pending_resume = false;
                        slot.last_outcome = Some(RunOutcome::Completed);
                        self.emit_slot_exit(
                            caller,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            RoleSlotExit {
                                slot: &slot,
                                scope_kind: PoolScope::Goal,
                                scope_id: &goal_id,
                                outcome: RunOutcome::Completed,
                                summary: Some("paged_out".into()),
                                now_ms,
                            },
                        );
                    } else if manually_stopped {
                        remove_checkpoint_for_principal(state_dir, &slot.principal);
                        slot.resumable = false;
                        slot.pending_resume = false;
                        slot.parked = true;
                        slot.retired = true;
                        slot.last_outcome = Some(RunOutcome::Retired);
                        self.emit_slot_exit(
                            caller,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            RoleSlotExit {
                                slot: &slot,
                                scope_kind: PoolScope::Goal,
                                scope_id: &goal_id,
                                outcome: RunOutcome::Retired,
                                summary: Some("stopped_by_parent".into()),
                                now_ms,
                            },
                        );
                        self.retire_ephemeral_actor(&slot.principal, "manually_stopped", report);
                    } else {
                        match self.evaluate_slot_checkpoint(
                            state_dir,
                            &mut slot,
                            &goal_id,
                            true,
                            false,
                        ) {
                            CheckpointDecision::Resume { ckpt, next_streak } => {
                                self.apply_checkpoint_resume(
                                    (caller, PoolScope::Goal, &goal_id),
                                    &mut slot,
                                    (&mut rec.runs, &mut ledger.latest_runs),
                                    (&ckpt, next_streak, now_ms),
                                    report,
                                );
                            }
                            CheckpointDecision::Exhausted(reason) => {
                                self.retire_ephemeral_actor(
                                    &slot.principal,
                                    "checkpoint_resume_exhausted",
                                    report,
                                );
                                self.record_role_slot_failure(
                                    SlotFailureCtx {
                                        caller,
                                        escalation_target: &cfg.escalation_target,
                                        scope_kind: PoolScope::Goal,
                                        scope_id: &goal_id,
                                        max_failures,
                                        reason: &reason,
                                        backoff_ms: None,
                                        now_ms,
                                    },
                                    &mut slot,
                                    &mut rec.runs,
                                    &mut ledger.latest_runs,
                                    report,
                                );
                            }
                            CheckpointDecision::None { rejected }
                                if (parent_shutdown
                                    && self.actor_last_turn_error(&slot.principal).is_none())
                                    || self.is_clean_slot_shutdown_interrupt(
                                        &slot,
                                        &rec.runs,
                                        supervisor_restarted,
                                        had_error,
                                        false,
                                    ) =>
                            {
                                let has_tape = slot
                                    .tape_path
                                    .as_deref()
                                    .is_some_and(|p| is_non_empty_file(Path::new(p)));
                                slot.resumable = !rejected && has_tape;
                                slot.pending_resume = true;
                                slot.consecutive_checkpoint_resumes = 0;
                                slot.last_outcome = Some(RunOutcome::Interrupted);
                                let (note, retire_reason) = if supervisor_restarted {
                                    ("supervisor restarted", "supervisor_restarted")
                                } else {
                                    ("interrupted by shutdown signal", "interrupted")
                                };
                                self.emit_slot_exit(
                                    caller,
                                    &mut rec.runs,
                                    &mut ledger.latest_runs,
                                    RoleSlotExit {
                                        slot: &slot,
                                        scope_kind: PoolScope::Goal,
                                        scope_id: &goal_id,
                                        outcome: RunOutcome::Interrupted,
                                        summary: Some(note.into()),
                                        now_ms,
                                    },
                                );
                                self.retire_ephemeral_actor(&slot.principal, retire_reason, report);
                            }
                            CheckpointDecision::None { .. } => {
                                let reason = if had_error {
                                    err_msg.unwrap_or_else(|| {
                                        format!("'{}' exited with error", slot.principal)
                                    })
                                } else {
                                    format!(
                                        "keep_alive PM shepherd '{}' exited unexpectedly while task '{goal_id}' is open",
                                        slot.principal
                                    )
                                };
                                self.retire_ephemeral_actor(&slot.principal, "failed", report);
                                self.record_role_slot_failure(
                                    SlotFailureCtx {
                                        caller,
                                        escalation_target: &cfg.escalation_target,
                                        scope_kind: PoolScope::Goal,
                                        scope_id: &goal_id,
                                        max_failures,
                                        reason: &reason,
                                        backoff_ms: None,
                                        now_ms,
                                    },
                                    &mut slot,
                                    &mut rec.runs,
                                    &mut ledger.latest_runs,
                                    report,
                                );
                            }
                        }
                    }
                } else if !slot.parked
                    && !slot.retired
                    && !slot.pending_resume
                    && !actor.as_ref().is_some_and(is_paged_out_actor)
                    && self.should_resume_inactive_interrupted_slot(
                        state_dir,
                        &mut slot,
                        &goal_id,
                        None,
                    )
                {
                    slot.pending_resume = true;
                }
                slot.last_status_seen = cur_status.clone();
                rec.role_slots.insert(key, slot);
            }
        }
        Ok(())
    }

    fn finalize_retired_goal_slot(
        &self,
        ctx: GoalRetireCtx<'_>,
        slot: &mut RoleSlotState,
        rec: &mut ScopeDispatchRecord,
        latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
        report: &mut DispatchSweepReport,
    ) {
        remove_checkpoint_for_principal(ctx.state_dir, &slot.principal);
        slot.consecutive_checkpoint_resumes = 0;
        if slot.active {
            self.refresh_slot_tape(slot, ctx.state_dir);
            let outcome = if ctx.had_error { RunOutcome::Failed } else { RunOutcome::Retired };
            let summary = ctx.err_msg.as_deref().or(ctx.cur_status).map(str::to_string);
            slot.active = false;
            slot.pid = None;
            slot.last_outcome = Some(outcome);
            slot.completed_at_ms = Some(ctx.now_ms);
            self.emit_slot_exit(
                ctx.caller,
                &mut rec.runs,
                latest_runs,
                RoleSlotExit {
                    slot,
                    scope_kind: PoolScope::Goal,
                    scope_id: ctx.goal_id,
                    outcome,
                    summary,
                    now_ms: ctx.now_ms,
                },
            );
        }
        if !slot.retired {
            slot.resumable = false;
            slot.pending_resume = false;
            slot.retired = true;
            slot.parked = false;
            slot.consecutive_failures = 0;
            slot.next_retry_at_ms = None;
            if let Ok(Some(actor)) = crate::actors::actor_get(&self.store, &slot.principal) {
                let pm_caller = Caller::new(&slot.principal);
                if is_paged_out_actor(&actor) {
                    let _ = crate::actor_bridge::watchdog::clear_paged_out_meta(
                        &self.store,
                        &slot.principal,
                    );
                }
                if actor.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true) {
                    let _ = crate::actors::actor_patch_meta(
                        &self.store,
                        &pm_caller,
                        &slot.principal,
                        [(META_MANUALLY_STOPPED.into(), None)],
                        None,
                    );
                }
                if actor.working_on.is_some() {
                    let _ = crate::actors::set_working_on(&self.store, &pm_caller, None);
                }
            }
            let reason = if ctx.is_terminal { "goal_terminal" } else { "goal_owner_changed" };
            self.retire_ephemeral_actor(&slot.principal, reason, report);
        } else if ctx.is_terminal && slot.parked {
            // Allow clean re-dispatch if a closed goal is later reopened.
            slot.parked = false;
            slot.consecutive_failures = 0;
            slot.next_retry_at_ms = None;
        }
        if ctx.is_terminal && !rec.receipt_emitted {
            self.emit_task_pm_receipt(&ctx, &slot.principal);
            rec.receipt_emitted = true;
        }
    }

    fn emit_task_pm_receipt(&self, ctx: &GoalRetireCtx<'_>, principal: &str) {
        let pm_bare = strip_agent_prefix(principal);
        let pm_id = norm_actor_id(principal);
        let status = ctx.cur_status.unwrap_or("deleted");
        let raw_title = ctx
            .goal_node
            .and_then(|n| opt_trimmed_str(n.body.get("title").and_then(Value::as_str)))
            .unwrap_or(ctx.goal_id);
        let title = crate::task_shepherd::compact_single_line(raw_title, 96);
        let origin_thread_id = ctx.goal_node.and_then(crate::task_shepherd::task_origin_thread_id);
        let steps = crate::task_shepherd::parent_child_ids(&self.store, ctx.goal_id).unwrap_or_default();
        let step_count = steps.len();
        let done_steps = steps
            .iter()
            .filter(|tid| {
                self.store
                    .node_get(tid)
                    .ok()
                    .flatten()
                    .filter(|n| !n.deleted)
                    .is_some_and(|n| status_of(&n.tags, &n.body).as_deref() == Some("done"))
            })
            .count();
        let thread_part = origin_thread_id
            .as_deref()
            .map(|t| format!(", thread={t}"))
            .unwrap_or_default();
        let summary = format!(
            "[pm-receipt] {} ({status}) closed by @{pm_bare} ({done_steps}/{step_count} steps done{thread_part}): {title}",
            ctx.goal_id
        );
        // Target `node:<goal_id>` (with `recipient` in payload) so non-escalated completion
        // receipts never wake `lead`'s raw `StoreWatcher` while `WakeRouter` records a compact
        // `wake.preview` for `recipient`.
        let _ = self.store.emit_event(
            ctx.caller,
            crate::task_shepherd::EVENT_TASK_PM_RECEIPT,
            &format!("node:{}", ctx.goal_id),
            Some(json!({
                "goal_id": ctx.goal_id,
                "node_id": ctx.goal_id,
                "pm_id": pm_id,
                "status": status,
                "title": title,
                "origin_thread_id": origin_thread_id,
                "step_count": step_count,
                "done_steps": done_steps,
                "recipient": ctx.escalation_target,
                "escalation": false,
                "closed_at_ms": ctx.now_ms,
                "summary": summary,
                "text": summary,
            })),
        );
    }

    /// Clears stale per-task `parked` and circuit/failure counters for tracked tasks that are
    /// missing, soft-deleted, or hard-terminal, keeping active/blocked tasks and historical
    /// telemetry intact. Skips lookups for already-clean records and skips lookup errors so
    /// transient Store failures never unpark an active task.
    fn reconcile_terminal_park_state(
        &self,
        ledger: &mut DispatchLedger,
        released_locks: &mut Vec<String>,
    ) {
        let mut principals_to_unstop: Vec<String> = Vec::new();
        let parked_ids: Vec<String> = ledger
            .tasks
            .iter()
            .filter(|(_, rec)| rec.has_park_or_failure_state())
            .map(|(id, _)| id.clone())
            .collect();
        let mut parked_nodes = fetch_nodes_batched_best_effort(&self.store, &parked_ids);
        for (task_id, rec) in &mut ledger.tasks {
            if !rec.has_park_or_failure_state() {
                continue;
            }
            let node = match parked_nodes.remove(task_id).unwrap_or(Ok(None)) {
                Ok(n) => n,
                Err(err) => {
                    eprintln!(
                        "[task_dispatch] terminal park-state lookup skipped for '{task_id}': {err}"
                    );
                    continue;
                }
            };
            if is_task_node_missing_or_terminal(node.as_ref()) {
                rec.clear_terminal_park_state();
            } else if let Some(ref n) = node {
                if let Some(reset_ms) = task_circuit_reset_at_ms(&n.body) {
                    let is_fresh =
                        rec.consumed_circuit_reset_ms.is_none_or(|prev| reset_ms > prev);
                    let st = status_of(&n.tags, &n.body).unwrap_or_else(|| "todo".into());
                    if is_fresh
                        && st != "blocked"
                        && !has_tag(&n.tags, TAG_PARKED)
                        && !has_tag(&n.tags, TAG_CIRCUIT_OPEN)
                        && n.body.get("circuit_open").and_then(Value::as_bool) != Some(true)
                    {
                        let is_todo = st == "todo";
                        for bare in rec.apply_circuit_reset(reset_ms, is_todo) {
                            if !principals_to_unstop.contains(&bare) {
                                principals_to_unstop.push(bare);
                            }
                        }
                        let has_active_claim = rec
                            .role_slots
                            .values()
                            .any(|s| s.active && s.binding == PoolBinding::TaskClaim);
                        if is_todo
                            && !has_active_claim
                            && !released_locks.iter().any(|t| t == task_id)
                        {
                            released_locks.push(task_id.clone());
                        }
                    }
                }
            }
        }
        for bare in principals_to_unstop {
            let exit_stopped = self
                .spawn
                .last_exit(&bare)
                .is_some_and(|e| e.stopped_by_parent);
            let actor_stopped = actor_get(&self.store, &bare)
                .ok()
                .flatten()
                .as_ref()
                .is_some_and(is_actor_manually_stopped);
            if exit_stopped {
                self.spawn.clear_last_exit(&bare);
            }
            if actor_stopped {
                set_actor_manually_stopped_flag(&self.store, &bare, false);
            }
            if exit_stopped || actor_stopped {
                advance_cursor_past_shutdown(&self.store, &bare);
            }
        }
    }

    fn retire_terminal_role_slots(
        &self,
        caller: &Caller,
        escalation_target: &str,
        ledger: &mut DispatchLedger,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) {
        let mut running: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| c.principal)
            .collect();
        self.augment_live_slot_pids(ledger, &mut running);
        let state_dir = self.spawn.config().state_dir;
        for (task_id, rec) in &mut ledger.tasks {
            if rec.role_slots.is_empty() {
                continue;
            }
            let node = self
                .store
                .node_get(task_id)
                .ok()
                .flatten()
                .filter(|n| !n.deleted);
            if node.as_ref().is_some_and(is_task_user_stopped) {
                continue;
            }
            let cur_status =
                node.map(|n| status_of(&n.tags, &n.body).unwrap_or_else(|| "todo".into()));
            if !cur_status.as_deref().is_none_or(is_scope_terminal_status) {
                continue;
            }
            for slot in rec.role_slots.values_mut() {
                if running.contains(&slot.principal) {
                    continue;
                }
                remove_checkpoint_for_principal(state_dir.as_deref(), &slot.principal);
                slot.consecutive_checkpoint_resumes = 0;
                if slot.active {
                    self.refresh_slot_tape(slot, state_dir.as_deref());
                    slot.active = false;
                    slot.pid = None;
                    slot.completed_at_ms = Some(now_ms);
                    slot.last_outcome = Some(RunOutcome::Retired);
                    self.emit_slot_exit(
                        caller,
                        &mut rec.runs,
                        &mut ledger.latest_runs,
                        RoleSlotExit {
                            slot,
                            scope_kind: PoolScope::Task,
                            scope_id: task_id,
                            outcome: RunOutcome::Retired,
                            summary: cur_status.clone(),
                            now_ms,
                        },
                    );
                }
                if !slot.retired {
                    slot.resumable = false;
                    slot.pending_resume = false;
                    slot.retired = true;
                    self.retire_ephemeral_actor(&slot.principal, "scope_terminal", report);
                }
                slot.last_status_seen = cur_status.clone();
            }
        }
        let goal_ids: Vec<String> = ledger.goal_scopes.keys().cloned().collect();
        for goal_id in goal_ids {
            let Some(rec) = ledger.goal_scopes.get_mut(&goal_id) else {
                continue;
            };
            if rec.role_slots.is_empty() {
                continue;
            }
            let Ok(node) = self.store.node_get(&goal_id) else {
                continue;
            };
            let cur_status = node
                .as_ref()
                .filter(|n| !n.deleted)
                .and_then(|n| status_of(&n.tags, &n.body));
            let is_terminal = node.as_ref().is_none_or(crate::task_shepherd::is_shepherd_terminal_node);
            let declared_owner = node.as_ref().and_then(crate::task_shepherd::task_declared_pm_owner);
            let below_multi_child = !is_terminal
                && !node.as_ref().is_some_and(|n| {
                    crate::task_shepherd::is_multi_child_parent_sync(&self.store, n).unwrap_or(false)
                });
            let keys: Vec<String> = rec.role_slots.keys().cloned().collect();
            for key in keys {
                let Some(mut slot) = rec.role_slots.remove(&key) else {
                    continue;
                };
                let owner_changed = !is_terminal
                    && declared_owner.as_deref() != Some(norm_actor_id(&slot.principal).as_str());
                if (is_terminal || owner_changed || below_multi_child)
                    && !running.contains(&slot.principal)
                {
                    self.finalize_retired_goal_slot(
                        GoalRetireCtx {
                            caller,
                            escalation_target,
                            goal_id: &goal_id,
                            goal_node: node.as_ref(),
                            cur_status: cur_status.as_deref(),
                            is_terminal,
                            had_error: false,
                            err_msg: None,
                            state_dir: state_dir.as_deref(),
                            now_ms,
                        },
                        &mut slot,
                        rec,
                        &mut ledger.latest_runs,
                        report,
                    );
                    slot.last_status_seen = cur_status.clone();
                }
                rec.role_slots.insert(key, slot);
            }
        }
    }

    fn collect_task_review_context(
        &self,
        task: &Node,
        rec: Option<&TaskDispatchRecord>,
    ) -> Result<TaskReviewContext, String> {
        let mut forbidden = BTreeSet::new();
        let add_actor = |set: &mut BTreeSet<String>, raw: &str| {
            let t = raw.trim();
            if !t.is_empty() && t != STORE_PRINCIPAL {
                set.insert(norm_actor_id(t));
            }
        };
        add_actor(&mut forbidden, &task.owner);
        for key in ["owner", "created_by", "creator", "dispatched_worker"] {
            if let Some(raw) = task.body.get(key).and_then(Value::as_str) {
                add_actor(&mut forbidden, raw);
            }
        }
        if let Some(arr) = task.body.get("dispatched_workers").and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                add_actor(&mut forbidden, raw);
            }
        }
        let task_dst = format!("node:{}", task.id);
        for kind in [EDGE_WORKING_ON, EDGE_ASSIGNED_TO] {
            for e in self.store.edge_list_kind(None, Some(&task_dst), Some(kind))? {
                add_actor(&mut forbidden, &e.src);
            }
            for e in self.store.edge_list_kind(Some(&task.id), None, Some(kind))? {
                add_actor(&mut forbidden, &e.dst);
            }
        }

        let own_pool_principals: HashSet<String> = rec
            .into_iter()
            .flat_map(|r| r.role_slots.values())
            .map(|s| norm_actor_id(&s.principal))
            .collect();
        let mut assigned = BTreeSet::new();
        for e in self.store.edge_list_kind(Some(&task.id), None, Some(EDGE_REVIEW_BY))? {
            add_actor(&mut assigned, &e.dst);
        }
        for e in self.store.edge_list_kind(None, Some(&task_dst), Some(EDGE_REVIEW_BY))? {
            add_actor(&mut assigned, &e.src);
        }
        if let Some(arr) = task.body.get("reviewers").and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                add_actor(&mut assigned, raw);
            }
        }
        let mut pinned_standing = 0usize;
        for rev in assigned {
            if own_pool_principals.contains(&rev) || forbidden.contains(&rev) {
                continue;
            }
            if rev.starts_with("human:") {
                pinned_standing += 1;
                continue;
            }
            if let Some(n) = self.store.node_get(&rev)? {
                if is_actor_node_wakeable(&n) && !is_ephemeral_actor(&Actor::from_node(&n, None)) {
                    pinned_standing += 1;
                }
            }
        }

        let mut changes_by: BTreeMap<String, i64> = BTreeMap::new();
        for e in self.store.edge_list_kind(None, Some(&task_dst), Some(EDGE_REQUESTS_CHANGES))? {
            let a = norm_actor_id(&e.src);
            changes_by.entry(a).and_modify(|ts| *ts = (*ts).max(e.created_at)).or_insert(e.created_at);
        }
        let mut approvers: BTreeMap<String, i64> = BTreeMap::new();
        for e in self.store.edge_list_kind(None, Some(&task_dst), Some(EDGE_APPROVES))? {
            let a = norm_actor_id(&e.src);
            if !forbidden.contains(&a) && !changes_by.contains_key(&a) {
                approvers
                    .entry(a)
                    .and_modify(|ts| *ts = (*ts).max(e.created_at))
                    .or_insert(e.created_at);
            }
        }
        Ok(TaskReviewContext { pinned_standing, approvers, changes_by, forbidden })
    }

    /// Retracts live actor-subject verdict edges (`requests_changes` / `approves`) owned by
    /// `actor_id` on `task_id`. Both kinds are in `ACTOR_SUBJECT_EDGE_KINDS`, so `ProtectedWrites`
    /// requires committing as `actor_id` itself.
    fn retract_actor_verdict_edges(&self, task_id: &str, actor_id: &str, kinds: &[&str]) {
        let task_dst = format!("node:{task_id}");
        let Ok(dst_handle) = Handle::parse(&task_dst) else {
            return;
        };
        let mut retract_ops = Vec::new();
        for &kind in kinds {
            let has_edge = self
                .store
                .edge_list_kind(Some(actor_id), Some(&task_dst), Some(kind))
                .is_ok_and(|edges| !edges.is_empty());
            if has_edge {
                retract_ops.push(CommitOp::DeleteEdge {
                    actor: actor_id.to_string(),
                    src: actor_id.to_string(),
                    dst: dst_handle.clone(),
                    kind: Some(kind.into()),
                });
            }
        }
        if !retract_ops.is_empty() {
            if let Err(err) = self.store.commit_as(&Caller::new(actor_id), &[], &retract_ops) {
                eprintln!(
                    "[task_dispatch] failed to retract stale verdict edge(s) for '{actor_id}' on '{task_id}': {err}"
                );
            }
        }
    }

    fn escalate_orphan_review_slot(
        &self,
        ctx: OrphanEscalationCtx<'_>,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let slot_key = role_slot_key(ctx.role, ctx.seat);
        let reason = format!(
            "orphaned in_review re-wake cap reached ({}/{}) for revision '{}'",
            ctx.attempts, DEFAULT_MAX_ORPHAN_REVIEW_REWAKES, ctx.rev_key
        );
        let text = format!(
            "[role_pool] '{}' for task `{}` hit orphan in_review re-wake cap ({}/{}) and was parked: {reason}",
            ctx.role, ctx.task_id, ctx.attempts, DEFAULT_MAX_ORPHAN_REVIEW_REWAKES
        );
        let (principal, consecutive_failures, trace_id) = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let cur_node =
                self.store.node_get(ctx.task_id).ok().flatten().filter(|n| !n.deleted);
            let mut ledger = self.load_ledger()?;
            let mut snap = Some(ledger.clone());
            let Some(rec) = ledger.tasks.get_mut(ctx.task_id) else {
                return Ok(());
            };
            if let Some(ref n) = cur_node {
                rec.observe_circuit_reset(&n.body);
            }
            let Some(slot) = rec.role_slots.get_mut(&slot_key) else {
                return Ok(());
            };
            if slot.parked {
                return Ok(());
            }
            slot.parked = true;
            slot.retired = true;
            slot.resumable = false;
            slot.pending_resume = false;
            slot.last_outcome = Some(RunOutcome::Retired);
            slot.last_error = Some(reason.clone());
            let meta = (slot.principal.clone(), slot.consecutive_failures, slot.trace_id.clone());
            self.save_ledger_if_dirty(&ledger, &mut snap)?;
            meta
        };
        eprintln!("[task_dispatch] {text}");
        report.role_escalated.push(format!("{}:{}", ctx.role, ctx.task_id));
        let esc_target = crate::task_shepherd::resolve_escalation_target_for_node(
            &self.store,
            ctx.task_id,
            ctx.escalation_target,
            Some(&principal),
        );
        let _ = self.store.emit_event(
            ctx.caller,
            EVENT_ROLE_ESCALATED,
            &esc_target,
            Some(json!({
                "role": ctx.role,
                "scope_kind": PoolScope::Task.as_str(),
                "scope_id": ctx.task_id,
                "task_id": ctx.task_id,
                "seat": ctx.seat,
                "principal": principal,
                "consecutive_failures": consecutive_failures,
                "orphan_rewakes": ctx.attempts,
                "max_orphan_rewakes": DEFAULT_MAX_ORPHAN_REVIEW_REWAKES,
                "revision_key": ctx.rev_key,
                "trace_id": trace_id,
                "reason": reason,
                "text": text,
            })),
        );
        Ok(())
    }

    fn set_review_by_edge(
        &self,
        caller: &Caller,
        task_id: &str,
        old_principal: Option<&str>,
        new_principal: &str,
    ) {
        let new_id = norm_actor_id(new_principal);
        let superseded_id = old_principal.map(norm_actor_id).filter(|o| o != &new_id);
        let mut ops = Vec::new();
        if let Some(ref old_id) = superseded_id {
            if let Ok(dst) = Handle::parse(old_id) {
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: task_id.to_string(),
                    dst,
                    kind: Some(EDGE_REVIEW_BY.into()),
                });
            }
        }
        if let Ok(dst) = Handle::parse(&new_id) {
            ops.push(CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: task_id.to_string(),
                dst,
                kind: Some(EDGE_REVIEW_BY.into()),
            });
        }
        if !ops.is_empty() {
            let _ = self.store.commit_as(caller, &[], &ops);
        }
        // Retract a superseded reviewer principal's live `requests_changes` / `approves` edges on
        // seat rotation (`-a<N>` crash fallback, `oneshot` R1 -> R2, or reopened terminal task) so
        // an orphaned `requests_changes` never deadlocks approval and an orphaned `approves` never
        // double-counts a multi-seat requirement. Both kinds are in `ACTOR_SUBJECT_EDGE_KINDS`, so
        // `ProtectedWrites` requires committing as the superseded principal itself.
        if let Some(old_id) = superseded_id {
            self.retract_actor_verdict_edges(
                task_id,
                &old_id,
                &[EDGE_REQUESTS_CHANGES, EDGE_APPROVES],
            );
        }
    }

    async fn dispatch_pool_slot(
        &self,
        req: RoleSlotDispatchReq<'_>,
        report: &mut DispatchSweepReport,
    ) -> Result<bool, String> {
        let slot_key = role_slot_key(&req.pool.role, req.seat);
        let (prior_slot, prior_ws_id, prior_ws_path, known_collided) = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let ledger = self.load_ledger()?;
            match req.scope_kind {
                PoolScope::Task => {
                    let rec = ledger.tasks.get(req.scope_id);
                    let ws_id = req
                        .scope_node
                        .and_then(|n| opt_trimmed_str(n.body.get("workspace_id").and_then(Value::as_str)))
                        .map(str::to_string)
                        .or_else(|| rec.and_then(|r| r.last_workspace_id.clone()));
                    let ws_path = req
                        .scope_node
                        .and_then(|n| opt_trimmed_str(n.body.get("workspace_path").and_then(Value::as_str)))
                        .map(str::to_string)
                        .or_else(|| rec.and_then(|r| r.last_workspace_path.clone()));
                    (
                        rec.and_then(|r| r.role_slots.get(&slot_key)).cloned(),
                        ws_id,
                        ws_path,
                        rec.map(|r| r.collided_workspace_ids.clone()).unwrap_or_default(),
                    )
                }
                PoolScope::Thread => (
                    ledger
                        .thread_scopes
                        .get(req.scope_id)
                        .and_then(|r| r.role_slots.get(&slot_key))
                        .cloned(),
                    None,
                    None,
                    BTreeSet::new(),
                ),
                PoolScope::Goal => (
                    ledger
                        .goal_scopes
                        .get(req.scope_id)
                        .and_then(|r| r.role_slots.get(&slot_key))
                        .cloned(),
                    None,
                    None,
                    BTreeSet::new(),
                ),
            }
        };

        let want_resume = req.pool.lifecycle == RoleLifecycle::Scoped
            && prior_slot.as_ref().is_some_and(|s| s.resumable && !s.retired && !s.active);
        let (mut principal, round, mut attempt, resume_target) = if want_resume {
            let s = prior_slot.as_ref().expect("checked above");
            let rt = resolve_resume_target(
                s,
                req.spawn_state_dir,
                &req.pool.target_scheme,
                req.pool.is_custom_cmd(),
            );
            (s.principal.clone(), s.round.saturating_add(1).max(2), s.attempt.max(1), rt)
        } else {
            let round = prior_slot.as_ref().map_or(1, |s| s.round.saturating_add(1));
            let attempt = match req.pool.lifecycle {
                RoleLifecycle::Oneshot => prior_slot
                    .as_ref()
                    .filter(|s| matches!(s.last_outcome, Some(RunOutcome::Failed | RunOutcome::Interrupted)))
                    .map_or(1, |s| s.attempt.saturating_add(1)),
                _ => prior_slot.as_ref().map_or(1, |s| s.attempt.saturating_add(1)),
            };
            let p = pool_principal_for_scope(
                req.pool,
                req.scope_id,
                req.seat,
                req.total_seats,
                round,
                attempt,
            );
            (p, round, attempt, None)
        };

        // Self-review prohibition: never pick a principal matching a task owner/creator/implementer.
        let mut resume_target = resume_target;
        if req.pool.binding == PoolBinding::TaskReview {
            let mut guard = 0u32;
            while req.forbidden_actors.contains(&norm_actor_id(&principal)) && guard < 16 {
                attempt = attempt.saturating_add(1);
                resume_target = None;
                principal = pool_principal_for_scope(
                    req.pool,
                    req.scope_id,
                    req.seat,
                    req.total_seats,
                    round,
                    attempt,
                );
                guard += 1;
            }
            if req.forbidden_actors.contains(&norm_actor_id(&principal)) {
                return Ok(false);
            }
        } else if req.pool.binding == PoolBinding::GoalShepherd {
            if let Some(declared) =
                req.scope_node.and_then(crate::task_shepherd::task_declared_pm_owner)
            {
                let declared_bare = strip_agent_prefix(&declared).to_string();
                if principal != declared_bare {
                    principal = declared_bare;
                    resume_target = None;
                }
            }
        }

        let resume_ckpt = if want_resume && resume_target.is_some() {
            prior_slot
                .as_ref()
                .filter(|s| s.last_outcome == Some(RunOutcome::Interrupted))
                .and_then(|s| {
                    self.load_valid_slot_checkpoint(req.spawn_state_dir, s, req.scope_id)
                })
        } else {
            if let Some(ref ps) = prior_slot {
                remove_checkpoint_for_principal(req.spawn_state_dir, &ps.principal);
            }
            None
        };
        let eff_ws_id =
            prior_ws_id.clone().or_else(|| resume_ckpt.as_ref().and_then(|(_, c)| c.workspace_id.clone()));
        let eff_ws_path = prior_ws_path
            .as_deref()
            .filter(|p| Path::new(p).is_dir())
            .map(str::to_string)
            .or_else(|| resume_ckpt.as_ref().and_then(|(_, c)| c.cwd.clone()))
            .or_else(|| prior_ws_path.clone());
        let session_id = if resume_target.is_some() {
            prior_slot
                .as_ref()
                .and_then(|s| s.session_id.clone())
                .unwrap_or_else(|| principal.clone())
        } else {
            principal.clone()
        };
        let trace_id = next_role_trace_id(&principal, round, req.now_ms);
        let (mut cwd, workspace, reused_ws) = self.resolve_pool_workspace(
            req.pool,
            req.scope_id,
            attempt,
            eff_ws_path.as_deref(),
        );
        if cwd.is_none() && workspace.is_none() {
            cwd = resume_ckpt
                .as_ref()
                .and_then(|(_, c)| c.cwd.as_deref())
                .map(PathBuf::from)
                .filter(|p| p.is_dir() && self.spawn.allows_child_cwd(p));
        }
        let pending_cl = req
            .scope_node
            .and_then(|n| task_pending_cl(&n.body))
            .or_else(|| resume_ckpt.as_ref().and_then(|(_, c)| c.pending_cl.clone()));
        let forwarded_tags = req.scope_node.map(collect_forwarded_scope_tags).unwrap_or_default();
        let mut prompt = format_role_prompt(
            req.pool,
            req.scope_kind,
            req.scope_id,
            req.scope_node,
            &principal,
            round,
            resume_target.is_some(),
        );
        if req.pool.binding == PoolBinding::GoalShepherd {
            let existing_default_pm = req
                .scope_node
                .and_then(crate::task_shepherd::task_origin_thread_id)
                .and_then(|tid| {
                    crate::task_shepherd::resolve_active_pm_for_node_sync(&self.store, &tid, true)
                        .ok()
                        .flatten()
                })
                .map(|s| s.pm_id);
            prompt.push('\n');
            prompt.push_str(&crate::task_shepherd::format_pm_scope_gate_briefing(
                req.scope_id,
                &principal,
                existing_default_pm.as_deref(),
            ));
        }
        if let Some((_, ref ckpt)) = resume_ckpt {
            prompt = format!(
                "Round {round} continuation on {} `{}` (prior `{}` run was cleanly interrupted; prior session context resumed).\nContinue from your prior session without repeating completed reads or work.\n\n{}\n\n{prompt}",
                if req.scope_kind == PoolScope::Goal { "task" } else { req.scope_kind.as_str() },
                req.scope_id,
                req.pool.role,
                format_rehydration_brief(ckpt),
            );
        }
        let mut spec_res = build_pool_child_spec(PoolSpawnRequest {
            pool: req.pool,
            scope_kind: req.scope_kind,
            scope_id: req.scope_id,
            principal: &principal,
            seat: req.seat,
            round,
            attempt,
            trace_id: &trace_id,
            session_id: &session_id,
            resume_target: resume_target.as_deref(),
            model: req.model.as_deref(),
            prompt,
            cwd,
            workspace,
            reused_workspace_id: reused_ws.then_some(eff_ws_id.as_deref()).flatten(),
            pending_cl: pending_cl.as_deref(),
            file_scopes: &[],
            channel: req.scope_node.and_then(extract_task_channel),
            extra_tags: &forwarded_tags,
        });
        if req.pool.binding == PoolBinding::GoalShepherd {
            if let Ok(ref mut spec) = spec_res {
                if let Some(origin_tid) =
                    req.scope_node.and_then(crate::task_shepherd::task_origin_thread_id)
                {
                    spec.meta[crate::task_shepherd::META_ORIGIN_THREAD_ID] = json!(origin_tid);
                    spec.meta[crate::activity::META_ACTIVE_THREAD] = json!(origin_tid);
                }
                if self.actor_last_turn_error(&principal).is_some() {
                    let _ = crate::actors::actor_patch_meta(
                        &self.store,
                        &Caller::new(&principal),
                        &principal,
                        [("last_turn_error".into(), None)],
                        None,
                    );
                }
            }
        }

        // Retract a stale `approves` edge before spawning a same-principal `TaskReview` resume so
        // a fast child's new verdict can never be deleted after spawn and a prior-round approval
        // cannot satisfy the new round.
        if spec_res.is_ok()
            && req.pool.binding == PoolBinding::TaskReview
            && prior_slot
                .as_ref()
                .is_some_and(|s| norm_actor_id(&s.principal) == norm_actor_id(&principal))
        {
            self.retract_actor_verdict_edges(
                req.scope_id,
                &norm_actor_id(&principal),
                &[EDGE_APPROVES],
            );
        }
        let (next_orphan_key, next_orphan_count) = match req.orphan_rewake_key {
            Some(key) => {
                let prev = prior_slot
                    .as_ref()
                    .filter(|s| s.orphan_rewake_key.as_deref() == Some(key))
                    .map_or(0, |s| s.orphan_rewakes);
                (Some(key.to_string()), prev.saturating_add(1))
            }
            None if resume_ckpt.is_some() => prior_slot
                .as_ref()
                .map_or((None, 0), |s| (s.orphan_rewake_key.clone(), s.orphan_rewakes)),
            None => (None, 0),
        };

        let pre_spawn_seq = self.store.head_seq().unwrap_or(0);
        let (spawn_res, newly_collided) = match spec_res {
            Ok(spec) => {
                self.spawn_with_workspace_disambiguation(
                    req.scope_id,
                    attempt,
                    spec,
                    &known_collided,
                )
                .await
            }
            Err(err) => (Err(err), Vec::new()),
        };

        match spawn_res {
            Ok(reply) => {
                if let Some((ref ckpt_path, ref ckpt)) = resume_ckpt {
                    remove_checkpoint_if_trace(ckpt_path, &ckpt.trace_id);
                }
                let spawned_pid = reply.get("pid").and_then(Value::as_u64).map(|p| p as u32);
                if req.pool.binding == PoolBinding::TaskReview {
                    self.set_review_by_edge(
                        req.caller,
                        req.scope_id,
                        prior_slot.as_ref().map(|s| s.principal.as_str()),
                        &principal,
                    );
                }
                let receipt = RoleRunReceipt {
                    role: req.pool.role.clone(),
                    scope_kind: req.scope_kind,
                    scope_id: req.scope_id.to_string(),
                    scope_title: req
                        .scope_node
                        .and_then(|n| opt_trimmed_str(n.body.get("title").and_then(Value::as_str)))
                        .map(str::to_string),
                    thread_id: req
                        .scope_node
                        .and_then(|n| {
                            opt_trimmed_str(
                                n.body
                                    .get("thread_id")
                                    .or_else(|| n.body.get("origin_thread_id"))
                                    .and_then(Value::as_str),
                            )
                        })
                        .map(str::to_string),
                    seat: req.seat,
                    principal: principal.clone(),
                    round,
                    attempt,
                    resumed: resume_target.is_some(),
                    resumed_from: resume_target.clone(),
                    session_id: Some(session_id.clone()),
                    tape_path: resume_target
                        .as_ref()
                        .filter(|_| {
                            !req.pool.is_custom_cmd()
                                && is_local_tape_scheme(&req.pool.target_scheme)
                        })
                        .cloned()
                        .or_else(|| {
                            resume_target
                                .is_some()
                                .then(|| prior_slot.as_ref().and_then(|s| s.tape_path.clone()))
                                .flatten()
                        }),
                    trace_id: trace_id.clone(),
                    model: req.model.clone(),
                    started_at_ms: req.now_ms,
                    finished_at_ms: None,
                    outcome: RunOutcome::Running,
                    summary: None,
                };
                let new_slot = RoleSlotState {
                    role: req.pool.role.clone(),
                    seat: req.seat,
                    binding: req.pool.binding,
                    lifecycle: req.pool.lifecycle,
                    principal: principal.clone(),
                    attempt,
                    round,
                    active: true,
                    resumable: false,
                    pending_resume: false,
                    retired: false,
                    parked: false,
                    consecutive_failures: prior_slot
                        .as_ref()
                        .filter(|s| {
                            req.pool.binding != PoolBinding::GoalShepherd
                                || norm_actor_id(&s.principal) == norm_actor_id(&principal)
                        })
                        .map_or(0, |s| s.consecutive_failures),
                    consecutive_checkpoint_resumes: if resume_ckpt.is_some() {
                        prior_slot.as_ref().map_or(0, |s| s.consecutive_checkpoint_resumes)
                    } else {
                        0
                    },
                    scheme: Some(req.pool.target_scheme.clone()),
                    pid: spawned_pid,
                    session_id: Some(session_id.clone()),
                    tape_path: receipt.tape_path.clone(),
                    trace_id: Some(trace_id.clone()),
                    model: req.model.clone(),
                    dispatched_at_ms: Some(req.now_ms),
                    dispatch_seq: pre_spawn_seq,
                    last_trigger_seq: req
                        .trigger_seq
                        .max(prior_slot.as_ref().map_or(0, |s| s.last_trigger_seq)),
                    last_status_seen: req
                        .scope_node
                        .and_then(|n| status_of(&n.tags, &n.body)),
                    last_outcome: Some(RunOutcome::Running),
                    last_error: None,
                    next_retry_at_ms: None,
                    completed_at_ms: None,
                    orphan_rewake_key: next_orphan_key,
                    orphan_rewakes: next_orphan_count,
                    awaiting_tool_access: false,
                };
                {
                    let _lg = lock_or_recover(&self.ledger_lock);
                    let mut ledger = self.load_ledger()?;
                    let mut snap = Some(ledger.clone());
                    let wake_key = role_wake_key(&req.pool.role, req.scope_kind, req.scope_id);
                    if ledger
                        .pending_role_wakes
                        .get(&wake_key)
                        .is_some_and(|&seq| seq <= new_slot.last_trigger_seq)
                    {
                        ledger.pending_role_wakes.remove(&wake_key);
                    }
                    let dispatched_slot = new_slot.clone();
                    match req.scope_kind {
                        PoolScope::Task => {
                            let rec = ledger.tasks.entry(req.scope_id.to_string()).or_default();
                            rec.collided_workspace_ids.extend(newly_collided);
                            rec.role_slots.insert(slot_key, new_slot);
                            push_bounded_receipt(&mut rec.runs, receipt.clone());
                        }
                        PoolScope::Thread => {
                            let rec =
                                ledger.thread_scopes.entry(req.scope_id.to_string()).or_default();
                            rec.role_slots.insert(slot_key, new_slot);
                            push_bounded_receipt(&mut rec.runs, receipt.clone());
                        }
                        PoolScope::Goal => {
                            let rec =
                                ledger.goal_scopes.entry(req.scope_id.to_string()).or_default();
                            rec.receipt_emitted = false;
                            rec.role_slots.insert(slot_key, new_slot);
                            push_bounded_receipt(&mut rec.runs, receipt.clone());
                        }
                    }
                    ledger.latest_runs.insert(req.pool.role.clone(), receipt);
                    self.save_ledger_if_dirty(&ledger, &mut snap)?;
                    let _ = emit_role_slot_dispatched(
                        &self.store,
                        req.caller,
                        &dispatched_slot,
                        req.scope_kind,
                        req.scope_id,
                        resume_target.is_some(),
                        req.model.as_deref(),
                    );
                }
                if matches!(req.pool.binding, PoolBinding::Role | PoolBinding::GoalShepherd)
                    && crate::actors::actor_get(&self.store, &principal)
                        .ok()
                        .flatten()
                        .is_some()
                {
                    let _ = crate::actors::set_working_on(
                        &self.store,
                        &Caller::new(&principal),
                        Some(req.scope_id),
                    );
                }
                report.role_dispatched.push(RoleDispatchEntry {
                    role: req.pool.role.clone(),
                    binding: req.pool.binding,
                    scope_kind: req.scope_kind,
                    scope_id: req.scope_id.to_string(),
                    seat: req.seat,
                    principal,
                    round,
                    attempt,
                    resumed: resume_target.is_some(),
                    trace_id,
                    model: req.model,
                });
                Ok(true)
            }
            Err(spawn_err) => {
                if let Some(deferral) = classify_transient_veto(&spawn_err) {
                    match deferral {
                        DispatchDeferral::PoolCap => {
                            report.role_deferred_cap.push(format!("{}:{}", req.pool.role, req.scope_id));
                        }
                        DispatchDeferral::Cooldown => {
                            report.deferred_cooldown.push(req.scope_id.to_string());
                        }
                        DispatchDeferral::Resource => {
                            report.deferred_resource.push(req.scope_id.to_string());
                        }
                    }
                    return Ok(false);
                }
                let _lg = lock_or_recover(&self.ledger_lock);
                let mut ledger = self.load_ledger()?;
                let mut snap = Some(ledger.clone());
                let reason = format!("role '{}' spawn failed: {spawn_err}", req.pool.role);
                let mut slot = prior_slot
                    .filter(|s| {
                        req.pool.binding != PoolBinding::GoalShepherd
                            || norm_actor_id(&s.principal) == norm_actor_id(&principal)
                    })
                    .unwrap_or_else(|| RoleSlotState {
                    role: req.pool.role.clone(),
                    seat: req.seat,
                    binding: req.pool.binding,
                    lifecycle: req.pool.lifecycle,
                    principal: principal.clone(),
                    attempt,
                    round,
                    ..Default::default()
                });
                // Preserve the last actually-spawned `slot.principal` on a failed rotation so a
                // subsequent retry still retracts its `review_by` and verdict edges.
                slot.attempt = attempt;
                slot.round = round;
                slot.trace_id = Some(trace_id);
                let backoff_ms = if req.orphan_rewake_key.is_some() {
                    slot.orphan_rewake_key = next_orphan_key;
                    slot.orphan_rewakes = next_orphan_count;
                    req.cfg.canary_retry_backoff_ms.max(DEFAULT_ORPHAN_REVIEW_GRACE_MS)
                } else {
                    req.cfg.canary_retry_backoff_ms
                };
                let fail_ctx = SlotFailureCtx {
                    caller: req.caller,
                    escalation_target: &req.cfg.escalation_target,
                    scope_kind: req.scope_kind,
                    scope_id: req.scope_id,
                    max_failures: req.pool.max_consecutive_failures,
                    reason: &reason,
                    backoff_ms: Some(backoff_ms),
                    now_ms: req.now_ms,
                };
                match req.scope_kind {
                    PoolScope::Task => {
                        let rec = ledger.tasks.entry(req.scope_id.to_string()).or_default();
                        if let Some(n) = req.scope_node {
                            rec.observe_circuit_reset(&n.body);
                        }
                        rec.collided_workspace_ids.extend(newly_collided);
                        self.record_role_slot_failure(
                            fail_ctx,
                            &mut slot,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            report,
                        );
                        rec.role_slots.insert(slot_key, slot);
                    }
                    PoolScope::Thread => {
                        let rec = ledger.thread_scopes.entry(req.scope_id.to_string()).or_default();
                        self.record_role_slot_failure(
                            fail_ctx,
                            &mut slot,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            report,
                        );
                        rec.role_slots.insert(slot_key, slot);
                    }
                    PoolScope::Goal => {
                        let rec = ledger.goal_scopes.entry(req.scope_id.to_string()).or_default();
                        self.record_role_slot_failure(
                            fail_ctx,
                            &mut slot,
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            report,
                        );
                        rec.role_slots.insert(slot_key, slot);
                    }
                }
                self.save_ledger_if_dirty(&ledger, &mut snap)?;
                Ok(false)
            }
        }
    }

    async fn dispatch_non_claim_pools(
        &self,
        ctx: NonClaimDispatchCtx<'_>,
        report: &mut DispatchSweepReport,
        dag_session: &mut DagSweepSession,
    ) -> Result<(), String> {
        let NonClaimDispatchCtx {
            caller,
            cfg,
            pools,
            nodes,
            edges,
            supervisor_restarted,
            now_ms,
        } = ctx;
        if self.cfg.enabled && !cfg.enabled {
            return Ok(());
        }
        let pool_ctrl = load_role_pool_control_state(&self.store)?;
        let non_claim: Vec<&ResolvedRolePool> = pools
            .values()
            .filter(|p| {
                p.lifecycle.is_ephemeral()
                    && p.binding != PoolBinding::TaskClaim
                    && !pool_ctrl.blocks_pool(p)
            })
            .collect();
        if non_claim.is_empty() {
            return Ok(());
        }
        let ledger = {
            let _lg = lock_or_recover(&self.ledger_lock);
            self.load_ledger()?
        };
        if ledger.is_externally_paused() {
            return Ok(());
        }
        let mut running: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| c.principal)
            .collect();
        self.augment_live_slot_pids(&ledger, &mut running);
        let cooled_models = active_model_cooldowns(nodes, now_ms);
        let quota_scale = QuotaScaleState::from_nodes_filtered(
            nodes,
            !cfg.quota_scale_disabled,
            &cfg.disabled_quota_overlays,
        );
        let spawn_state_dir = self.spawn.config().state_dir;
        let node_map: HashMap<&str, &Node> =
            nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
        let container_ids = container_task_ids(edges, &node_map);
        let mut tasks: Vec<&Node> =
            nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)).collect();
        let scale_active = quota_scale.as_ref().is_some_and(|scale| {
            non_claim.iter().any(|pool| {
                let model = pool.effective_model(cfg);
                pool_effective_quota_cap(Some(scale), pool, model.as_deref(), None).is_scaled()
                    || tasks.iter().any(|task| {
                        let tm = pool.resolve_model_for_node(task, cfg);
                        pool_effective_quota_cap(Some(scale), pool, tm.as_deref(), Some(task))
                            .is_scaled()
                    })
            })
        });
        tasks.sort_by(|a, b| {
            let adm_a = if scale_active {
                classify_admission_class(&a.tags, &a.body)
            } else {
                QuotaAdmissionClass::Background
            };
            let adm_b = if scale_active {
                classify_admission_class(&b.tags, &b.body)
            } else {
                QuotaAdmissionClass::Background
            };
            (adm_a, task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
                adm_b,
                task_priority(&b.body),
                task_created_ms(b),
                b.id.as_str(),
            ))
        });
        let empty_forbidden = BTreeSet::new();

        for pool in non_claim {
            if let Some(ref scale) = quota_scale {
                record_pool_quota_scale_cap(&mut report.quota_scale_caps, scale, pool, cfg);
            }
            let mut active_count = ledger
                .tasks
                .values()
                .flat_map(|r| r.role_slots.values())
                .chain(ledger.thread_scopes.values().flat_map(|r| r.role_slots.values()))
                .chain(ledger.goal_scopes.values().flat_map(|r| r.role_slots.values()))
                .filter(|s| s.role == pool.role && running.contains(&s.principal))
                .count();

            match pool.binding {
                PoolBinding::TaskClaim => {}
                PoolBinding::TaskReview => {
                    for task in &tasks {
                        let st = status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
                        if !task_is_dispatch_eligible(task, cfg, &container_ids, &st)
                            || task_is_parked(task, &ledger)
                            || task.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
                            || task.body.get(BODY_FAST_TRACK_APPROVAL).is_some_and(|v| !v.is_null())
                        {
                            continue;
                        }
                        if st != "in_review" {
                            continue;
                        }
                        let explicit_req = task
                            .body
                            .get("required_approvals")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize);
                        if explicit_req == Some(0) {
                            continue;
                        }
                        let desired = explicit_req.unwrap_or(cfg.default_required_approvals).max(1);
                        let rec = ledger.tasks.get(&task.id);
                        let review_ctx = self.collect_task_review_context(task, rec)?;
                        let needed_seats = desired.saturating_sub(review_ctx.pinned_standing) as u32;
                        if needed_seats == 0 {
                            continue;
                        }
                        let has_live_review_process = rec.is_some_and(|r| {
                            r.role_slots.values().any(|s| {
                                s.binding == PoolBinding::TaskReview
                                    && (s.active || running.contains(&s.principal))
                            })
                        });
                        let updated_ms = task_updated_ms(task);
                        let rev_key = orphan_review_rev_key(task, updated_ms);
                        for seat in 1..=needed_seats {
                            let slot =
                                rec.and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, seat)));
                            let orphan_rewake = match decide_review_seat_dispatch(&ReviewSeatCheck {
                                slot,
                                running: &running,
                                review_ctx: &review_ctx,
                                desired_approvals: desired,
                                has_live_review_process,
                                task_updated_ms: updated_ms,
                                rev_key: &rev_key,
                                now_ms,
                            }) {
                                ReviewSeatDecision::Skip => continue,
                                ReviewSeatDecision::EscalateOrphanCap { attempts } => {
                                    self.escalate_orphan_review_slot(
                                        OrphanEscalationCtx {
                                            caller,
                                            escalation_target: &cfg.escalation_target,
                                            role: &pool.role,
                                            task_id: &task.id,
                                            seat,
                                            rev_key: &rev_key,
                                            attempts,
                                        },
                                        report,
                                    )?;
                                    continue;
                                }
                                ReviewSeatDecision::Dispatch { orphan_rewake } => orphan_rewake,
                            };
                            let model = pool.resolve_model_for_node(task, cfg);
                            if !pool.is_custom_cmd()
                                && model
                                    .as_deref()
                                    .is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase()))
                            {
                                report.deferred_cooldown.push(task.id.clone());
                                continue;
                            }
                            let eff_cap = pool_effective_quota_cap(
                                quota_scale.as_ref(),
                                pool,
                                model.as_deref(),
                                Some(task),
                            );
                            if active_count >= eff_cap.effective_cap {
                                if eff_cap.is_scaled() {
                                    report
                                        .quota_scale_caps
                                        .entry(pool.role.clone())
                                        .or_insert(eff_cap);
                                }
                                report.role_deferred_cap.push(format!("{}:{}", pool.role, task.id));
                                continue;
                            }
                            if self
                                .dispatch_pool_slot(
                                    RoleSlotDispatchReq {
                                        caller,
                                        cfg,
                                        pool,
                                        scope_kind: PoolScope::Task,
                                        scope_id: &task.id,
                                        scope_node: Some(task),
                                        seat,
                                        total_seats: needed_seats,
                                        trigger_seq: 0,
                                        model,
                                        forbidden_actors: &review_ctx.forbidden,
                                        spawn_state_dir: spawn_state_dir.as_deref(),
                                        orphan_rewake_key: orphan_rewake
                                            .then_some(rev_key.as_str()),
                                        now_ms,
                                    },
                                    report,
                                )
                                .await?
                            {
                                active_count += 1;
                                if orphan_rewake
                                    || supervisor_restarted
                                    || slot.is_some_and(|s| {
                                        s.pending_resume
                                            || s.last_outcome == Some(RunOutcome::Interrupted)
                                    })
                                {
                                    dag_session.record_recovered_ir(&task.id);
                                }
                            } else if !report.deferred_resource.is_empty() {
                                return Ok(());
                            }
                        }
                    }
                }
                PoolBinding::GoalShepherd => {
                    let exclude_tags: Vec<String> = vec![
                        "status:shipped".into(),
                        "status:archived".into(),
                        "status:done".into(),
                        "status:closed".into(),
                        "status:cancelled".into(),
                        "status:canceled".into(),
                    ];
                    let mut seen_ids = BTreeSet::new();
                    let mut goals = Vec::new();
                    for tag in [crate::edges::TAG_TASK, crate::edges::TAG_GOAL] {
                        let nodes = self.store.node_query(NodeQuery {
                            tags: vec![tag.into()],
                            exclude_tags: exclude_tags.clone(),
                            limit: None,
                            ..Default::default()
                        })?;
                        for g in nodes {
                            if !crate::task_shepherd::is_shepherd_terminal_node(&g)
                                && seen_ids.insert(g.id.clone())
                            {
                                goals.push(g);
                            }
                        }
                    }
                    goals.sort_by(|a, b| {
                        (task_created_ms(a), a.id.as_str())
                            .cmp(&(task_created_ms(b), b.id.as_str()))
                    });
                    let self_bare = strip_agent_prefix(&caller.principal);
                    for goal in &goals {
                        if has_tag(&goal.tags, TAG_MANUAL) || has_tag(&goal.tags, TAG_PARKED) {
                            continue;
                        }
                        let Some(pm_id) = crate::task_shepherd::task_declared_pm_owner(goal) else {
                            continue;
                        };
                        if !crate::task_shepherd::is_multi_child_parent_sync(&self.store, goal)? {
                            continue;
                        }
                        let pm_bare = strip_agent_prefix(&pm_id).to_string();
                        if running.contains(&pm_bare) {
                            continue;
                        }
                        let slot = ledger
                            .goal_scopes
                            .get(&goal.id)
                            .and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, 1)));
                        let same_owner_slot =
                            slot.filter(|s| norm_actor_id(&s.principal) == pm_id);
                        if let Some(existing) =
                            self.store.node_get(&pm_id)?.filter(|n| !n.deleted)
                        {
                            if crate::task_shepherd::is_non_pm_existing_actor(&existing) {
                                continue;
                            }
                            let actor = Actor::from_node(&existing, None);
                            if is_paged_out_actor(&actor) {
                                continue;
                            }
                            if same_owner_slot.is_none() {
                                if actor
                                    .meta
                                    .get(META_MANUALLY_STOPPED)
                                    .and_then(Value::as_bool)
                                    == Some(true)
                                {
                                    continue;
                                }
                                if !actor.offline
                                    && !crate::actors::is_retired_actor(&actor)
                                    && actor
                                        .parent_actor_id()
                                        .as_deref()
                                        .map(strip_agent_prefix)
                                        != Some(self_bare)
                                {
                                    continue;
                                }
                            }
                        }
                        if let Some(s) = slot {
                            if s.active || running.contains(&s.principal) {
                                continue;
                            }
                        }
                        if let Some(s) = same_owner_slot {
                            if s.parked || s.next_retry_at_ms.is_some_and(|t| now_ms < t) {
                                continue;
                            }
                        }
                        let model = pool.resolve_model_for_node(goal, cfg);
                        if !pool.is_custom_cmd()
                            && model
                                .as_deref()
                                .is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase()))
                        {
                            report.deferred_cooldown.push(goal.id.clone());
                            continue;
                        }
                        if active_count >= pool.max_concurrent {
                            report.role_deferred_cap.push(format!("{}:{}", pool.role, goal.id));
                            continue;
                        }
                        if self
                            .dispatch_pool_slot(
                                RoleSlotDispatchReq {
                                    caller,
                                    cfg,
                                    pool,
                                    scope_kind: PoolScope::Goal,
                                    scope_id: &goal.id,
                                    scope_node: Some(goal),
                                    seat: 1,
                                    total_seats: 1,
                                    trigger_seq: 0,
                                    model,
                                    forbidden_actors: &empty_forbidden,
                                    spawn_state_dir: spawn_state_dir.as_deref(),
                                    orphan_rewake_key: None,
                                    now_ms,
                                },
                                report,
                            )
                            .await?
                        {
                            active_count += 1;
                            running.insert(pm_bare);
                        } else if !report.deferred_resource.is_empty() {
                            return Ok(());
                        }
                    }
                }
                PoolBinding::Role if pool.scope == PoolScope::Task => {
                    for task in &tasks {
                        let st = status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
                        if !task_is_dispatch_eligible(task, cfg, &container_ids, &st)
                            || task_is_parked(task, &ledger)
                        {
                            continue;
                        }
                        if is_scope_terminal_status(&st) {
                            continue;
                        }
                        if pool.on_status.as_deref().is_some_and(|want| want != st) {
                            continue;
                        }
                        let wake_seq = ledger
                            .pending_role_wakes
                            .get(&role_wake_key(&pool.role, PoolScope::Task, &task.id))
                            .copied()
                            .unwrap_or(0);
                        let slot = ledger
                            .tasks
                            .get(&task.id)
                            .and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, 1)));
                        let targeted = node_declared_roles(task).contains(&pool.role)
                            || wake_seq > 0
                            || slot.is_some_and(|s| s.pending_resume && !s.retired && !s.parked);
                        if !targeted {
                            continue;
                        }
                        if let Some(s) = slot {
                            if s.active
                                || running.contains(&s.principal)
                                || s.parked
                                || s.next_retry_at_ms.is_some_and(|t| now_ms < t)
                            {
                                continue;
                            }
                            let should_run = s.pending_resume
                                || wake_seq > s.last_trigger_seq
                                || s.last_outcome == Some(RunOutcome::Failed);
                            if !should_run {
                                continue;
                            }
                        }
                        let model = pool.resolve_model_for_node(task, cfg);
                        if !pool.is_custom_cmd()
                            && model
                                .as_deref()
                                .is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase()))
                        {
                            report.deferred_cooldown.push(task.id.clone());
                            continue;
                        }
                        let eff_cap = pool_effective_quota_cap(
                            quota_scale.as_ref(),
                            pool,
                            model.as_deref(),
                            Some(task),
                        );
                        if active_count >= eff_cap.effective_cap {
                            if eff_cap.is_scaled() {
                                report.quota_scale_caps.entry(pool.role.clone()).or_insert(eff_cap);
                            }
                            report.role_deferred_cap.push(format!("{}:{}", pool.role, task.id));
                            continue;
                        }
                        if self
                            .dispatch_pool_slot(
                                RoleSlotDispatchReq {
                                    caller,
                                    cfg,
                                    pool,
                                    scope_kind: PoolScope::Task,
                                    scope_id: &task.id,
                                    scope_node: Some(task),
                                    seat: 1,
                                    total_seats: 1,
                                    trigger_seq: wake_seq,
                                    model,
                                    forbidden_actors: &empty_forbidden,
                                    spawn_state_dir: spawn_state_dir.as_deref(),
                                    orphan_rewake_key: None,
                                    now_ms,
                                },
                                report,
                            )
                            .await?
                        {
                            active_count += 1;
                        } else if !report.deferred_resource.is_empty() {
                            return Ok(());
                        }
                    }
                }
                PoolBinding::Role => {
                    let mut scope_wakes: BTreeMap<String, u64> = BTreeMap::new();
                    for (k, &seq) in &ledger.pending_role_wakes {
                        if let Some((r, PoolScope::Thread, sid)) = parse_role_wake_key(k) {
                            if r == pool.role {
                                scope_wakes.insert(sid.to_string(), seq);
                            }
                        }
                    }
                    for tag_prefix in ["role", "pool"] {
                        let tagged = self.store.node_query(NodeQuery {
                            tags: vec![format!("{tag_prefix}:{}", pool.role)],
                            limit: None,
                            ..Default::default()
                        })?;
                        for n in tagged {
                            if !n.deleted
                                && !n.has_tag(crate::actors::TAG_ACTOR)
                                && !n.has_tag(TAG_STATE)
                                && !n.has_tag(TAG_LOCK)
                                && !n.id.starts_with("state:")
                                && !has_tag(&n.tags, TAG_TASK)
                            {
                                scope_wakes.entry(n.id).or_insert(0);
                            }
                        }
                    }
                    for (sid, rec) in &ledger.thread_scopes {
                        if let Some(s) = rec.role_slots.get(&role_slot_key(&pool.role, 1)) {
                            if !s.active
                                && !s.parked
                                && (s.pending_resume
                                    || s.last_outcome == Some(RunOutcome::Failed))
                            {
                                scope_wakes.entry(sid.clone()).or_insert(0);
                            }
                        }
                    }
                    let mut ordered_scopes = Vec::with_capacity(scope_wakes.len());
                    for (scope_id, wake_seq) in scope_wakes {
                        let node = self.store.node_get(&scope_id)?;
                        let adm = if scale_active {
                            if is_interactive_role_name(&pool.role) {
                                QuotaAdmissionClass::Interactive
                            } else {
                                node.as_ref().map_or(
                                    QuotaAdmissionClass::Background,
                                    classify_scope_node_admission,
                                )
                            }
                        } else {
                            QuotaAdmissionClass::Background
                        };
                        ordered_scopes.push((adm, scope_id, wake_seq, node));
                    }
                    ordered_scopes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    for (_, scope_id, wake_seq, node) in ordered_scopes {
                        if node.as_ref().is_some_and(|n| {
                            n.deleted
                                || status_of(&n.tags, &n.body)
                                    .as_deref()
                                    .is_some_and(is_scope_terminal_status)
                        }) {
                            continue;
                        }
                        let slot = ledger
                            .thread_scopes
                            .get(&scope_id)
                            .and_then(|r| r.role_slots.get(&role_slot_key(&pool.role, 1)));
                        if let Some(s) = slot {
                            if s.active
                                || running.contains(&s.principal)
                                || s.parked
                                || s.next_retry_at_ms.is_some_and(|t| now_ms < t)
                            {
                                continue;
                            }
                            let should_run = s.pending_resume
                                || wake_seq > s.last_trigger_seq
                                || s.last_outcome == Some(RunOutcome::Failed);
                            if !should_run {
                                continue;
                            }
                        }
                        let model = match node.as_ref() {
                            Some(n) => pool.resolve_model_for_node(n, cfg),
                            None => pool.effective_model(cfg),
                        };
                        if !pool.is_custom_cmd()
                            && model
                                .as_deref()
                                .is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase()))
                        {
                            report.deferred_cooldown.push(scope_id.clone());
                            continue;
                        }
                        let eff_cap = pool_effective_quota_cap(
                            quota_scale.as_ref(),
                            pool,
                            model.as_deref(),
                            node.as_ref(),
                        );
                        if active_count >= eff_cap.effective_cap {
                            if eff_cap.is_scaled() {
                                report.quota_scale_caps.entry(pool.role.clone()).or_insert(eff_cap);
                            }
                            report.role_deferred_cap.push(format!("{}:{scope_id}", pool.role));
                            continue;
                        }
                        if self
                            .dispatch_pool_slot(
                                RoleSlotDispatchReq {
                                    caller,
                                    cfg,
                                    pool,
                                    scope_kind: PoolScope::Thread,
                                    scope_id: &scope_id,
                                    scope_node: node.as_ref(),
                                    seat: 1,
                                    total_seats: 1,
                                    trigger_seq: wake_seq,
                                    model,
                                    forbidden_actors: &empty_forbidden,
                                    spawn_state_dir: spawn_state_dir.as_deref(),
                                    orphan_rewake_key: None,
                                    now_ms,
                                },
                                report,
                            )
                            .await?
                        {
                            active_count += 1;
                        } else if !report.deferred_resource.is_empty() {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Reaps exited ephemeral task workers owned by this supervisor whose bound task(s) are
    /// terminal (`done`/`cancelled`/`closed`/`archived`), `blocked`, requeued to `todo`,
    /// superseded by a newer `dispatched_worker`, or deleted — plus already-offline unbound
    /// ephemeral workers with zero open work. Never touches standing (`keep_alive`/`user_created`/
    /// `lead`/`reviewer`/`chat`), paged-out, lock-holding, or currently running workers, and
    /// preserves all task history, conversation threads, and trace/telemetry event attribution.
    async fn reap_stale_ephemeral_workers(
        &self,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let caller = self.caller();
        let self_principal = caller.principal.clone();
        let self_bare = strip_agent_prefix(&self_principal).to_string();
        let mut running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| strip_agent_prefix(&c.principal).to_string())
            .collect();
        let ledger = self.load_ledger().unwrap_or_default();
        self.augment_live_slot_pids(&ledger, &mut running_workers);
        let agents = agent_list(&self.store, None, None)?;
        let nodes = self.store.node_query(NodeQuery::default())?;
        let mut nodes_by_id: HashMap<&str, &Node> = HashMap::new();
        let mut open_counts: HashMap<String, usize> = HashMap::new();
        let mut open_task_ids: HashMap<String, Vec<String>> = HashMap::new();
        for n in &nodes {
            if n.deleted {
                continue;
            }
            nodes_by_id.insert(n.id.as_str(), n);
            if !is_infra_node(n) && !is_terminal_node(n) {
                let owner = strip_agent_prefix(&n.owner).to_string();
                if !owner.is_empty() {
                    *open_counts.entry(owner.clone()).or_insert(0) += 1;
                    if n.has_tag(TAG_TASK) {
                        open_task_ids.entry(owner).or_default().push(n.id.clone());
                    }
                }
            }
        }
        let locks = collect_active_locks(&self.store, &nodes, now_ms)?;
        let live_parents = live_store_parents(&agents);
        // Preserve current `role_slots` actor nodes (already marked `EphemeralRetired` with
        // `offline` + `retired` tags when exited) while their scope is still open or `approved`
        // so `review_by` edges and R1->R2 resumable slots survive until `done`/`cancelled`/`blocked`.
        let mut retained_slot_principals: HashSet<String> = HashSet::new();
        for (tid, rec) in &ledger.tasks {
            let st = nodes_by_id
                .get(tid.as_str())
                .and_then(|n| status_of(&n.tags, &n.body));
            let Some(st) = st.as_deref() else {
                continue;
            };
            if !matches!(st, "todo" | "in_progress" | "in_review" | "approved") {
                continue;
            }
            for slot in rec.role_slots.values() {
                if slot.binding != PoolBinding::TaskClaim
                    || st == "approved"
                    || slot.resumable
                    || slot.awaiting_tool_access
                {
                    retained_slot_principals.insert(strip_agent_prefix(&slot.principal).to_string());
                }
            }
        }
        for (sid, rec) in &ledger.thread_scopes {
            let open = nodes_by_id.get(sid.as_str()).is_some_and(|n| {
                !status_of(&n.tags, &n.body)
                    .as_deref()
                    .is_some_and(is_scope_terminal_status)
            });
            if open {
                for slot in rec.role_slots.values() {
                    retained_slot_principals.insert(strip_agent_prefix(&slot.principal).to_string());
                }
            }
        }
        for (gid, rec) in &ledger.goal_scopes {
            let open = nodes_by_id
                .get(gid.as_str())
                .is_some_and(|n| !crate::task_shepherd::is_shepherd_terminal_node(n));
            if open {
                for slot in rec.role_slots.values() {
                    if !slot.retired {
                        retained_slot_principals
                            .insert(strip_agent_prefix(&slot.principal).to_string());
                    }
                }
            }
        }

        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        for actor in &agents {
            let bare = actor.short_id();
            if bare.is_empty()
                || bare == self_bare
                || running_workers.contains(bare)
                || retained_slot_principals.contains(bare)
                || !is_owned_by_supervisor(actor, &self.spawn, &self_principal)
                || !is_ephemeral_agent(actor)
                || is_paged_out_actor(actor)
                || live_parents.contains(bare)
            {
                continue;
            }
            let bound_tasks = ephemeral_for_tasks(actor);
            if locks.blocks(bare, &bound_tasks) {
                continue;
            }
            let eligible = if !bound_tasks.is_empty() {
                let all_retirable = bound_tasks.iter().all(|tid| {
                    is_bound_task_retirable(
                        nodes_by_id.get(tid.as_str()).copied(),
                        bare,
                        actor.offline,
                        false,
                    )
                });
                let quiescent =
                    actor.offline || (!actor.is_turn_active() && actor.working_on.is_none());
                let has_other_open_task = open_task_ids.get(bare).is_some_and(|ids| {
                    ids.iter().any(|id| !bound_tasks.iter().any(|tid| tid == id))
                });
                all_retirable && quiescent && !has_other_open_task
            } else {
                actor.offline && open_counts.get(bare).copied().unwrap_or(0) == 0
            };
            if eligible {
                candidates.push((bare.to_string(), bound_tasks));
            }
        }

        for (bare, bound_tasks) in candidates {
            if self.spawn.saved_spec(&bare).is_some() {
                let _ = self
                    .spawn
                    .tool_stop(AgentStopArgs {
                        principal: bare.clone(),
                        delete: Some(true),
                        reason: Some("ephemeral_task_reaped".into()),
                    })
                    .await;
            }
            remove_checkpoint_for_principal(self.spawn.config().state_dir.as_deref(), &bare);
            let pruned = match prune_agent_state_nodes(&self.store, &bare) {
                Ok(ids) => ids,
                Err(err) => {
                    eprintln!("[task_dispatch] failed to prune state for '{bare}': {err}");
                    Vec::new()
                }
            };
            match actor_delete(&self.store, &Caller::new(&bare), &bare) {
                Ok(true) => {
                    let canonical =
                        canonical_actor_id(&bare).unwrap_or_else(|_| format!("agent:{bare}"));
                    let _ = self.store.emit_event(
                        &caller,
                        EVENT_AGENT_RETIRED,
                        &canonical,
                        Some(json!({
                            "principal": bare,
                            "reason": "ephemeral_task_reaped",
                            "task_ids": bound_tasks,
                            "pruned_state_nodes": pruned.len(),
                        })),
                    );
                    report.reaped_workers.push(bare);
                }
                Ok(false) => {}
                Err(err) => {
                    eprintln!("[task_dispatch] failed to reap ephemeral worker '{bare}': {err}");
                }
            }
        }
        Ok(())
    }

    fn is_host_turn_active(&self) -> bool {
        let self_p = self.spawn.config().self_principal;
        let caller_p = self.caller().principal;
        let self_bare = strip_agent_prefix(&self_p);
        let caller_bare = strip_agent_prefix(&caller_p);
        let check = |bare: &str| {
            !bare.is_empty()
                && actor_get(&self.store, bare)
                    .ok()
                    .flatten()
                    .is_some_and(|a| !a.offline && a.is_turn_active())
        };
        check(self_bare) || (caller_bare != self_bare && check(caller_bare))
    }

    async fn is_host_turn_active_async(&self) -> bool {
        let dispatcher = self.clone();
        tokio::task::spawn_blocking(move || dispatcher.is_host_turn_active())
            .await
            .unwrap_or(false)
    }

    fn maybe_spawn_bg_workspace_gc(&self, now_ms: i64) {
        use std::sync::atomic::Ordering;
        if self.shutting_down.load(Ordering::Acquire) || self.bg_gc_in_flight.load(Ordering::Acquire)
        {
            return;
        }
        {
            let last = lock_or_recover(&self.last_gc_at_ms);
            if last.is_some_and(|t| now_ms.saturating_sub(t) < WORKSPACE_GC_SWEEP_INTERVAL_MS) {
                return;
            }
            if self
                .bg_gc_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
        }
        struct BgGcGuard(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for BgGcGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let dispatcher = self.clone();
        let guard = BgGcGuard(Arc::clone(&self.bg_gc_in_flight));
        tokio::spawn(async move {
            let _guard = guard;
            // Defer background workspace GC while the host actor (e.g. `lead`) is mid-turn so
            // housekeeping never shares or stalls its interactive path; leave `last_gc_at_ms`
            // untouched so GC runs promptly once the host goes idle.
            if dispatcher.is_host_turn_active_async().await {
                return;
            }
            *lock_or_recover(&dispatcher.last_gc_at_ms) = Some(now_ms);
            let mut report = DispatchSweepReport::default();
            if let Err(err) = dispatcher
                .gc_stale_workspaces_inner(now_ms, MAX_BG_WORKSPACE_GC_PER_SWEEP, true, &mut report)
                .await
            {
                eprintln!("[task_dispatch] background workspace GC sweep skipped: {err}");
            }
        });
    }

    /// Safely garbage-collects isolated `dev` workspaces belonging to terminal
    /// (`done`/`cancelled`) tasks (with no unsubmitted `pending_cl`) or superseded retry attempts,
    /// always delegating to `workspace_gc(id, force=false)` so dirty/unsubmitted workspaces and
    /// active workers are never deleted.
    async fn gc_stale_workspaces(
        &self,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        self.gc_stale_workspaces_inner(now_ms, MAX_WORKSPACE_GC_PER_SWEEP, false, report).await
    }

    async fn gc_stale_workspaces_inner(
        &self,
        now_ms: i64,
        max_per_sweep: usize,
        pause_when_host_busy: bool,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let Some(ws_ctx) = self.spawn.base_context().filter(|ctx| {
            ctx.funcs.iter().any(|f| f.is_tool() && f.name == TOOL_WORKSPACE_GC)
        }) else {
            return Ok(());
        };
        let mut running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| crate::actors::strip_agent_prefix(&c.principal).to_string())
            .collect();
        let cooldowns = lock_or_recover(&self.gc_cooldown_until).clone();
        let probe_legacy_names = self.cfg.dev_workspace.is_some();
        let spawn_state_dir = self.spawn.config().state_dir;

        let scan_self = self.clone();
        let candidates: Vec<(String, String)> = tokio::task::spawn_blocking(move || {
            let _lg = lock_or_recover(&scan_self.ledger_lock);
            let ledger = scan_self.load_ledger()?;
            scan_self.augment_live_slot_pids(&ledger, &mut running_workers);
            let is_worker_running = |w: &str| {
                running_workers.contains(crate::actors::strip_agent_prefix(w.trim()))
            };
            // Prefer newest-dispatched tasks so freshly landed/closed tasks are GC'd first instead
            // of waiting behind historical backlog entries.
            let mut ordered: Vec<(&String, &TaskDispatchRecord)> = ledger.tasks.iter().collect();
            ordered.sort_by(|(id_a, a), (id_b, b)| {
                b.last_dispatched_ms
                    .unwrap_or(0)
                    .cmp(&a.last_dispatched_ms.unwrap_or(0))
                    .then_with(|| id_a.cmp(id_b))
            });
            let mut out = Vec::new();
            'tasks: for (task_id, rec) in ordered {
                let is_ws_settled = |id: &str| {
                    rec.gc_cleaned_workspaces.contains(id)
                        || rec.gc_dirty_workspaces.contains(id)
                        || rec.collided_workspace_ids.contains(id)
                        || cooldowns.get(id).is_some_and(|&(until, _)| until > now_ms)
                };
                let has_known_settled =
                    !rec.gc_cleaned_workspaces.is_empty() || !rec.gc_dirty_workspaces.is_empty();
                let has_unsettled_ledger_ws = rec
                    .last_workspace_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty() && !is_ws_settled(id))
                    || rec.prior_workspace_ids.iter().any(|id| !id.is_empty() && !is_ws_settled(id))
                    || (probe_legacy_names
                        && (1..=rec.dispatch_attempts)
                            .any(|k| !is_ws_settled(&workspace_name_for_task(task_id, k))));
                let has_live_slot =
                    rec.role_slots.values().any(|s| s.active || s.pending_resume);
                if has_known_settled && !has_unsettled_ledger_ws && !has_live_slot {
                    continue;
                }
                let Some(task) = scan_self.store.node_get(task_id)? else {
                    continue;
                };
                if task.deleted {
                    continue;
                }
                let st = status_of(&task.tags, &task.body);
                let is_terminal = matches!(st.as_deref(), Some("done" | "cancelled" | "canceled"));
                let has_unsubmitted_pending_cl = (task_pending_cl(&task.body).is_some()
                    || rec.pending_cl.is_some())
                    && !task_has_submitted_change(&task.body)
                    && rec.submitted_cl.is_none();
                let body_ws_id =
                    opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str))
                        .map(str::to_string);
                let active_ws_id = rec
                    .last_workspace_id
                    .clone()
                    .or_else(|| body_ws_id.clone())
                    .or_else(|| {
                        (rec.dispatch_attempts > 0)
                            .then(|| workspace_name_for_task(task_id, rec.dispatch_attempts))
                    });
                let task_has_running_worker = rec
                    .last_worker
                    .as_deref()
                    .is_some_and(is_worker_running)
                    || opt_trimmed_str(task.body.get("dispatched_worker").and_then(Value::as_str))
                        .is_some_and(is_worker_running)
                    || rec.role_slots.values().any(|s| is_worker_running(&s.principal));

                let mut ckpt_protected_ws: HashSet<String> = HashSet::new();
                let mut ckpt_protected_cwds: Vec<PathBuf> = Vec::new();
                let mut terminal_ckpt_ws: Vec<String> = Vec::new();
                if is_terminal {
                    for slot in rec.role_slots.values() {
                        if is_worker_running(&slot.principal) {
                            continue;
                        }
                        if let Some((_, ckpt)) = scan_self.load_valid_slot_checkpoint(
                            spawn_state_dir.as_deref(),
                            slot,
                            task_id,
                        ) {
                            if let Some(ws_id) = ckpt.workspace_id {
                                terminal_ckpt_ws.push(ws_id);
                            }
                        }
                        remove_checkpoint_for_principal(
                            spawn_state_dir.as_deref(),
                            &slot.principal,
                        );
                    }
                    if let Some(ref w) = rec.last_worker {
                        if !is_worker_running(w) {
                            remove_checkpoint_for_principal(spawn_state_dir.as_deref(), w);
                        }
                    }
                } else {
                    let user_stopped = is_task_user_stopped(&task);
                    for slot in rec.role_slots.values() {
                        if slot.retired || (slot.parked && !user_stopped) {
                            continue;
                        }
                        let is_resumable_interrupt = slot.resumable
                            && (slot.pending_resume || user_stopped || slot.awaiting_tool_access)
                            && slot.last_outcome == Some(RunOutcome::Interrupted);
                        if is_resumable_interrupt && slot.attempt > 0 {
                            ckpt_protected_ws
                                .insert(workspace_name_for_task(task_id, slot.attempt));
                        }
                        if slot.active || slot.resumable || slot.pending_resume {
                            if let Some((_, ckpt)) = scan_self.load_valid_slot_checkpoint(
                                spawn_state_dir.as_deref(),
                                slot,
                                task_id,
                            ) {
                                if let Some(ws_id) = ckpt.workspace_id {
                                    ckpt_protected_ws.insert(ws_id);
                                }
                                if let Some(cwd) = ckpt.cwd {
                                    ckpt_protected_cwds.push(PathBuf::from(cwd));
                                }
                                if slot.attempt > 0 {
                                    ckpt_protected_ws
                                        .insert(workspace_name_for_task(task_id, slot.attempt));
                                }
                            }
                        }
                    }
                }

                if is_terminal
                    && (task_has_running_worker
                        || has_unsubmitted_pending_cl
                        || task_has_hold_pending(&task.tags, &task.body))
                {
                    continue;
                }

                let mut seen = HashSet::new();
                let mut ws_items: Vec<(String, Option<u32>)> = Vec::new();
                let mut push_ws = |id: String, attempt: Option<u32>| {
                    if !id.is_empty() && seen.insert(id.clone()) {
                        ws_items.push((id, attempt));
                    }
                };
                if probe_legacy_names {
                    for k in 1..=rec.dispatch_attempts {
                        push_ws(workspace_name_for_task(task_id, k), Some(k));
                    }
                }
                for id in &rec.prior_workspace_ids {
                    push_ws(id.clone(), None);
                }
                for id in terminal_ckpt_ws {
                    push_ws(id, None);
                }
                if let Some(ref id) = rec.last_workspace_id {
                    push_ws(id.clone(), None);
                }
                if let Some(ref id) = body_ws_id {
                    push_ws(id.clone(), None);
                }

                for (ws_id, attempt_opt) in ws_items {
                    if is_ws_settled(&ws_id) {
                        continue;
                    }
                    if attempt_opt.is_some_and(|k| {
                        let legacy = format!("w-{}-a{k}", bounded_slug_with_hash(task_id, 30, false));
                        is_worker_running(&legacy)
                            || rec
                                .role_slots
                                .values()
                                .any(|s| s.attempt == k && is_worker_running(&s.principal))
                    }) {
                        continue;
                    }
                    if !is_terminal {
                        // Only GC superseded attempts for non-terminal tasks; never touch the
                        // active workspace or an ambiguous legacy task holding a pending CL.
                        let referenced_by_ckpt = ckpt_protected_ws.contains(&ws_id)
                            || ckpt_protected_cwds.iter().any(|p| {
                                p.components()
                                    .any(|c| c.as_os_str() == std::ffi::OsStr::new(&ws_id))
                            });
                        if active_ws_id.as_deref() == Some(ws_id.as_str())
                            || body_ws_id.as_deref() == Some(ws_id.as_str())
                            || referenced_by_ckpt
                            || (has_unsubmitted_pending_cl && rec.last_workspace_id.is_none())
                        {
                            continue;
                        }
                    }
                    out.push((task_id.clone(), ws_id));
                    if out.len() >= max_per_sweep {
                        break 'tasks;
                    }
                }
            }
            Ok::<_, String>(out)
        })
        .await
        .map_err(|e| format!("workspace GC scan join error: {e}"))??;

        if candidates.is_empty() {
            return Ok(());
        }

        let shutdown = self.spawn.config().shutdown;
        let mut cleaned: Vec<(String, String)> = Vec::new();
        let mut newly_dirty: Vec<(String, String)> = Vec::new();
        let mut newly_cooled: Vec<String> = Vec::new();
        for (task_id, ws_id) in candidates {
            if self.shutting_down.load(Ordering::Acquire)
                || (pause_when_host_busy && self.is_host_turn_active_async().await)
            {
                break;
            }
            let mut ctx = ws_ctx.clone();
            let queue = EventQueue::default();
            let call = ToolCall {
                id: format!("task-dispatch-gc-{ws_id}"),
                name: TOOL_WORKSPACE_GC.into(),
                args: json!({ "id": ws_id, "force": false }),
                signature: None,
            };
            let res = match tokio::time::timeout(
                WORKSPACE_GC_CALL_TIMEOUT,
                ctx.invoke_tool_checked(call, 0, 0, &queue, &shutdown),
            )
            .await
            {
                Ok(Ok(r)) => r.output,
                Ok(Err(_)) => break,
                Err(_) => {
                    eprintln!(
                        "[task_dispatch] {TOOL_WORKSPACE_GC} timed out for '{ws_id}' after {}s",
                        WORKSPACE_GC_CALL_TIMEOUT.as_secs()
                    );
                    newly_cooled.push(ws_id);
                    continue;
                }
            };
            match res {
                Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(val) => {
                        let skipped_dirty = val
                            .get("skipped_dirty")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id.as_str())));
                        let removed = val
                            .get("removed")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id.as_str())));
                        if skipped_dirty {
                            newly_dirty.push((task_id, ws_id.clone()));
                            report.gc_skipped_dirty.push(ws_id);
                        } else if removed {
                            cleaned.push((task_id, ws_id.clone()));
                            report.gc_removed_workspaces.push(ws_id);
                        } else {
                            newly_cooled.push(ws_id);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[task_dispatch] invalid {TOOL_WORKSPACE_GC} payload for '{ws_id}': {err}"
                        );
                        newly_cooled.push(ws_id);
                    }
                },
                Err(err) if is_workspace_not_found_err(&err) => {
                    cleaned.push((task_id, ws_id));
                }
                Err(err) if is_workspace_dirty_err(&err) => {
                    newly_dirty.push((task_id, ws_id.clone()));
                    report.gc_skipped_dirty.push(ws_id);
                }
                Err(err) => {
                    eprintln!("[task_dispatch] {TOOL_WORKSPACE_GC} failed for '{ws_id}': {err}");
                    newly_cooled.push(ws_id);
                }
            }
        }

        if !newly_cooled.is_empty() || !cleaned.is_empty() || !newly_dirty.is_empty() {
            let mut map = lock_or_recover(&self.gc_cooldown_until);
            for (_, ws_id) in cleaned.iter().chain(newly_dirty.iter()) {
                map.remove(ws_id);
            }
            for ws_id in newly_cooled {
                let failures = map.get(&ws_id).map_or(1, |&(_, n)| n.saturating_add(1));
                let shift = failures.saturating_sub(1).min(8);
                let delay = WORKSPACE_GC_COOLDOWN_MS
                    .saturating_mul(1_i64 << shift)
                    .min(WORKSPACE_GC_MAX_COOLDOWN_MS);
                map.insert(ws_id, (now_ms.saturating_add(delay), failures));
            }
        }
        if !cleaned.is_empty() || !newly_dirty.is_empty() {
            let save_self = self.clone();
            tokio::task::spawn_blocking(move || {
                let _lg = lock_or_recover(&save_self.ledger_lock);
                let mut ledger = save_self.load_ledger()?;
                let mut snap = Some(ledger.clone());
                for (task_id, ws_id) in cleaned {
                    if let Some(rec) = ledger.tasks.get_mut(&task_id) {
                        rec.prior_workspace_ids.retain(|id| id != &ws_id);
                        rec.gc_dirty_workspaces.remove(&ws_id);
                        rec.gc_cleaned_workspaces.insert(ws_id.clone());
                        if rec.last_workspace_id.as_deref() == Some(ws_id.as_str()) {
                            rec.last_workspace_id = None;
                            rec.last_workspace_path = None;
                        }
                    }
                }
                for (task_id, ws_id) in newly_dirty {
                    if let Some(rec) = ledger.tasks.get_mut(&task_id) {
                        rec.gc_dirty_workspaces.insert(ws_id);
                    }
                }
                save_self.save_ledger_if_dirty(&ledger, &mut snap)
            })
            .await
            .map_err(|e| format!("workspace GC persist join error: {e}"))??;
        }
        Ok(())
    }

    /// Runs a continuous event-driven + periodic reconcile dispatch loop until `stop` is cancelled.
    pub async fn run_loop(&self, stop: CancellationToken) {
        self.shutting_down.store(false, std::sync::atomic::Ordering::Release);
        let stop_flag = Arc::clone(&self.shutting_down);
        let stop_watch = stop.clone();
        let stop_watcher = tokio::spawn(async move {
            stop_watch.cancelled().await;
            stop_flag.store(true, std::sync::atomic::Ordering::Release);
        });
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _stop_watcher = AbortOnDrop(stop_watcher);
        let mut cursor = self.store.head_seq().unwrap_or(0);
        let self_principal = self.caller().principal;
        let mut deferred_ids: HashSet<String> = HashSet::new();
        let mut deferred_workers: HashSet<String> = HashSet::new();
        let mut deferred_seq: u64 = 0;
        let mut last_logged_circuit: Option<(bool, bool, Option<String>)> = None;
        let mut last_logged_summary: Option<(usize, usize, usize, usize, usize, usize, usize)> =
            None;
        let base_poll = self.cfg.poll_interval_secs.max(1);
        let mut last_sweep = tokio::time::Instant::now() - Duration::from_secs(base_poll);
        let mut last_probe_check = tokio::time::Instant::now();
        let mut bg_woken = false;
        let mut sub = self.store.subscribe_all().ok();
        let is_remote_rpc = self.store.backend().is_remote_rpc();
        let min_interval = Duration::from_millis(100);
        let rpc_idle_fallback = Duration::from_secs(1);
        const DISPATCH_BATCH_LIMIT: usize = 128;
        loop {
            if stop.is_cancelled() {
                break;
            }
            if let Some(rx) = sub.as_mut() {
                while rx.try_recv().is_some() {}
            }
            let poll_started = tokio::time::Instant::now();
            let st = self.store.clone();
            let since = cursor;
            let batch = tokio::task::spawn_blocking(move || {
                st.events_since(since, Some(DISPATCH_BATCH_LIMIT)).ok()
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
            let full_batch = batch.len() >= DISPATCH_BATCH_LIMIT;
            let mut wake = bg_woken;
            bg_woken = false;
            for ev in batch {
                if ev.seq > cursor {
                    cursor = ev.seq;
                }
                if ev.seq <= deferred_seq
                    && is_deferred_rollback_event(
                        &ev,
                        &self_principal,
                        &deferred_ids,
                        &deferred_workers,
                    )
                {
                    continue;
                }
                if is_relevant_dispatch_event(&ev) {
                    wake = true;
                }
            }
            let rcfg = lock_or_recover(&self.model_reload).models.dag_reconcile.clone();
            let reconcile_every = Duration::from_secs(if rcfg.enabled {
                base_poll.min(rcfg.interval_secs.max(1))
            } else {
                base_poll
            });
            if !wake
                && rcfg.enabled
                && lock_or_recover(&self.dag_reconcile).is_probe_blocked()
                && last_probe_check.elapsed() >= Duration::from_millis(250)
            {
                last_probe_check = tokio::time::Instant::now();
                let snap = self.resource_probe.sample(self.spawn.config().state_dir.as_deref());
                if ResourceAdmission::evaluate(&snap, &rcfg).allowed {
                    wake = true;
                }
            }
            if wake || last_sweep.elapsed() >= reconcile_every {
                match self.run_sweep(true, now_epoch_ms()).await {
                    Ok(rep) => {
                        let ext_paused = rep.global_circuit_open
                            && self
                                .load_ledger()
                                .ok()
                                .is_some_and(|l| l.is_externally_paused());
                        let circuit_state = (
                            rep.global_circuit_open,
                            ext_paused,
                            rep.global_circuit_open
                                .then(|| rep.global_circuit_reason.clone())
                                .flatten(),
                        );
                        if last_logged_circuit.as_ref() != Some(&circuit_state) {
                            if circuit_state.0 {
                                let reason = circuit_state.2.as_deref().unwrap_or("unspecified");
                                if circuit_state.1 {
                                    eprintln!(
                                        "[task_dispatch] external pause ACTIVE — halting all dispatch, review, submit & promotion (reason: {reason})"
                                    );
                                } else {
                                    eprintln!(
                                        "[task_dispatch] global canary circuit breaker OPEN — holding non-P0 dispatch & canary/promote; P0 repair, reviews & submits remain active (reason: {reason})"
                                    );
                                }
                            } else if last_logged_circuit
                                .as_ref()
                                .is_some_and(|(open, _, _)| *open)
                            {
                                eprintln!(
                                    "[task_dispatch] global circuit breaker CLOSED — resuming dispatch & promotion"
                                );
                            }
                            last_logged_circuit = Some(circuit_state);
                        }
                        let summary = (
                            rep.active_in_flight + rep.dispatched.len(),
                            rep.deferred_lock_conflicts.len(),
                            rep.deferred_wip_cap.len(),
                            rep.deferred_blocked.len(),
                            rep.deferred_cooldown.len(),
                            rep.deferred_pool_cap.len(),
                            rep.deferred_resource.len(),
                        );
                        let has_deferrals = summary.1
                            + summary.2
                            + summary.3
                            + summary.4
                            + summary.5
                            + summary.6
                            > 0;
                        if !rep.dispatched.is_empty()
                            || (has_deferrals && last_logged_summary != Some(summary))
                        {
                            let scale_note = if rep.quota_scale_caps.is_empty() {
                                String::new()
                            } else {
                                let parts: Vec<String> = rep
                                    .quota_scale_caps
                                    .iter()
                                    .map(|(role, eff)| {
                                        let reason = eff.reason.as_deref().unwrap_or(eff.phase.as_str());
                                        format!(
                                            "{role}={}/{} ({reason})",
                                            eff.effective_cap, eff.configured_cap
                                        )
                                    })
                                    .collect();
                                format!(" quota_scale=[{}]", parts.join("; "))
                            };
                            eprintln!(
                                "[task_dispatch] sweep: in_flight={}/{} dispatched={} deferred(lock={}, wip={}, blocked={}, cooldown={}, pool={}, resource={}){scale_note}",
                                summary.0,
                                self.cfg.max_concurrent_tasks,
                                rep.dispatched.len(),
                                summary.1,
                                summary.2,
                                summary.3,
                                summary.4,
                                summary.5,
                                summary.6,
                            );
                        }
                        last_logged_summary = Some(summary);
                        deferred_ids.clear();
                        deferred_workers.clear();
                        deferred_ids.extend(rep.deferred_pool_cap);
                        deferred_ids.extend(rep.deferred_cooldown);
                        deferred_ids.extend(rep.deferred_resource);
                        deferred_ids
                            .extend(rep.deferred_scope_conflicts.into_iter().map(|c| c.task_id));
                        if deferred_ids.is_empty() {
                            deferred_seq = 0;
                        } else {
                            let ledger = self.load_ledger().unwrap_or_default();
                            let pools = self.cfg.resolved_pools();
                            let def_role = self.cfg.default_worker_role.trim().to_ascii_lowercase();
                            let claim_pool = default_claim_pool(&pools, &def_role);
                            for tid in &deferred_ids {
                                let rec = ledger.tasks.get(tid);
                                let principal = match claim_pool {
                                    Some(p) => compute_claim_identity(p, tid, rec).0,
                                    None => {
                                        let attempt = rec.map_or(1, |r| r.dispatch_attempts + 1);
                                        format!(
                                            "w-{}-a{attempt}",
                                            bounded_slug_with_hash(tid, 30, false)
                                        )
                                    }
                                };
                                deferred_workers.insert(format!("agent:{principal}"));
                            }
                            deferred_seq = self.store.head_seq().unwrap_or(cursor);
                        }
                    }
                    Err(err) => {
                        eprintln!("[task_dispatch] run_once failed: {err}");
                    }
                }
                last_sweep = tokio::time::Instant::now();
            }
            if full_batch {
                tokio::task::yield_now().await;
                continue;
            }
            let base_fallback =
                if is_remote_rpc && sub.is_some() { rpc_idle_fallback } else { min_interval };
            let fallback = base_fallback.min(reconcile_every.saturating_sub(last_sweep.elapsed()));
            tokio::select! {
                _ = stop.cancelled() => {
                    self.shutting_down.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                _ = self.bg_wake.notified() => { bg_woken = true; }
                _ = wait_for_store_wake(&mut sub, cursor, fallback) => {}
            }
            if !bg_woken {
                let rem = min_interval.saturating_sub(poll_started.elapsed());
                if !rem.is_zero() {
                    tokio::select! {
                        _ = stop.cancelled() => {
                            self.shutting_down.store(true, std::sync::atomic::Ordering::Release);
                            break;
                        }
                        _ = self.bg_wake.notified() => { bg_woken = true; }
                        _ = tokio::time::sleep(rem) => {}
                    }
                }
            }
        }
        if stop.is_cancelled() {
            self.shutting_down.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// Idempotently stops a task-dispatched worker, latching `parked_stage = "stopped"` and
    /// `rec.parked`/`slot.parked` without incrementing failure counts or tripping the global canary
    /// circuit breaker, releasing active task locks, preserving workspace/`pending_cl`/checkpoint,
    /// and running `stage_cleanup_cmd` when configured.
    pub async fn stop_worker(
        &self,
        principal: &str,
        requested_by: &str,
        reason: Option<&str>,
    ) -> Result<WorkerLifecycleOutcome, WorkerLifecycleError> {
        let caller = self.caller();
        let ctx = WorkerLifecycleCtx {
            store: &self.store,
            spawn: &self.spawn,
            ledger_lock: &self.ledger_lock,
            wake: &self.bg_wake,
            dispatcher_principal: &caller.principal,
            default_scheme: &self.cfg.worker_target_scheme,
            stage_cleanup_cmd: &self.cfg.stage_cleanup_cmd,
            stage_cleanup_timeout: stage_cleanup_timeout(&self.cfg),
            background_cleanup: false,
        };
        stop_dispatched_worker(&ctx, principal, requested_by, reason).await
    }

    /// Idempotently resumes a stopped, paused, interrupted, failed/step-capped, or
    /// parked/`circuit-open` task-dispatched worker while preserving workspace, `pending_cl`,
    /// and saved session/checkpoint tape (and resuming canary/promote without re-submitting when
    /// `submitted_cl` is already present).
    pub async fn resume_worker(
        &self,
        principal: &str,
    ) -> Result<WorkerLifecycleOutcome, WorkerLifecycleError> {
        let caller = self.caller();
        let ctx = WorkerLifecycleCtx {
            store: &self.store,
            spawn: &self.spawn,
            ledger_lock: &self.ledger_lock,
            wake: &self.bg_wake,
            dispatcher_principal: &caller.principal,
            default_scheme: &self.cfg.worker_target_scheme,
            stage_cleanup_cmd: &self.cfg.stage_cleanup_cmd,
            stage_cleanup_timeout: stage_cleanup_timeout(&self.cfg),
            background_cleanup: false,
        };
        resume_dispatched_worker(&ctx, principal).await
    }
}

/// Operator-requested worker lifecycle action (`stop` or `resume`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerLifecycleAction {
    Stop,
    Resume,
}

/// Typed error returned by worker `stop`/`resume` preflight and execution helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerLifecycleError {
    NotFound(String),
    Conflict(String),
    Store(String),
}

impl fmt::Display for WorkerLifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Conflict(m) | Self::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for WorkerLifecycleError {}

/// Read-only snapshot of global dispatcher pause / canary circuit state for honest `Resume` UX.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchPauseNotice {
    pub paused: bool,
    pub paused_by_external_override: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Result of validating a `stop` or `resume` request against current Store & ledger state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLifecyclePreflight {
    pub principal: String,
    pub action: WorkerLifecycleAction,
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_stage: Option<String>,
    pub already_in_state: bool,
    pub skip_emit: bool,
    #[serde(flatten)]
    pub pause: DispatchPauseNotice,
}

/// Outcome of executing a `stop` or `resume` operation on a worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLifecycleOutcome {
    pub principal: String,
    pub action: WorkerLifecycleAction,
    pub handled_as_task_worker: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_stage: Option<String>,
    pub already_in_state: bool,
    #[serde(flatten)]
    pub pause: DispatchPauseNotice,
}

/// Input bundle for [`preflight_worker_lifecycle`].
pub struct WorkerLifecyclePreflightReq<'a> {
    pub action: WorkerLifecycleAction,
    pub principal: &'a str,
    pub actor: Option<&'a Actor>,
    pub dispatcher_principal: Option<&'a str>,
    pub stale_secs: u64,
    pub now_ms: i64,
}

pub(super) struct WorkerLifecycleCtx<'a> {
    pub(super) store: &'a Store,
    pub(super) spawn: &'a SpawnHandle,
    pub(super) ledger_lock: &'a std::sync::Mutex<()>,
    pub(super) wake: &'a tokio::sync::Notify,
    pub(super) dispatcher_principal: &'a str,
    pub(super) default_scheme: &'a str,
    pub(super) stage_cleanup_cmd: &'a [String],
    pub(super) stage_cleanup_timeout: Duration,
    pub(super) background_cleanup: bool,
}

struct BoundTaskWorker {
    task: Node,
    binding: PoolBinding,
    slot_key: Option<String>,
}

const LIFECYCLE_CAS_RETRIES: usize = 8;

/// Returns `true` when `status` is a hard-terminal task lifecycle status (excluding `blocked`
/// and `approved`, which remain active/parkable unlike `is_scope_terminal_status`).
pub fn is_task_hard_terminal(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "done" | "closed" | "archived" | "cancelled" | "canceled"
    )
}

fn is_task_node_missing_or_terminal(node: Option<&Node>) -> bool {
    match node {
        None => true,
        Some(n) if n.deleted => true,
        Some(n) => status_of(&n.tags, &n.body).is_some_and(|s| is_task_hard_terminal(&s)),
    }
}

fn is_task_handed_off(status: &str) -> bool {
    matches!(status.trim().to_ascii_lowercase().as_str(), "in_review" | "approved")
}

fn is_actor_manually_stopped(actor: &Actor) -> bool {
    actor.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true)
}

fn is_actor_row_live(actor: &Actor, stale_secs: u64, now_ms: i64) -> bool {
    !actor.offline
        && !is_retired_actor(actor)
        && !is_paged_out_actor(actor)
        && !is_actor_manually_stopped(actor)
        && eval_actor_liveness(actor, stale_secs, now_ms).0
}

fn task_parked_stage(node: &Node) -> Option<&str> {
    opt_trimmed_str(node.body.get("parked_stage").and_then(Value::as_str))
}

fn task_has_park_marker(node: &Node, rec: Option<&TaskDispatchRecord>) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || task_parked_stage(node).is_some()
        || opt_trimmed_str(node.body.get("parked_reason").and_then(Value::as_str)).is_some()
        || rec.is_some_and(|r| {
            r.parked
                || r.role_slots
                    .values()
                    .any(|s| s.binding == PoolBinding::TaskClaim && s.parked)
        })
}

fn task_resumes_to_canary(node: &Node, rec: Option<&TaskDispatchRecord>) -> Option<u64> {
    let sub_cl = task_submitted_cl(&node.body)
        .or_else(|| rec.and_then(|r| r.submitted_cl).filter(|&cl| cl > 0))?;
    let stage_canary =
        task_parked_stage(node).is_some_and(|s| s.eq_ignore_ascii_case(PARKED_STAGE_CANARY));
    if stage_canary || rec.is_some_and(|r| r.canary_failures > 0) || task_has_park_marker(node, rec)
    {
        Some(sub_cl)
    } else {
        None
    }
}

fn task_dispatched_worker(node: &Node) -> Option<&str> {
    node.body
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .map(strip_agent_prefix)
        .filter(|s| !s.is_empty())
}

fn task_lists_worker(node: &Node, bare: &str) -> bool {
    task_dispatched_worker(node) == Some(bare)
        || node
            .body
            .get("dispatched_workers")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|w| strip_agent_prefix(w) == bare)
            })
}

fn parse_pool_binding_str(raw: &str) -> Option<PoolBinding> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "task_claim" => Some(PoolBinding::TaskClaim),
        "task_review" => Some(PoolBinding::TaskReview),
        "role" => Some(PoolBinding::Role),
        "goal_shepherd" => Some(PoolBinding::GoalShepherd),
        _ => None,
    }
}

fn infer_worker_binding(
    bare: &str,
    actor: Option<&Actor>,
    task: &Node,
    rec: Option<&TaskDispatchRecord>,
) -> (PoolBinding, Option<String>) {
    if let Some(r) = rec {
        if let Some((k, s)) =
            r.role_slots.iter().find(|(_, s)| strip_agent_prefix(&s.principal) == bare)
        {
            return (s.binding, Some(k.clone()));
        }
    }
    if let Some(b) = actor
        .and_then(|a| a.meta.get("pool_binding").and_then(Value::as_str))
        .and_then(parse_pool_binding_str)
    {
        return (b, None);
    }
    if task_lists_worker(task, bare)
        || rec.and_then(|r| r.last_worker.as_deref()).map(strip_agent_prefix) == Some(bare)
    {
        let claim_key = rec.and_then(|r| {
            r.role_slots
                .iter()
                .find(|(_, s)| s.binding == PoolBinding::TaskClaim)
                .map(|(k, _)| k.clone())
        });
        return (PoolBinding::TaskClaim, claim_key);
    }
    let is_reviewer = actor.is_some_and(|a| {
        a.meta
            .get("pool_role")
            .or_else(|| a.spec.get("role"))
            .and_then(Value::as_str)
            .is_some_and(|r| r.trim().eq_ignore_ascii_case("reviewer"))
            || a.tags.iter().any(|t| t.eq_ignore_ascii_case("role:reviewer"))
    });
    if is_reviewer {
        (PoolBinding::TaskReview, None)
    } else {
        (PoolBinding::TaskClaim, None)
    }
}

fn resolve_bound_task_worker(
    store: &Store,
    bare: &str,
    actor: Option<&Actor>,
    ledger: &DispatchLedger,
) -> Result<Option<BoundTaskWorker>, String> {
    if let Some(a) = actor {
        if crate::role_fork::is_fork_actor(a) || !is_ephemeral_actor(a) {
            return Ok(None);
        }
        for tid in ephemeral_for_tasks(a) {
            if let Some(node) = store.node_get(&tid)? {
                if !node.deleted && has_tag(&node.tags, TAG_TASK) {
                    let (binding, slot_key) =
                        infer_worker_binding(bare, actor, &node, ledger.tasks.get(&node.id));
                    return Ok(Some(BoundTaskWorker { task: node, binding, slot_key }));
                }
            }
        }
    }
    for (tid, rec) in &ledger.tasks {
        let matched = rec.role_slots.values().any(|s| strip_agent_prefix(&s.principal) == bare)
            || rec.last_worker.as_deref().map(strip_agent_prefix) == Some(bare)
            || rec.runs.iter().any(|r| strip_agent_prefix(&r.principal) == bare);
        if matched {
            if let Some(node) = store.node_get(tid)? {
                if !node.deleted && has_tag(&node.tags, TAG_TASK) {
                    let (binding, slot_key) = infer_worker_binding(bare, actor, &node, Some(rec));
                    return Ok(Some(BoundTaskWorker { task: node, binding, slot_key }));
                }
            }
        }
    }
    let tasks = store.node_query(NodeQuery {
        tags: vec![TAG_TASK.into()],
        limit: None,
        ..Default::default()
    })?;
    let best = tasks
        .into_iter()
        .filter(|n| !n.deleted && task_lists_worker(n, bare))
        .max_by(|a, b| (a.updated_at, a.version, &a.id).cmp(&(b.updated_at, b.version, &b.id)));
    Ok(best.map(|node| {
        let (binding, slot_key) =
            infer_worker_binding(bare, actor, &node, ledger.tasks.get(&node.id));
        BoundTaskWorker { task: node, binding, slot_key }
    }))
}

fn build_pause_notice(
    store: &Store,
    owner_principal: &str,
    ledger: &DispatchLedger,
    task: Option<&Node>,
) -> Result<DispatchPauseNotice, String> {
    let mut snap = ledger.clone();
    apply_external_pause_snapshot(store, owner_principal, &mut snap)?;
    if snap.is_externally_paused() {
        let reason = snap
            .circuit_reason
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "operator pause".to_string());
        let warning = if task.is_some() {
            format!(
                "Global operator pause is active ({reason}). Stop and park latches are cleared, and dispatch will resume once the pause is lifted."
            )
        } else {
            format!(
                "Global operator pause is active ({reason}). Automated task dispatch remains held until the pause is lifted."
            )
        };
        return Ok(DispatchPauseNotice {
            paused: true,
            paused_by_external_override: true,
            pause_reason: Some(reason),
            warning: Some(warning),
        });
    }
    if let Some(t) = task {
        if snap.is_canary_circuit_open() && !task_is_p0(t) {
            let reason = snap
                .circuit_reason
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "canary circuit breaker open".to_string());
            return Ok(DispatchPauseNotice {
                paused: true,
                paused_by_external_override: false,
                pause_reason: Some(reason.clone()),
                warning: Some(format!(
                    "Global canary circuit breaker is open ({reason}). Stop and park latches are cleared, and non-P0 dispatch/promotion stays held until it closes."
                )),
            });
        }
    }
    Ok(DispatchPauseNotice::default())
}

fn release_lock_node_in_store(store: &Store, caller: &Caller, lock_id: &str) {
    let mut ops = Vec::new();
    let dst_str = format!("node:{lock_id}");
    if let Ok(edges) = store.edge_list_kind(None, Some(&dst_str), Some(EDGE_KIND_CLAIMS)) {
        for e in edges {
            ops.push(CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: e.src,
                dst: Handle::Node(lock_id.to_string()),
                kind: Some(EDGE_KIND_CLAIMS.into()),
            });
        }
    }
    ops.push(CommitOp::DeleteEdge {
        actor: caller.principal.clone(),
        src: caller.principal.clone(),
        dst: Handle::Node(lock_id.to_string()),
        kind: Some(EDGE_KIND_CLAIMS.into()),
    });
    ops.push(CommitOp::DeleteNode { id: lock_id.to_string(), actor: caller.principal.clone() });
    let _ = store.commit_as(caller, &[], &ops);
}

fn release_task_lock_in_store(store: &Store, caller: &Caller, task_id: &str) {
    let lock_id = lock_node_id_for_task(task_id);
    release_lock_node_in_store(store, caller, &lock_id);
}

fn refresh_slot_tape_in_dir(
    slot: &mut RoleSlotState,
    state_dir: Option<&Path>,
    default_scheme: &str,
) {
    let scheme = slot.scheme.as_deref().unwrap_or(default_scheme);
    // Preserve an already-known non-empty tape across resumed rounds (`plugins/tape` appends
    // in place on `--resume`) so newer nested CLI subcommand tapes cannot hijack R2 -> R3.
    if is_local_tape_scheme(scheme) {
        if slot.tape_path.as_deref().is_some_and(|tp| is_non_empty_file(Path::new(tp))) {
            return;
        }
        slot.tape_path = None;
    }
    if let Some((sid, path)) = discover_principal_tape(state_dir, &slot.principal, scheme, slot.pid)
    {
        slot.session_id = Some(sid);
        slot.tape_path = Some(path.to_string_lossy().into_owned());
    }
}

/// Advances `principal`'s durable watcher cursor past any unconsumed `shutdown` event targeting it
/// so a resumed worker never replays the `shutdown` signal emitted by its prior `Stop`.
pub(super) fn advance_cursor_past_shutdown(store: &Store, principal: &str) {
    let bare = strip_agent_prefix(principal);
    if bare.is_empty() {
        return;
    }
    let Ok(head) = store.head_seq() else { return };
    let cur = crate::edges::watcher_cursor_get(store, bare).ok().flatten().unwrap_or(0);
    if cur >= head {
        return;
    }
    let agent_target = format!("agent:{bare}");
    let mut scan = cur.max(head.saturating_sub(32 * 512));
    let mut last_shutdown = None;
    for _ in 0..32 {
        let Ok(batch) = store.events_since(scan, Some(512)) else { break };
        if batch.is_empty() {
            break;
        }
        for ev in &batch {
            if ev.seq > scan {
                scan = ev.seq;
            }
            if ev.kind.eq_ignore_ascii_case(crate::edges::EVENT_KIND_SHUTDOWN) {
                let tgt = ev.target.trim();
                if tgt == bare || tgt == agent_target || tgt == "*" {
                    last_shutdown = Some(ev.seq);
                }
            }
        }
        if scan >= head || batch.len() < 512 {
            break;
        }
    }
    if let Some(seq) = last_shutdown.filter(|&s| s > cur) {
        let _ = crate::edges::watcher_cursor_set(store, bare, seq);
    }
}

fn load_ledger_with_version(
    store: &Store,
    caller: &Caller,
) -> Result<(String, DispatchLedger, Option<u64>), String> {
    let sid = format_state_node_id(&caller.principal, STATE_TASK_DISPATCH_STATE)?;
    match store.node_get(&sid)? {
        Some(n) if !n.deleted && !n.body.is_null() => {
            let ledger = load_dispatch_ledger_from_node(store, &n, &caller.principal)?;
            Ok((sid, ledger, Some(n.version)))
        }
        Some(n) if !n.deleted => Ok((sid, DispatchLedger::default(), Some(n.version))),
        _ => Ok((sid, DispatchLedger::default(), None)),
    }
}

fn is_principal_live_for_slot(
    store: &Store,
    spawn: &SpawnHandle,
    principal: &str,
    slot: Option<&RoleSlotState>,
) -> bool {
    let bare = strip_agent_prefix(principal);
    if spawn.is_running(bare) {
        return true;
    }
    let actor = actor_get(store, bare).ok().flatten();
    let trace_id = slot
        .and_then(|s| opt_trimmed_str(s.trace_id.as_deref()))
        .or_else(|| {
            actor.as_ref().and_then(|a| {
                opt_trimmed_str(
                    a.meta
                        .get("pool_trace_id")
                        .or_else(|| a.meta.get("trace_id"))
                        .and_then(Value::as_str),
                )
            })
        });
    let pid = slot.and_then(|s| s.pid).or_else(|| {
        actor
            .as_ref()
            .and_then(|a| a.meta.get("pid").and_then(Value::as_u64))
            .and_then(|p| u32::try_from(p).ok())
    });
    match (pid, trace_id) {
        (Some(p), Some(tid)) => {
            is_live_detached_pool_child_pid(p, Some(tid)) || is_live_pool_child_pid(p, Some(tid))
        }
        _ => false,
    }
}

fn find_live_other_claim_worker(
    store: &Store,
    spawn: &SpawnHandle,
    task: &Node,
    rec: Option<&TaskDispatchRecord>,
    bare: &str,
) -> Option<String> {
    if let Some(dw) = task_dispatched_worker(task).filter(|w| *w != bare) {
        let slot = rec.and_then(|r| {
            r.role_slots.values().find(|s| strip_agent_prefix(&s.principal) == dw)
        });
        if is_principal_live_for_slot(store, spawn, dw, slot) {
            return Some(dw.to_string());
        }
    }
    if let Some(r) = rec {
        for slot in r.role_slots.values() {
            if slot.binding != PoolBinding::TaskClaim {
                continue;
            }
            let sp = strip_agent_prefix(&slot.principal);
            if sp != bare && is_principal_live_for_slot(store, spawn, sp, Some(slot)) {
                return Some(sp.to_string());
            }
        }
    }
    None
}

fn check_claim_stop_eligibility(
    bare: &str,
    task: &Node,
    rec: Option<&TaskDispatchRecord>,
    self_live: bool,
) -> Result<(bool, bool), WorkerLifecycleError> {
    // Returns `(should_park_task, already_in_state)`.
    let st = status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
    if is_task_hard_terminal(&st) || is_task_handed_off(&st) {
        if self_live {
            return Ok((false, false));
        }
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot stop worker '{bare}': task '{}' is already {st}",
            task.id
        )));
    }
    if let Some(other) = task_dispatched_worker(task).filter(|w| *w != bare) {
        if self_live {
            return Ok((false, false));
        }
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot stop worker '{bare}': task '{}' is assigned to '{other}'",
            task.id
        )));
    }
    let rec_parked = rec.is_some_and(|r| r.parked);
    let slot_parked = rec.is_none_or(|r| {
        r.role_slots
            .values()
            .filter(|s| s.binding == PoolBinding::TaskClaim)
            .all(|s| s.parked && !s.active && !s.pending_resume)
    });
    if is_task_user_stopped(task) && st == "blocked" && rec_parked && slot_parked && !self_live {
        return Ok((false, true));
    }
    // Never overwrite a non-stop parked stage (e.g. `canary` or `circuit-open`) on an already
    // stopped/offline worker.
    if st == "blocked" && !is_task_user_stopped(task) && task_has_park_marker(task, rec) && !self_live
    {
        return Ok((false, true));
    }
    Ok((true, false))
}

fn check_claim_resume_eligibility(
    bare: &str,
    task: &Node,
    rec: Option<&TaskDispatchRecord>,
    actor_stopped: bool,
) -> Result<Option<u64>, WorkerLifecycleError> {
    let st = status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
    if is_task_hard_terminal(&st) {
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot resume worker '{bare}': task '{}' is already {st}",
            task.id
        )));
    }
    if st == "in_review" {
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot resume worker '{bare}': task '{}' is already handed off (in_review)",
            task.id
        )));
    }
    let canary_cl = task_resumes_to_canary(task, rec);
    if st == "approved" {
        if let Some(cl) = canary_cl.filter(|_| task_has_park_marker(task, rec)) {
            return Ok(Some(cl));
        }
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot resume worker '{bare}': task '{}' is already handed off (approved)",
            task.id
        )));
    }
    if st == "blocked" && !task_has_park_marker(task, rec) && !actor_stopped {
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot resume worker '{bare}': task '{}' is blocked without a stopped or parked worker state",
            task.id
        )));
    }
    Ok(canary_cl.or_else(|| {
        task_submitted_cl(&task.body)
            .or_else(|| rec.and_then(|r| r.submitted_cl).filter(|&cl| cl > 0))
    }))
}

fn check_non_claim_eligibility(
    action: WorkerLifecycleAction,
    bare: &str,
    bound: &BoundTaskWorker,
    self_live: bool,
) -> Result<(), WorkerLifecycleError> {
    let st = status_of(&bound.task.tags, &bound.task.body).unwrap_or_else(|| "todo".into());
    let ineligible = is_task_hard_terminal(&st)
        || (bound.binding == PoolBinding::TaskReview && st != "in_review")
        || (matches!(bound.binding, PoolBinding::Role | PoolBinding::GoalShepherd)
            && st == "approved");
    if ineligible && (action == WorkerLifecycleAction::Resume || !self_live) {
        let verb = match action {
            WorkerLifecycleAction::Stop => "stop",
            WorkerLifecycleAction::Resume => "resume",
        };
        return Err(WorkerLifecycleError::Conflict(format!(
            "cannot {verb} worker '{bare}': task '{}' is {st}",
            bound.task.id
        )));
    }
    Ok(())
}

/// Validates a `stop` or `resume` lifecycle request before emitting a supervisor control event.
/// Supports both persisted actors and already-reaped ephemeral task workers still referenced by a
/// task node or `TaskDispatcher` ledger.
pub fn preflight_worker_lifecycle(
    store: &Store,
    req: WorkerLifecyclePreflightReq<'_>,
) -> Result<WorkerLifecyclePreflight, WorkerLifecycleError> {
    let bare = strip_agent_prefix(req.principal).trim().to_string();
    if bare.is_empty() {
        return Err(WorkerLifecycleError::NotFound("agent not found".into()));
    }
    let (ledger, owner) = read_latest_dispatch_ledger(store, req.dispatcher_principal)
        .map_err(WorkerLifecycleError::Store)?;
    let actor_live = req.actor.is_some_and(|a| is_actor_row_live(a, req.stale_secs, req.now_ms));
    let actor_stopped = req.actor.is_some_and(is_actor_manually_stopped);

    if let Some(a) = req.actor {
        if crate::role_fork::is_fork_actor(a) {
            if req.action == WorkerLifecycleAction::Resume {
                return Err(WorkerLifecycleError::Conflict(format!(
                    "cannot resume ephemeral prefix fork '{bare}'"
                )));
            }
            if !actor_live {
                return Err(WorkerLifecycleError::Conflict(format!(
                    "cannot stop retired prefix fork '{bare}'"
                )));
            }
            return Ok(WorkerLifecyclePreflight {
                principal: bare,
                action: req.action,
                ephemeral: true,
                task_id: None,
                resume_stage: None,
                already_in_state: false,
                skip_emit: false,
                pause: DispatchPauseNotice::default(),
            });
        }
        if !is_ephemeral_actor(a) {
            let pause = if req.action == WorkerLifecycleAction::Resume {
                build_pause_notice(store, &owner, &ledger, None)
                    .map_err(WorkerLifecycleError::Store)?
            } else {
                DispatchPauseNotice::default()
            };
            let already_in_state = match req.action {
                WorkerLifecycleAction::Stop => a.offline && actor_stopped,
                WorkerLifecycleAction::Resume => actor_live,
            };
            return Ok(WorkerLifecyclePreflight {
                principal: bare,
                action: req.action,
                ephemeral: false,
                task_id: None,
                resume_stage: None,
                already_in_state,
                skip_emit: false,
                pause,
            });
        }
    }

    let bound = resolve_bound_task_worker(store, &bare, req.actor, &ledger)
        .map_err(WorkerLifecycleError::Store)?;
    let Some(bound) = bound else {
        let Some(a) = req.actor else {
            return Err(WorkerLifecycleError::NotFound(format!("agent '{bare}' not found")));
        };
        if is_retired_actor(a) && !actor_live && !actor_stopped {
            let verb = match req.action {
                WorkerLifecycleAction::Stop => "stop",
                WorkerLifecycleAction::Resume => "resume",
            };
            return Err(WorkerLifecycleError::Conflict(format!(
                "cannot {verb} retired ephemeral worker '{bare}'"
            )));
        }
        let pause = if req.action == WorkerLifecycleAction::Resume {
            build_pause_notice(store, &owner, &ledger, None)
                .map_err(WorkerLifecycleError::Store)?
        } else {
            DispatchPauseNotice::default()
        };
        return Ok(WorkerLifecyclePreflight {
            principal: bare,
            action: req.action,
            ephemeral: true,
            task_id: None,
            resume_stage: None,
            already_in_state: false,
            skip_emit: false,
            pause,
        });
    };

    let rec = ledger.tasks.get(&bound.task.id);
    match bound.binding {
        PoolBinding::TaskClaim => match req.action {
            WorkerLifecycleAction::Stop => {
                let (_, already) =
                    check_claim_stop_eligibility(&bare, &bound.task, rec, actor_live)?;
                let actor_settled = req.actor.is_none_or(|a| a.offline && actor_stopped);
                Ok(WorkerLifecyclePreflight {
                    principal: bare,
                    action: req.action,
                    ephemeral: true,
                    task_id: Some(bound.task.id),
                    resume_stage: None,
                    already_in_state: already,
                    skip_emit: already && actor_settled,
                    pause: DispatchPauseNotice::default(),
                })
            }
            WorkerLifecycleAction::Resume => {
                let canary_cl =
                    check_claim_resume_eligibility(&bare, &bound.task, rec, actor_stopped)?;
                if let Some(other) = task_dispatched_worker(&bound.task).filter(|w| *w != bare) {
                    if let Some(oa) =
                        actor_get(store, other).map_err(WorkerLifecycleError::Store)?
                    {
                        if is_actor_row_live(&oa, req.stale_secs, req.now_ms) {
                            return Err(WorkerLifecycleError::Conflict(format!(
                                "cannot resume worker '{bare}': task '{}' already has active worker '{other}'",
                                bound.task.id
                            )));
                        }
                    }
                }
                let pause = build_pause_notice(store, &owner, &ledger, Some(&bound.task))
                    .map_err(WorkerLifecycleError::Store)?;
                let already = actor_live && !task_has_park_marker(&bound.task, rec);
                Ok(WorkerLifecyclePreflight {
                    principal: bare,
                    action: req.action,
                    ephemeral: true,
                    task_id: Some(bound.task.id),
                    resume_stage: Some(
                        if canary_cl.is_some() { "canary" } else { "dispatch" }.to_string(),
                    ),
                    already_in_state: already,
                    skip_emit: false,
                    pause,
                })
            }
        },
        PoolBinding::TaskReview | PoolBinding::Role | PoolBinding::GoalShepherd => {
            check_non_claim_eligibility(req.action, &bare, &bound, actor_live)?;
            let slot = bound
                .slot_key
                .as_deref()
                .and_then(|k| rec.and_then(|r| r.role_slots.get(k)));
            let already = match req.action {
                WorkerLifecycleAction::Stop => {
                    !actor_live && slot.is_some_and(|s| s.parked && !s.active && !s.pending_resume)
                }
                WorkerLifecycleAction::Resume => actor_live && slot.is_none_or(|s| !s.parked),
            };
            let pause = if req.action == WorkerLifecycleAction::Resume {
                build_pause_notice(store, &owner, &ledger, Some(&bound.task))
                    .map_err(WorkerLifecycleError::Store)?
            } else {
                DispatchPauseNotice::default()
            };
            Ok(WorkerLifecyclePreflight {
                principal: bare,
                action: req.action,
                ephemeral: true,
                task_id: Some(bound.task.id),
                resume_stage: (req.action == WorkerLifecycleAction::Resume)
                    .then(|| "dispatch".to_string()),
                already_in_state: already,
                skip_emit: req.action == WorkerLifecycleAction::Stop
                    && already
                    && req.actor.is_none_or(|a| a.offline && actor_stopped),
                pause,
            })
        }
    }
}

fn mark_slot_stopped(
    slot: &mut RoleSlotState,
    scope: (PoolScope, &str),
    runs: &mut [RoleRunReceipt],
    latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
    reason: &str,
    now_ms: i64,
) -> (Option<(u32, String)>, Option<RoleSlotTerminalEvent>) {
    let detached = match (slot.pid, opt_trimmed_str(slot.trace_id.as_deref())) {
        (Some(p), Some(t)) => Some((p, t.to_string())),
        _ => None,
    };
    let was_active = slot.active;
    slot.parked = true;
    slot.pending_resume = false;
    slot.awaiting_tool_access = false;
    slot.next_retry_at_ms = None;
    slot.active = false;
    slot.pid = None;
    let mut terminal_event = None;
    if was_active || slot.last_outcome == Some(RunOutcome::Running) {
        slot.completed_at_ms = Some(now_ms);
        slot.last_outcome = Some(RunOutcome::Interrupted);
        slot.retired = false;
        slot.resumable = slot.lifecycle == RoleLifecycle::Scoped;
        terminal_event = finalize_role_slot_run(
            runs,
            latest_runs,
            RoleSlotExit {
                slot,
                scope_kind: scope.0,
                scope_id: scope.1,
                outcome: RunOutcome::Interrupted,
                summary: Some(reason.into()),
                now_ms,
            },
        );
    } else if slot.lifecycle == RoleLifecycle::Scoped && slot.last_outcome == Some(RunOutcome::Interrupted)
    {
        slot.retired = false;
        slot.resumable = true;
    }
    (detached, terminal_event)
}

fn set_actor_manually_stopped_flag(store: &Store, bare: &str, stopped: bool) {
    if actor_get(store, bare).ok().flatten().is_none() {
        return;
    }
    let caller = Caller::new(bare);
    let val = stopped.then(|| json!(true));
    if let Err(err) = actor_patch_meta(
        store,
        &caller,
        bare,
        [(META_MANUALLY_STOPPED.into(), val)],
        None,
    ) {
        eprintln!("[task_dispatch] failed updating {META_MANUALLY_STOPPED} on '{bare}': {err}");
    }
    let _ = super::actor_bridge::watchdog::clear_paged_out_meta(store, bare);
}

struct StopLatchResult {
    task_id: String,
    already_in_state: bool,
    parked_task: bool,
    detached: Option<(u32, String)>,
    run_stage_cleanup: bool,
    self_live: bool,
}

fn latch_task_worker_stop(
    ctx: &WorkerLifecycleCtx<'_>,
    bare: &str,
    reason_text: &str,
) -> Result<Option<StopLatchResult>, WorkerLifecycleError> {
    let caller = Caller::new(ctx.dispatcher_principal);
    let state_dir = ctx.spawn.config().state_dir;
    let now_ms = now_epoch_ms();
    let _lg = lock_or_recover(ctx.ledger_lock);
    for _ in 0..LIFECYCLE_CAS_RETRIES {
        let actor = actor_get(ctx.store, bare).map_err(WorkerLifecycleError::Store)?;
        let (sid, mut ledger, ledger_ver) =
            load_ledger_with_version(ctx.store, &caller).map_err(WorkerLifecycleError::Store)?;
        let Some(bound) = resolve_bound_task_worker(ctx.store, bare, actor.as_ref(), &ledger)
            .map_err(WorkerLifecycleError::Store)?
        else {
            return Ok(None);
        };
        let task = bound.task.clone();
        let rec_ref = ledger.tasks.get(&task.id);
        let match_slot = bound
            .slot_key
            .as_deref()
            .and_then(|k| rec_ref.and_then(|r| r.role_slots.get(k)));
        let self_live = is_principal_live_for_slot(ctx.store, ctx.spawn, bare, match_slot);
        let actor_detached = actor.as_ref().and_then(|a| {
            let pid = a.meta.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok())?;
            let tid = opt_trimmed_str(
                a.meta
                    .get("pool_trace_id")
                    .or_else(|| a.meta.get("trace_id"))
                    .and_then(Value::as_str),
            )?;
            Some((pid, tid.to_string()))
        });

        match bound.binding {
            PoolBinding::TaskClaim => {
                let (should_park, already) =
                    check_claim_stop_eligibility(bare, &task, rec_ref, self_live)?;
                if !should_park {
                    let detached = match_slot
                        .and_then(|s| {
                            Some((s.pid?, opt_trimmed_str(s.trace_id.as_deref())?.to_string()))
                        })
                        .or(actor_detached);
                    return Ok(Some(StopLatchResult {
                        task_id: task.id,
                        already_in_state: already,
                        parked_task: false,
                        detached,
                        run_stage_cleanup: false,
                        self_live,
                    }));
                }
                let mut detached = None;
                let run_stage_cleanup;
                let stop_events = {
                    let rec = ledger.tasks.entry(task.id.clone()).or_default();
                    rec.sync_from_task_body(&task.body);
                    rec.observe_circuit_reset(&task.body);
                    rec.parked = true;
                    rec.next_retry_at_ms = None;
                    if rec.last_worker.is_none() {
                        rec.last_worker = Some(bare.to_string());
                    }
                    run_stage_cleanup = !ctx.stage_cleanup_cmd.is_empty() && !rec.stage_cleaned;
                    if run_stage_cleanup {
                        rec.stage_cleaned = true;
                    }
                    let keys: Vec<String> = rec
                        .role_slots
                        .iter()
                        .filter(|(_, s)| {
                            s.binding == PoolBinding::TaskClaim
                                || strip_agent_prefix(&s.principal) == bare
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    let mut stop_events: Vec<RoleSlotTerminalEvent> = Vec::new();
                    for k in keys {
                        if let Some(mut slot) = rec.role_slots.remove(&k) {
                            refresh_slot_tape_in_dir(&mut slot, state_dir.as_deref(), ctx.default_scheme);
                            let (d, ev) = mark_slot_stopped(
                                &mut slot,
                                (PoolScope::Task, &task.id),
                                &mut rec.runs,
                                &mut ledger.latest_runs,
                                reason_text,
                                now_ms,
                            );
                            if let Some(ev) = ev {
                                stop_events.push(ev);
                            }
                            if strip_agent_prefix(&slot.principal) == bare && d.is_some() {
                                detached = d;
                            }
                            rec.role_slots.insert(k, slot);
                        }
                    }
                    stop_events
                };
                let mut next_tags = replace_status_tag(&task.tags, "blocked");
                if !next_tags.iter().any(|t| t == TAG_PARKED) {
                    next_tags.push(TAG_PARKED.to_string());
                }
                next_tags = normalize_tags(&next_tags).unwrap_or(next_tags);
                let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("needs_redispatch");
                    obj.remove("last_dispatch_deferred");
                    obj.insert("status".into(), json!("blocked"));
                    obj.insert("parked_stage".into(), json!(PARKED_STAGE_STOPPED));
                    obj.insert("parked_reason".into(), json!(reason_text));
                    obj.insert("updated_at_ms".into(), json!(now_ms));
                    if opt_trimmed_str(obj.get("dispatched_worker").and_then(Value::as_str))
                        .is_none()
                    {
                        obj.insert("dispatched_worker".into(), json!(bare));
                    }
                }
                let ledger_ops =
                    build_dispatch_ledger_commit_ops(ctx.store, &caller, &sid, &ledger)
                        .map_err(WorkerLifecycleError::Store)?;
                let mut pre = vec![Precondition::NodeVersion {
                    id: task.id.clone(),
                    expected: task.version,
                }];
                if let Some(v) = ledger_ver {
                    pre.push(Precondition::NodeVersion { id: sid.clone(), expected: v });
                }
                let mut ops = Vec::with_capacity(1 + ledger_ops.len());
                ops.push(CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags: next_tags,
                    owner: preserve_node_owner(&task, &caller),
                    body,
                });
                ops.extend(ledger_ops);
                match ctx.store.commit_as(&caller, &pre, &ops) {
                    Ok(_) => {
                        for ev in stop_events {
                            let _ = ev.emit(ctx.store, &caller);
                        }
                        release_task_lock_in_store(ctx.store, &caller, &task.id);
                        return Ok(Some(StopLatchResult {
                            task_id: task.id,
                            already_in_state: false,
                            parked_task: true,
                            detached: detached.or(actor_detached),
                            run_stage_cleanup,
                            self_live,
                        }));
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(WorkerLifecycleError::Store(err.to_string())),
                }
            }
            PoolBinding::TaskReview | PoolBinding::Role | PoolBinding::GoalShepherd => {
                check_non_claim_eligibility(WorkerLifecycleAction::Stop, bare, &bound, self_live)?;
                let Some(sk) = bound.slot_key else {
                    return Ok(Some(StopLatchResult {
                        task_id: task.id,
                        already_in_state: !self_live,
                        parked_task: false,
                        detached: actor_detached,
                        run_stage_cleanup: false,
                        self_live,
                    }));
                };
                let already = !self_live
                    && match_slot.is_some_and(|s| s.parked && !s.active && !s.pending_resume);
                if already {
                    return Ok(Some(StopLatchResult {
                        task_id: task.id,
                        already_in_state: true,
                        parked_task: false,
                        detached: None,
                        run_stage_cleanup: false,
                        self_live,
                    }));
                }
                let mut detached = None;
                let mut stop_event = None;
                if let Some(rec) = ledger.tasks.get_mut(&task.id) {
                    if let Some(mut slot) = rec.role_slots.remove(&sk) {
                        refresh_slot_tape_in_dir(&mut slot, state_dir.as_deref(), ctx.default_scheme);
                        let (d, ev) = mark_slot_stopped(
                            &mut slot,
                            (PoolScope::Task, &task.id),
                            &mut rec.runs,
                            &mut ledger.latest_runs,
                            reason_text,
                            now_ms,
                        );
                        detached = d;
                        stop_event = ev;
                        rec.role_slots.insert(sk, slot);
                    }
                }
                let ops =
                    build_dispatch_ledger_commit_ops(ctx.store, &caller, &sid, &ledger)
                        .map_err(WorkerLifecycleError::Store)?;
                let mut pre = Vec::new();
                if let Some(v) = ledger_ver {
                    pre.push(Precondition::NodeVersion { id: sid.clone(), expected: v });
                }
                match ctx.store.commit_as(&caller, &pre, &ops) {
                    Ok(_) => {
                        if let Some(ev) = stop_event {
                            let _ = ev.emit(ctx.store, &caller);
                        }
                        return Ok(Some(StopLatchResult {
                            task_id: task.id,
                            already_in_state: false,
                            parked_task: false,
                            detached: detached.or(actor_detached),
                            run_stage_cleanup: false,
                            self_live,
                        }));
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(WorkerLifecycleError::Store(err.to_string())),
                }
            }
        }
    }
    Err(WorkerLifecycleError::Conflict(format!(
        "concurrent update while stopping worker '{bare}'; retry"
    )))
}

pub(super) async fn stop_dispatched_worker(
    ctx: &WorkerLifecycleCtx<'_>,
    principal: &str,
    requested_by: &str,
    reason: Option<&str>,
) -> Result<WorkerLifecycleOutcome, WorkerLifecycleError> {
    let bare = strip_agent_prefix(principal).trim().to_string();
    if bare.is_empty() {
        return Err(WorkerLifecycleError::NotFound("agent not found".into()));
    }
    let reason_text = opt_trimmed_str(reason)
        .map(str::to_string)
        .unwrap_or_else(|| format!("Stopped by {requested_by}"));
    let Some(latched) = latch_task_worker_stop(ctx, &bare, &reason_text)? else {
        return Ok(WorkerLifecycleOutcome {
            principal: bare,
            action: WorkerLifecycleAction::Stop,
            handled_as_task_worker: false,
            task_id: None,
            resume_stage: None,
            already_in_state: false,
            pause: DispatchPauseNotice::default(),
        });
    };

    // Latch `manually_stopped` before stopping so a concurrent sweep/heartbeat cannot respawn or
    // clear `offline` while the child drains.
    set_actor_manually_stopped_flag(ctx.store, &bare, true);

    if !latched.already_in_state || latched.self_live {
        ctx.spawn
            .tool_stop(AgentStopArgs {
                principal: bare.clone(),
                delete: Some(false),
                reason: Some(STOP_REASON_SUPERVISOR_CONTROL.into()),
            })
            .await
            .map_err(WorkerLifecycleError::Store)?;
        if let Some((pid, trace_id)) = latched.detached {
            let grace = ctx.spawn.config().stop_grace;
            let _ = tokio::task::spawn_blocking(move || {
                if is_live_detached_pool_child_pid(pid, Some(&trace_id))
                    || is_live_pool_child_pid(pid, Some(&trace_id))
                {
                    terminate_pool_child_pid(pid, &trace_id, grace);
                }
            })
            .await;
        }
        set_actor_manually_stopped_flag(ctx.store, &bare, true);
        if actor_get(ctx.store, &bare).ok().flatten().is_some_and(|a| !a.offline) {
            mark_actor_offline(ctx.store, &bare);
        }
        // Re-check the slot's tape after shutdown in case the child flushed it while exiting.
        let state_dir = ctx.spawn.config().state_dir;
        let caller = Caller::new(ctx.dispatcher_principal);
        let _lg = lock_or_recover(ctx.ledger_lock);
        if let Ok((sid, mut ledger, ledger_ver)) = load_ledger_with_version(ctx.store, &caller) {
            let before = ledger.clone();
            if let Some(rec) = ledger.tasks.get_mut(&latched.task_id) {
                for slot in rec.role_slots.values_mut() {
                    if strip_agent_prefix(&slot.principal) == bare {
                        refresh_slot_tape_in_dir(slot, state_dir.as_deref(), ctx.default_scheme);
                    }
                }
            }
            if ledger != before {
                let _ = save_dispatch_ledger_in_store(
                    ctx.store,
                    &caller,
                    &sid,
                    &ledger,
                    ledger_ver,
                );
            }
        }
    } else if actor_get(ctx.store, &bare).ok().flatten().is_some_and(|a| !a.offline) {
        mark_actor_offline(ctx.store, &bare);
    }

    if latched.parked_task && latched.run_stage_cleanup {
        TaskDispatcher::execute_stage_cleanups(
            ctx.stage_cleanup_cmd.to_vec(),
            vec![latched.task_id.clone()],
            ctx.stage_cleanup_timeout,
            ctx.background_cleanup,
        )
        .await;
    }

    Ok(WorkerLifecycleOutcome {
        principal: bare,
        action: WorkerLifecycleAction::Stop,
        handled_as_task_worker: true,
        task_id: Some(latched.task_id),
        resume_stage: None,
        already_in_state: latched.already_in_state,
        pause: DispatchPauseNotice::default(),
    })
}

fn sync_checkpoint_into_slot(
    spawn: &SpawnHandle,
    state_dir: Option<&Path>,
    default_scheme: &str,
    task_id: &str,
    slot: &mut RoleSlotState,
    rec: &mut TaskDispatchRecord,
) -> bool {
    let Some(path) = state_dir.and_then(|sd| checkpoint_path_for_principal(sd, &slot.principal))
    else {
        return false;
    };
    let CheckpointLoad::Valid(ckpt) = load_matching_checkpoint(
        &path,
        CheckpointExpectation {
            principal: &slot.principal,
            role: &slot.role,
            scope_id: task_id,
            trace_id: slot.trace_id.as_deref(),
        },
    ) else {
        return false;
    };
    let scheme = slot.scheme.as_deref().unwrap_or(default_scheme);
    if is_local_tape_scheme(scheme) {
        if let (Some(sd), Some(tp)) = (state_dir, ckpt.tape_path.as_deref()) {
            if is_tape_path_within_principal_state(sd, &slot.principal, Path::new(tp)) {
                slot.tape_path = Some(tp.to_string());
            }
        }
    }
    if slot.session_id.is_none() {
        slot.session_id = ckpt.session_id.clone();
    }
    if rec.submitted_cl.is_none() && rec.pending_cl.is_none() {
        if let Some(ref cl) = ckpt.pending_cl {
            rec.pending_cl = Some(cl.clone());
        }
    }
    let valid_cwd = ckpt.cwd.as_deref().filter(|p| {
        let path = Path::new(p);
        path.is_dir() && spawn.allows_child_cwd(path)
    });
    if rec.last_workspace_path.is_none() && (ckpt.workspace_id.is_some() || valid_cwd.is_some()) {
        rec.record_workspace(ckpt.workspace_id.as_deref(), valid_cwd);
    }
    true
}

pub(super) async fn resume_dispatched_worker(
    ctx: &WorkerLifecycleCtx<'_>,
    principal: &str,
) -> Result<WorkerLifecycleOutcome, WorkerLifecycleError> {
    let bare = strip_agent_prefix(principal).trim().to_string();
    if bare.is_empty() {
        return Err(WorkerLifecycleError::NotFound("agent not found".into()));
    }
    let caller = Caller::new(ctx.dispatcher_principal);
    let state_dir = ctx.spawn.config().state_dir;
    let now_ms = now_epoch_ms();
    let (outcome, clear_principals) = {
        let _lg = lock_or_recover(ctx.ledger_lock);
        let mut done = None;
        for _ in 0..LIFECYCLE_CAS_RETRIES {
            let actor = actor_get(ctx.store, &bare).map_err(WorkerLifecycleError::Store)?;
            let actor_stopped = actor.as_ref().is_some_and(is_actor_manually_stopped);
            let (sid, mut ledger, ledger_ver) =
                load_ledger_with_version(ctx.store, &caller).map_err(WorkerLifecycleError::Store)?;
            let Some(bound) = resolve_bound_task_worker(ctx.store, &bare, actor.as_ref(), &ledger)
                .map_err(WorkerLifecycleError::Store)?
            else {
                return Ok(WorkerLifecycleOutcome {
                    principal: bare,
                    action: WorkerLifecycleAction::Resume,
                    handled_as_task_worker: false,
                    task_id: None,
                    resume_stage: None,
                    already_in_state: false,
                    pause: DispatchPauseNotice::default(),
                });
            };
            let task = bound.task.clone();
            let pause = build_pause_notice(ctx.store, &caller.principal, &ledger, Some(&task))
                .map_err(WorkerLifecycleError::Store)?;
            let rec_ref = ledger.tasks.get(&task.id);
            let match_slot = bound
                .slot_key
                .as_deref()
                .and_then(|k| rec_ref.and_then(|r| r.role_slots.get(k)));
            let self_live = is_principal_live_for_slot(ctx.store, ctx.spawn, &bare, match_slot);

            match bound.binding {
                PoolBinding::TaskClaim => {
                    let canary_cl =
                        check_claim_resume_eligibility(&bare, &task, rec_ref, actor_stopped)?;
                    if let Some(other) =
                        find_live_other_claim_worker(ctx.store, ctx.spawn, &task, rec_ref, &bare)
                    {
                        return Err(WorkerLifecycleError::Conflict(format!(
                            "cannot resume worker '{bare}': task '{}' already has active worker '{other}'",
                            task.id
                        )));
                    }
                    let resume_stage =
                        if canary_cl.is_some() { "canary" } else { "dispatch" }.to_string();
                    let cur_status =
                        status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
                    let was_parked = task_has_park_marker(&task, rec_ref);
                    if self_live && !was_parked {
                        done = Some((
                            WorkerLifecycleOutcome {
                                principal: bare.clone(),
                                action: WorkerLifecycleAction::Resume,
                                handled_as_task_worker: true,
                                task_id: Some(task.id),
                                resume_stage: Some(resume_stage),
                                already_in_state: true,
                                pause,
                            },
                            vec![bare.clone()],
                        ));
                        break;
                    }
                    let has_backoff_or_failures = rec_ref.is_some_and(|r| {
                        r.consecutive_failures > 0
                            || r.canary_failures > 0
                            || r.next_retry_at_ms.is_some()
                            || r.role_slots.values().any(|s| {
                                s.binding == PoolBinding::TaskClaim
                                    && (s.consecutive_failures > 0 || s.next_retry_at_ms.is_some())
                            })
                    });
                    let already_queued = !self_live
                        && !was_parked
                        && !actor_stopped
                        && !has_backoff_or_failures
                        && canary_cl.is_none()
                        && (cur_status == "todo"
                            || (cur_status == "in_progress"
                                && (task_needs_redispatch(&task.body)
                                    || is_pending_claim_resume(
                                        &task.id,
                                        &HashSet::new(),
                                        &ledger,
                                    ))));
                    if already_queued {
                        done = Some((
                            WorkerLifecycleOutcome {
                                principal: bare.clone(),
                                action: WorkerLifecycleAction::Resume,
                                handled_as_task_worker: true,
                                task_id: Some(task.id),
                                resume_stage: Some(resume_stage),
                                already_in_state: true,
                                pause,
                            },
                            vec![bare.clone()],
                        ));
                        break;
                    }

                    let was_user_stopped = is_task_user_stopped(&task) || actor_stopped;
                    let mut to_clear = vec![bare.clone()];
                    let mut resumed_slot_principal: Option<String> = None;
                    let mut resume_stop_events: Vec<RoleSlotTerminalEvent> = Vec::new();
                    let (carry_ws_id, carry_ws_path, carry_pending_cl);
                    {
                        let rec = ledger.tasks.entry(task.id.clone()).or_default();
                        rec.sync_from_task_body(&task.body);
                        rec.observe_circuit_reset(&task.body);
                        rec.parked = false;
                        rec.consecutive_failures = 0;
                        rec.canary_failures = 0;
                        rec.next_retry_at_ms = None;
                        rec.stage_cleaned = false;
                        if let Some(sub_cl) = canary_cl {
                            rec.submitted_cl = Some(sub_cl);
                            rec.pending_cl = None;
                            rec.last_error = None;
                        }
                        let claim_keys: Vec<String> = rec
                            .role_slots
                            .iter()
                            .filter(|(_, s)| s.binding == PoolBinding::TaskClaim)
                            .map(|(k, _)| k.clone())
                            .collect();
                        let primary_key = bound
                            .slot_key
                            .clone()
                            .filter(|k| claim_keys.contains(k))
                            .or_else(|| claim_keys.first().cloned());
                        for k in claim_keys {
                            let Some(mut slot) = rec.role_slots.remove(&k) else { continue };
                            slot.parked = false;
                            slot.consecutive_failures = 0;
                            slot.consecutive_checkpoint_resumes = 0;
                            slot.next_retry_at_ms = None;
                            let sp = strip_agent_prefix(&slot.principal).to_string();
                            if !sp.is_empty() && !to_clear.contains(&sp) {
                                to_clear.push(sp.clone());
                            }
                            if canary_cl.is_none() && !self_live && primary_key.as_ref() == Some(&k)
                            {
                                refresh_slot_tape_in_dir(
                                    &mut slot,
                                    state_dir.as_deref(),
                                    ctx.default_scheme,
                                );
                                let has_ckpt = sync_checkpoint_into_slot(
                                    ctx.spawn,
                                    state_dir.as_deref(),
                                    ctx.default_scheme,
                                    &task.id,
                                    &mut slot,
                                    rec,
                                );
                                let has_tape = slot
                                    .tape_path
                                    .as_deref()
                                    .is_some_and(|p| is_non_empty_file(Path::new(p)));
                                let overflow = slot
                                    .last_error
                                    .as_deref()
                                    .is_some_and(is_context_overflow_error);
                                let can_resume_same = slot.lifecycle == RoleLifecycle::Scoped
                                    && !overflow
                                    && (was_user_stopped
                                        || matches!(
                                            slot.last_outcome,
                                            Some(RunOutcome::Interrupted | RunOutcome::HandedOff)
                                        )
                                        || has_ckpt
                                        || has_tape);
                                let was_active = slot.active;
                                slot.active = false;
                                slot.pid = None;
                                slot.awaiting_tool_access = false;
                                if can_resume_same {
                                    slot.retired = false;
                                    slot.resumable = true;
                                    slot.pending_resume = true;
                                    if was_user_stopped
                                        || has_ckpt
                                        || slot.last_outcome != Some(RunOutcome::HandedOff)
                                    {
                                        slot.last_outcome = Some(RunOutcome::Interrupted);
                                    }
                                    resumed_slot_principal = Some(slot.principal.clone());
                                } else {
                                    slot.resumable = false;
                                    slot.pending_resume = false;
                                    if was_active {
                                        slot.last_outcome = Some(RunOutcome::Interrupted);
                                    }
                                }
                                if was_active {
                                    let exit_outcome =
                                        slot.last_outcome.unwrap_or(RunOutcome::Interrupted);
                                    if let Some(ev) = finalize_role_slot_run(
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        RoleSlotExit {
                                            slot: &slot,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task.id,
                                            outcome: exit_outcome,
                                            summary: Some("resumed_by_operator".into()),
                                            now_ms,
                                        },
                                    ) {
                                        resume_stop_events.push(ev);
                                    }
                                }
                            } else if self_live && primary_key.as_ref() == Some(&k) {
                                slot.active = true;
                                slot.pending_resume = false;
                            }
                            rec.role_slots.insert(k, slot);
                        }
                        carry_ws_id = rec.last_workspace_id.clone();
                        carry_ws_path = rec.last_workspace_path.clone();
                        carry_pending_cl = if canary_cl.is_some()
                            || task_is_terminal_done_resolved(&task.body)
                        {
                            None
                        } else {
                            rec.pending_cl.clone()
                        };
                    }

                    let next_status = if canary_cl.is_some() {
                        "approved"
                    } else if self_live || resumed_slot_principal.is_some() {
                        "in_progress"
                    } else {
                        "todo"
                    };
                    let mut next_tags: Vec<String> = task
                        .tags
                        .iter()
                        .filter(|t| *t != TAG_PARKED && *t != TAG_CIRCUIT_OPEN)
                        .cloned()
                        .collect();
                    next_tags = replace_status_tag(&next_tags, next_status);
                    next_tags = normalize_tags(&next_tags).unwrap_or(next_tags);
                    let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("circuit_open");
                        obj.remove("parked_reason");
                        obj.remove("parked_stage");
                        obj.remove("needs_redispatch");
                        obj.remove("last_dispatch_deferred");
                        obj.remove("last_canary_deferred");
                        obj.remove("next_canary_retry_at_ms");
                        obj.insert("status".into(), json!(next_status));
                        obj.insert("consecutive_failures".into(), json!(0));
                        obj.insert("updated_at_ms".into(), json!(now_ms));
                        if let Some(ref ws_id) = carry_ws_id {
                            obj.entry("workspace_id").or_insert_with(|| json!(ws_id));
                        }
                        if let Some(ref ws_path) = carry_ws_path {
                            obj.entry("workspace_path").or_insert_with(|| json!(ws_path));
                        }
                        if let Some(sub_cl) = canary_cl {
                            obj.remove("pending_change");
                            obj.remove("pending_cl");
                            obj.remove("submitted_cl");
                            obj.remove("last_canary_error");
                            obj.insert("submitted_change".into(), json!(sub_cl));
                            obj.insert("cl_verified".into(), json!(true));
                            obj.insert("canary_failures".into(), json!(0));
                        } else {
                            if obj.contains_key("canary_failures") {
                                obj.insert("canary_failures".into(), json!(0));
                            }
                            if let Some(ref cl) = carry_pending_cl {
                                set_canonical_pending_change(obj, cl);
                            }
                            if let Some(ref sp) = resumed_slot_principal {
                                obj.insert("auto_dispatched".into(), json!(true));
                                obj.insert("dispatched_worker".into(), json!(sp));
                            } else if !self_live {
                                obj.remove("dispatched_worker");
                            }
                        }
                    }
                    let ledger_ops =
                        build_dispatch_ledger_commit_ops(ctx.store, &caller, &sid, &ledger)
                            .map_err(WorkerLifecycleError::Store)?;
                    let mut pre = vec![Precondition::NodeVersion {
                        id: task.id.clone(),
                        expected: task.version,
                    }];
                    if let Some(v) = ledger_ver {
                        pre.push(Precondition::NodeVersion { id: sid.clone(), expected: v });
                    }
                    let mut ops = Vec::with_capacity(1 + ledger_ops.len());
                    ops.push(CommitOp::PutNode {
                        id: Some(task.id.clone()),
                        tags: next_tags,
                        owner: preserve_node_owner(&task, &caller),
                        body,
                    });
                    ops.extend(ledger_ops);
                    match ctx.store.commit_as(&caller, &pre, &ops) {
                        Ok(_) => {
                            for ev in resume_stop_events {
                                let _ = ev.emit(ctx.store, &caller);
                            }
                            if !self_live && canary_cl.is_none() {
                                release_task_lock_in_store(ctx.store, &caller, &task.id);
                            }
                            done = Some((
                                WorkerLifecycleOutcome {
                                    principal: bare.clone(),
                                    action: WorkerLifecycleAction::Resume,
                                    handled_as_task_worker: true,
                                    task_id: Some(task.id),
                                    resume_stage: Some(resume_stage),
                                    already_in_state: false,
                                    pause,
                                },
                                to_clear,
                            ));
                            break;
                        }
                        Err(CommitError::PreconditionFailed(_)) => continue,
                        Err(err) => return Err(WorkerLifecycleError::Store(err.to_string())),
                    }
                }
                PoolBinding::TaskReview | PoolBinding::Role | PoolBinding::GoalShepherd => {
                    check_non_claim_eligibility(
                        WorkerLifecycleAction::Resume,
                        &bare,
                        &bound,
                        self_live,
                    )?;
                    let Some(sk) = bound.slot_key else {
                        return Ok(WorkerLifecycleOutcome {
                            principal: bare,
                            action: WorkerLifecycleAction::Resume,
                            handled_as_task_worker: false,
                            task_id: Some(task.id),
                            resume_stage: Some("dispatch".into()),
                            already_in_state: false,
                            pause,
                        });
                    };
                    let already = match_slot.is_some_and(|s| {
                        !s.parked
                            && s.consecutive_failures == 0
                            && s.next_retry_at_ms.is_none()
                            && (self_live || s.pending_resume)
                    }) && !actor_stopped;
                    if already {
                        done = Some((
                            WorkerLifecycleOutcome {
                                principal: bare.clone(),
                                action: WorkerLifecycleAction::Resume,
                                handled_as_task_worker: true,
                                task_id: Some(task.id),
                                resume_stage: Some("dispatch".into()),
                                already_in_state: true,
                                pause,
                            },
                            vec![bare.clone()],
                        ));
                        break;
                    }
                    let mut resume_stop_event = None;
                    if let Some(rec) = ledger.tasks.get_mut(&task.id) {
                        if let Some(mut slot) = rec.role_slots.remove(&sk) {
                            slot.parked = false;
                            slot.consecutive_failures = 0;
                            slot.consecutive_checkpoint_resumes = 0;
                            slot.next_retry_at_ms = None;
                            if !self_live {
                                let was_active = slot.active;
                                refresh_slot_tape_in_dir(
                                    &mut slot,
                                    state_dir.as_deref(),
                                    ctx.default_scheme,
                                );
                                let has_ckpt = sync_checkpoint_into_slot(
                                    ctx.spawn,
                                    state_dir.as_deref(),
                                    ctx.default_scheme,
                                    &task.id,
                                    &mut slot,
                                    rec,
                                );
                                slot.active = false;
                                slot.pid = None;
                                slot.retired = false;
                                slot.awaiting_tool_access = false;
                                slot.pending_resume = true;
                                if slot.lifecycle == RoleLifecycle::Scoped
                                    && (has_ckpt
                                        || slot.last_outcome == Some(RunOutcome::Interrupted)
                                        || slot.resumable)
                                {
                                    slot.resumable = true;
                                }
                                if was_active {
                                    slot.last_outcome = Some(RunOutcome::Interrupted);
                                    resume_stop_event = finalize_role_slot_run(
                                        &mut rec.runs,
                                        &mut ledger.latest_runs,
                                        RoleSlotExit {
                                            slot: &slot,
                                            scope_kind: PoolScope::Task,
                                            scope_id: &task.id,
                                            outcome: RunOutcome::Interrupted,
                                            summary: Some("resumed_by_operator".into()),
                                            now_ms,
                                        },
                                    );
                                }
                            }
                            rec.role_slots.insert(sk, slot);
                        }
                    }
                    let ops =
                        build_dispatch_ledger_commit_ops(ctx.store, &caller, &sid, &ledger)
                            .map_err(WorkerLifecycleError::Store)?;
                    let mut pre = Vec::new();
                    if let Some(v) = ledger_ver {
                        pre.push(Precondition::NodeVersion { id: sid.clone(), expected: v });
                    }
                    match ctx.store.commit_as(&caller, &pre, &ops) {
                        Ok(_) => {
                            if let Some(ev) = resume_stop_event {
                                let _ = ev.emit(ctx.store, &caller);
                            }
                            done = Some((
                                WorkerLifecycleOutcome {
                                    principal: bare.clone(),
                                    action: WorkerLifecycleAction::Resume,
                                    handled_as_task_worker: true,
                                    task_id: Some(task.id),
                                    resume_stage: Some("dispatch".into()),
                                    already_in_state: false,
                                    pause,
                                },
                                vec![bare.clone()],
                            ));
                            break;
                        }
                        Err(CommitError::PreconditionFailed(_)) => continue,
                        Err(err) => return Err(WorkerLifecycleError::Store(err.to_string())),
                    }
                }
            }
        }
        let (outcome, clear_principals) = done.ok_or_else(|| {
            WorkerLifecycleError::Conflict(format!(
                "concurrent update while resuming worker '{bare}'; retry"
            ))
        })?;
        for p in &clear_principals {
            ctx.spawn.clear_last_exit(p);
            set_actor_manually_stopped_flag(ctx.store, p, false);
            advance_cursor_past_shutdown(ctx.store, p);
        }
        (outcome, clear_principals)
    };
    let _ = clear_principals;
    ctx.wake.notify_one();
    Ok(outcome)
}

impl ActorBridge {
    pub(super) fn spawn_task_dispatcher_loop(
        &self,
        td_cfg: TaskDispatchConfig,
        stop: CancellationToken,
    ) {
        let st = self.cfg.store.clone();
        let sh = self.cfg.spawn.clone();
        let cfg_path = self.cfg.config_path.clone().or_else(|| sh.config().config_path);
        let ledger_lock = self.dispatch_ledger_lock.clone();
        let bg_wake = self.dispatch_wake.clone();
        tokio::spawn(async move {
            let dispatcher = match TaskDispatcher::new(st, sh, td_cfg) {
                Ok(d) => d
                    .with_config_path(cfg_path)
                    .with_shared_dispatch_sync(ledger_lock, bg_wake),
                Err(err) => {
                    eprintln!("[task_dispatch] failed to initialize TaskDispatcher: {err}");
                    return;
                }
            };
            dispatcher.run_loop(stop).await;
        });
    }
}

#[cfg(test)]
mod step_budget_retry_tests {
    use super::*;

    #[test]
    fn worker_prompt_adds_step_budget_recovery_only_on_budget_exhaustion() {
        let task = Node {
            id: "task-256".into(),
            version: 1,
            tags: vec!["task".into(), "status:todo".into()],
            owner: "agent:lead".into(),
            body: json!({"title": "Diff Mode M2a-1", "description": "Align wire schema"}),
            updated_at: 1,
            deleted: false,
        };
        for err in [
            "[turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
            "[compaction thrash guard tripped: 3 compaction(s) without write progress in turn 1 (limit 3)]",
        ] {
            let prompt = format_worker_prompt(
                &task,
                "worker-task-256-a2",
                &["plugins/diff/**".into()],
                true,
                &RetryContext {
                    attempt: 2,
                    pending_cl: None,
                    workspace_id: Some("imp_dev-task-256-a1"),
                    workspace_path: Some("/tmp/imp_dev-task-256-a1"),
                    reused_workspace: true,
                    last_error: Some(err),
                },
            );
            assert!(prompt.contains("Step-budget recovery:"), "{prompt}");
        }
        let non_budget = format_worker_prompt(
            &task,
            "worker-task-256-a2",
            &["plugins/diff/**".into()],
            true,
            &RetryContext {
                attempt: 2,
                pending_cl: None,
                workspace_id: None,
                workspace_path: None,
                reused_workspace: false,
                last_error: Some("build exited 101"),
            },
        );
        assert!(!non_budget.contains("Step-budget recovery:"), "{non_budget}");
    }
}

#[cfg(test)]
mod rpc_perf_tests {
    use super::*;
    use crate::spawn::{Spawn, SpawnConfig};
    use impromptu_store::{
        in_memory_store, CommitResult, NodePutReq, PublishHub, StoreBackend, TableSchema,
        TableSpec,
    };
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct ReadCounts {
        events_since: AtomicUsize,
        head_seq: AtomicUsize,
        snapshots: AtomicUsize,
        nodes: AtomicUsize,
        head_offset: AtomicU64,
        fail_snapshots: AtomicBool,
        remote_rpc: AtomicBool,
        fail_node_id: Mutex<Option<String>>,
        seen_since: Mutex<Vec<u64>>,
    }

    struct CountingBackend {
        inner: Arc<dyn StoreBackend>,
        counts: Arc<ReadCounts>,
    }

    impl StoreBackend for CountingBackend {
        fn is_remote_rpc(&self) -> bool {
            self.counts.remote_rpc.load(Ordering::Relaxed)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::EventsSince { since_seq, .. } => {
                    self.counts.events_since.fetch_add(1, Ordering::Relaxed);
                    self.counts.seen_since.lock().unwrap().push(*since_seq);
                }
                StoreRead::HeadSeq => {
                    self.counts.head_seq.fetch_add(1, Ordering::Relaxed);
                    let res = self.inner.read(req)?;
                    if let StoreReadResult::HeadSeq(h) = res {
                        return Ok(StoreReadResult::HeadSeq(
                            h + self.counts.head_offset.load(Ordering::Relaxed),
                        ));
                    }
                    return Ok(res);
                }
                StoreRead::Snapshot { .. } => {
                    self.counts.snapshots.fetch_add(1, Ordering::Relaxed);
                    if self.counts.fail_snapshots.load(Ordering::Relaxed) {
                        return Err("injected snapshot error".into());
                    }
                }
                StoreRead::Node { id } => {
                    self.counts.nodes.fetch_add(1, Ordering::Relaxed);
                    if self.counts.fail_node_id.lock().unwrap().as_deref() == Some(id.as_str()) {
                        return Err(format!("injected node error for {id}"));
                    }
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn counting_store() -> (Store, Arc<ReadCounts>) {
        let base = in_memory_store();
        let counts = Arc::new(ReadCounts::default());
        let store = Store::from_backend(Arc::new(CountingBackend {
            inner: Arc::clone(base.backend()),
            counts: Arc::clone(&counts),
        }));
        (store, counts)
    }

    fn make_dispatcher(store: Store) -> TaskDispatcher {
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            ..SpawnConfig::default()
        });
        TaskDispatcher::new(
            store,
            spawn.handle(),
            TaskDispatchConfig {
                enabled: false,
                poll_interval_secs: 60,
                ..TaskDispatchConfig::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn reconcile_event_cache_is_lazy_and_memoizes_windows() {
        let (store, counts) = counting_store();
        let caller = Caller::new("lead");
        for i in 0..5 {
            store.emit_event(&caller, "test.ev", &format!("task-{i}"), None).unwrap();
        }
        let dispatcher = make_dispatcher(store);
        counts.events_since.store(0, Ordering::Relaxed);
        counts.head_seq.store(0, Ordering::Relaxed);
        counts.seen_since.lock().unwrap().clear();

        // Constructing the cache performs zero Store reads on steady-state sweeps.
        let mut cache = ReconcileEventCache::new(&dispatcher, Some(0));
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 0);
        assert_eq!(counts.head_seq.load(Ordering::Relaxed), 0);

        // Recent `min_seq` loads `shared` once and reuses it for later cursors.
        let len0 = cache.with_events_since(0, |p, t, trunc| {
            assert!(!trunc && t.is_empty());
            p.len()
        });
        assert_eq!(len0, 5);
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 1);
        let len2 = cache.with_events_since(2, |p, _, trunc| {
            assert!(!trunc);
            p.len()
        });
        assert_eq!(len2, 5);
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 1);

        // Stale `min_seq` (> MAX_RECONCILE_EVENTS behind head) is never eagerly scanned when
        // querying a tail or middle slot, and repeated middle-slot lookups are memoized.
        counts.head_offset.store(20_000, Ordering::Relaxed);
        counts.events_since.store(0, Ordering::Relaxed);
        counts.seen_since.lock().unwrap().clear();
        let mut stale_cache = ReconcileEventCache::new(&dispatcher, Some(0));
        stale_cache.with_events_since(20_000, |_, _, _| ());
        stale_cache.with_events_since(20_001, |_, _, _| ());
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 1);
        stale_cache.with_events_since(2, |p, _, _| assert_eq!(p.len(), 3));
        stale_cache.with_events_since(2, |p, _, _| assert_eq!(p.len(), 3));
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 2);
        let seen = counts.seen_since.lock().unwrap().clone();
        assert!(!seen.contains(&0), "stale min_seq=0 must not be scanned: {seen:?}");
    }

    #[test]
    fn fetch_nodes_batched_chunks_at_max_snapshot_reads_and_falls_back_on_error() {
        let (store, counts) = counting_store();
        let caller = Caller::new("human:owner");
        let mut ids = Vec::new();
        for i in 0..150 {
            let id = format!("task-batch-{i:03}");
            if i % 2 == 0 {
                store
                    .node_put(
                        &caller,
                        NodePutReq {
                            id: Some(id.clone()),
                            tags: vec!["task".into()],
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            ids.push(id);
        }
        counts.snapshots.store(0, Ordering::Relaxed);
        counts.nodes.store(0, Ordering::Relaxed);

        let fetched = fetch_nodes_batched(&store, &ids).unwrap();
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 150usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(fetched.len(), 150);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(fetched.get(id).unwrap().is_some(), i % 2 == 0, "{id}");
        }

        counts.fail_snapshots.store(true, Ordering::Relaxed);
        *counts.fail_node_id.lock().unwrap() = Some("task-batch-002".into());
        let subset = vec!["task-batch-000".into(), "task-batch-001".into(), "task-batch-002".into()];
        let best = fetch_nodes_batched_best_effort(&store, &subset);
        assert!(best.get("task-batch-000").unwrap().as_ref().unwrap().is_some());
        assert!(best.get("task-batch-001").unwrap().as_ref().unwrap().is_none());
        assert!(best.get("task-batch-002").unwrap().is_err());
    }

    #[tokio::test]
    async fn wait_for_store_wake_wakes_on_advance_ignores_stale_and_clears_closed_sub() {
        let hub = PublishHub::default();
        let mut sub = Some(hub.subscribe(&[], true));

        // Stale notification (head_seq <= cursor) must not wake before fallback.
        let stale_ev = StoreEvent {
            seq: 5,
            kind: "test.stale".into(),
            actor: "lead".into(),
            target: "task-1".into(),
            payload: Value::Null,
            created_at: 0,
            client_op_id: None,
        };
        hub.notify_events(5, &[stale_ev]);
        let t0 = tokio::time::Instant::now();
        wait_for_store_wake(&mut sub, 5, Duration::from_millis(60)).await;
        assert!(t0.elapsed() >= Duration::from_millis(50));
        assert!(sub.is_some());

        // Advancing notification wakes immediately without waiting for the 5s fallback.
        let t1 = tokio::time::Instant::now();
        let ev = StoreEvent {
            seq: 6,
            kind: "test.wake".into(),
            actor: "lead".into(),
            target: "task-1".into(),
            payload: Value::Null,
            created_at: 0,
            client_op_id: None,
        };
        hub.notify_events(6, &[ev]);
        wait_for_store_wake(&mut sub, 5, Duration::from_secs(5)).await;
        assert!(t1.elapsed() < Duration::from_secs(1));
        assert!(sub.is_some());

        // Closing the hub clears `sub` to `None` so callers never busy-spin.
        hub.close();
        let t2 = tokio::time::Instant::now();
        wait_for_store_wake(&mut sub, 6, Duration::from_secs(5)).await;
        assert!(t2.elapsed() < Duration::from_secs(1));
        assert!(sub.is_none());

        let t3 = tokio::time::Instant::now();
        wait_for_store_wake(&mut sub, 6, Duration::from_millis(50)).await;
        assert!(t3.elapsed() >= Duration::from_millis(40));
    }

    #[tokio::test]
    async fn run_loop_remote_rpc_uses_subscription_instead_of_100ms_blind_poll() {
        let (store, counts) = counting_store();
        counts.remote_rpc.store(true, Ordering::Relaxed);
        let dispatcher = make_dispatcher(store.clone());
        counts.events_since.store(0, Ordering::Relaxed);

        let stop = CancellationToken::new();
        let stop_c = stop.clone();
        let handle = tokio::spawn(async move { dispatcher.run_loop(stop_c).await });

        let start_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while counts.events_since.load(Ordering::Relaxed) == 0
            && tokio::time::Instant::now() < start_deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(counts.events_since.load(Ordering::Relaxed), 1, "expected initial run_loop poll");

        tokio::time::sleep(Duration::from_millis(350)).await;
        let idle_polls = counts.events_since.load(Ordering::Relaxed);
        assert_eq!(idle_polls, 1, "idle remote-RPC run_loop must not blind-poll every 100ms");

        store.emit_event(&Caller::new("lead"), "test.ping", "task-1", None).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while counts.events_since.load(Ordering::Relaxed) <= idle_polls
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            counts.events_since.load(Ordering::Relaxed) > idle_polls,
            "store notification must wake run_loop before the 1s idle fallback"
        );

        stop.cancel();
        handle.await.unwrap();
    }
}
