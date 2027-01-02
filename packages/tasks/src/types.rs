//! Domain ontology, typed enums, constants, and structural helpers for `packages/tasks`.

use impromptu_core::state::{
    is_known_node_kind_tag, normalize_tag, validate_id, validate_non_empty, CommitOp,
    GraphSchemaRegistry, GraphSchemaSink, Node, Precondition, StoreEvent, OMITTED_ACTOR,
    TOPIC_TAG_PREFIX,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const PLUGIN_NAME: &str = "tasks";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const TASKS_BIN_NAME: &str = "impromptu-tasks";
pub const TASKS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub const TASK_DAG_NAME: &str = "task_dag";
pub const TASK_ORGANIZE_NAME: &str = "task_organize";
pub const TASK_FRESHNESS_NAME: &str = "task_freshness";

pub const TAG_TASK: &str = "task";
pub const TAG_TASK_CONTAINER: &str = "task:container";
pub const TAG_MANUAL: &str = "manual";
pub const TAG_PARKED: &str = "parked";
pub const TAG_CANCELLED: &str = "cancelled";
pub const TAG_CIRCUIT_OPEN: &str = "circuit-open";
pub const TAG_TRIAGE: &str = "triage";
pub const TAG_AUTO_GROUPED: &str = "auto_grouped";
pub const TAG_SUPERSEDED: &str = "superseded";
pub const TAG_TASK_PROPOSAL: &str = "task_proposal";
pub const TAG_TASK_ACTIVITY: &str = "task_activity";
pub const TAG_STATE: &str = "state";
pub const TAG_MESSAGE: &str = "message";
pub const TAG_BRANCH: &str = "branch";
pub const TAG_REVIEW: &str = "review";

pub const TAG_PREFIX_STATUS: &str = "status:";
pub const TAG_PREFIX_PRIORITY: &str = "priority:";
pub const TAG_PREFIX_CHANNEL: &str = "channel:";
pub const TAG_PREFIX_WL: &str = "wl:";
pub const TAG_PREFIX_WL_MODEL: &str = "wl:model:";
pub const TAG_PREFIX_AREA: &str = "area:";
pub const TAG_PREFIX_GOAL: &str = "goal:";

pub const EDGE_KIND_SUBTASK_OF: &str = "subtask_of";
pub const EDGE_KIND_CHILD_OF: &str = "child_of";
pub const EDGE_KIND_DEPENDS_ON: &str = "depends_on";
pub const EDGE_KIND_BLOCKS: &str = "blocks";
pub const EDGE_KIND_DERIVED_FROM: &str = "derived_from";
pub const EDGE_KIND_RELATES_TO: &str = "relates_to";
pub const EDGE_KIND_SUPERSEDED_BY: &str = "superseded_by";
pub const EDGE_KIND_ASSIGNED_TO: &str = "assigned_to";
pub const EDGE_KIND_REVIEW_BY: &str = "review_by";
pub const EDGE_KIND_APPROVES: &str = "approves";
pub const EDGE_KIND_REQUESTS_CHANGES: &str = "requests_changes";
pub const EDGE_KIND_WORKING_ON: &str = "working_on";
pub const EDGE_KIND_CLAIMS: &str = "claims";
pub const EDGE_KIND_ABOUT: &str = "about";
pub const EDGE_KIND_REPLIES_TO: &str = "replies_to";
/// Legacy pre-migration goal-step edge alias (canonical: [`EDGE_KIND_SUBTASK_OF`]).
pub const EDGE_KIND_STEP_OF: &str = crate::migrate::LEGACY_EDGE_STEP_OF;

pub const TASKS_SEQ_NODE_ID: &str = "tasks:seq";
/// Read-only legacy sequence watermark consulted during `tasks:seq` bootstrap (never written).
pub const LEGACY_SWARM_TASK_SEQ_NODE_ID: &str = "swarm:task_seq";
pub const TASKS_DAG_EPOCH_NODE_ID: &str = "tasks:dag_epoch";
pub const TASKS_MIGRATION_V1_NODE_ID: &str = "tasks:migration_v1";
pub const TAG_TASK_MIGRATION: &str = "task_migration";
pub const METHOD_TASKS_MIGRATE: &str = "tasks/migrate";

pub const MAX_TASK_DEPTH: usize = 8;
pub const MAX_TASK_TITLE_CHARS: usize = 160;
pub const MAX_TASK_SUMMARY_CHARS: usize = 1024;
pub const MAX_TASK_CHECKS: usize = 10;
pub const MAX_TASK_CHECK_CHARS: usize = 2_000;
pub const MAX_TASK_DESCRIPTION_CHARS: usize = 65_536;
pub const MAX_ACTIVE_FORM_CHARS: usize = 160;
pub const MAX_TASK_STEPS: usize = 20;
pub const MAX_TASK_STEP_CHARS: usize = 200;
/// 60-second grace window preventing non-`force` callers from clobbering a fresh self-claim.
pub const SELF_CLAIM_GRACE_MS: i64 = 60_000;
/// 10-minute inactivity threshold allowing `claim_if_unassigned=true` to steal from a stalled owner.
pub const STALLED_OWNER_STEAL_MS: i64 = 600_000;
pub const MAX_DECISION_HISTORY: usize = 20;
pub const MAX_GROUPING_EXCLUSIONS: usize = 32;
pub const MAX_FRONTIER_ITEMS: usize = 3;
pub const MAX_NODE_ID_BYTES: usize = 256;
pub const MAX_VERIFIED_RECEIPT_CHANGED_FILES: usize = 512;
pub const MAX_VERIFIED_RECEIPT_PATH_CHARS: usize = 512;
pub const MAX_EXTERNAL_HOLD_TARGET_CHARS: usize = 256;
pub const MAX_EXTERNAL_HOLD_REASON_CHARS: usize = MAX_TASK_SUMMARY_CHARS;
/// Maximum canonical `snoozed_until_ms` horizon ahead of `now_ms` (365 days, matching
/// `packages/swarm::MAX_BRIEF_SNOOZE_HORIZON_MS`).
pub const MAX_TASK_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;

/// Validates canonical `snoozed_until_ms` (positive epoch ms, `<= now_ms + 365d`) and
/// revision-fenced `dismissed_at_ms` / `dismissed_rev` (set or cleared together;
/// `dismissed_rev >= 1` and `<= prev_version + 1` when `prev_version` is known).
pub fn validate_task_snooze_dismiss(
    snoozed_until_ms: Option<i64>,
    dismissed_at_ms: Option<i64>,
    dismissed_rev: Option<u64>,
    prev_version: Option<u64>,
    now_ms: i64,
) -> Result<(), String> {
    if let Some(ts) = snoozed_until_ms {
        if ts <= 0 {
            return Err(format!("snoozed_until_ms must be positive, got {ts}"));
        }
        if now_ms > 0 {
            let max_ts = now_ms.saturating_add(MAX_TASK_SNOOZE_HORIZON_MS);
            if ts > max_ts {
                return Err(format!(
                    "snoozed_until_ms {ts} exceeds maximum 365-day horizon ({max_ts})"
                ));
            }
        }
    }
    if let Some(ts) = dismissed_at_ms {
        if ts <= 0 {
            return Err(format!("dismissed_at_ms must be positive, got {ts}"));
        }
    }
    if let Some(rev) = dismissed_rev {
        if rev == 0 {
            return Err("dismissed_rev must be >= 1".into());
        }
        if let Some(prev_v) = prev_version {
            let max_rev = prev_v.saturating_add(1);
            if rev > max_rev {
                return Err(format!(
                    "dismissed_rev {rev} cannot exceed next node version {max_rev}"
                ));
            }
        }
    }
    if dismissed_at_ms.is_some() != dismissed_rev.is_some() {
        return Err("dismissed_at_ms and dismissed_rev must be set or cleared together".into());
    }
    Ok(())
}

/// Returns `true` when a task's reversible `dismissed_at_ms` / `dismissed_rev` fence still
/// suppresses its attention notice (auto-resurfacing once `node.version > dismissed_rev` or
/// `stage_entered_ms > dismissed_at_ms`).
pub fn is_task_notice_dismissed(node: &Node) -> bool {
    let Some(at_ms) = node
        .body
        .get("dismissed_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
    else {
        return false;
    };
    let Some(rev) = node
        .body
        .get("dismissed_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r >= 1)
    else {
        return false;
    };
    if node.version > rev {
        return false;
    }
    node.body
        .get("stage_entered_ms")
        .and_then(Value::as_i64)
        .is_none_or(|s| s <= at_ms)
}

pub const EVENT_TASK_CREATED: &str = "task.created";
pub const EVENT_TASK_UPDATED: &str = "task.updated";
pub const EVENT_TASK_REVIEWED: &str = "task.reviewed";
pub const EVENT_TASK_APPROVED: &str = "task.approved";
pub const EVENT_TASK_UNBLOCKED: &str = "task.unblocked";
pub const EVENT_TASK_NEEDS_DECISION: &str = "task.needs_decision";
pub const EVENT_TASK_DECIDED: &str = "task.decided";
pub const EVENT_TASK_DONE: &str = "task.done";
pub const EVENT_TASK_REOPENED: &str = "task.reopened";
pub const EVENT_TASK_GROUPED: &str = "task.grouped";
pub const EVENT_TASK_PROPOSAL_CREATED: &str = "task.proposal_created";
pub const EVENT_TASK_FORCE_OVERRIDE: &str = "task.force_override";
pub const EVENT_TRACE_TASK_NUDGE: &str = "trace.task_nudge";
pub const EVENT_CRON_TICK: &str = "cron.tick";

const RESERVED_ID_PREFIXES: &[&str] = &["agent:", "human:", "state:", "channel:", "tool:"];

/// Unified 9-variant lifecycle status for both leaf and container tasks (`specs/tasks.md` §3.2).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Todo,
    InProgress,
    InReview,
    Approved,
    NeedsDecision,
    Blocked,
    Done,
    #[serde(alias = "canceled")]
    Cancelled,
    Archived,
}

impl TaskStatus {
    pub const ALL: [Self; 9] = [
        Self::Todo,
        Self::InProgress,
        Self::InReview,
        Self::Approved,
        Self::NeedsDecision,
        Self::Blocked,
        Self::Done,
        Self::Cancelled,
        Self::Archived,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::NeedsDecision => "needs_decision",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Archived => "archived",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::Todo => "status:todo",
            Self::InProgress => "status:in_progress",
            Self::InReview => "status:in_review",
            Self::Approved => "status:approved",
            Self::NeedsDecision => "status:needs_decision",
            Self::Blocked => "status:blocked",
            Self::Done => "status:done",
            Self::Cancelled => "status:cancelled",
            Self::Archived => "status:archived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Archived)
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::InProgress | Self::InReview | Self::Approved)
    }

    pub const fn requires_prerequisites_done(self) -> bool {
        matches!(self, Self::InProgress | Self::InReview | Self::Approved)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "todo" => Some(Self::Todo),
            "in_progress" => Some(Self::InProgress),
            "in_review" => Some(Self::InReview),
            "approved" => Some(Self::Approved),
            "needs_decision" => Some(Self::NeedsDecision),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockedKind {
    Dependency,
    External,
    Parked,
    Owner,
}

impl BlockedKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dependency => "dependency",
            Self::External => "external",
            Self::Parked => "parked",
            Self::Owner => "owner",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dependency" => Some(Self::Dependency),
            "external" => Some(Self::External),
            "parked" => Some(Self::Parked),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}

/// Four mutually exclusive, honest states explaining why a non-terminal task is not moving.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkHoldState {
    /// Normal DAG prerequisite sequencing (calm, never an error or circuit-breaker trip).
    WaitingOnDep,
    /// Intentional, non-expiring external hold (never counted in circuit breaker).
    HeldExternal,
    /// Waiting on a human decision (canonical decision node, open decision, or owner hold).
    AwaitingDecision,
    /// Parked after genuine repeated failures or an open circuit breaker.
    FailedParked,
}

impl WorkHoldState {
    pub const ALL: [Self; 4] = [
        Self::WaitingOnDep,
        Self::HeldExternal,
        Self::AwaitingDecision,
        Self::FailedParked,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitingOnDep => "waiting_on_dep",
            Self::HeldExternal => "held_external",
            Self::AwaitingDecision => "awaiting_decision",
            Self::FailedParked => "failed_parked",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "waiting_on_dep" => Some(Self::WaitingOnDep),
            "held_external" => Some(Self::HeldExternal),
            "awaiting_decision" => Some(Self::AwaitingDecision),
            "failed_parked" => Some(Self::FailedParked),
            _ => None,
        }
    }

    /// Returns `true` only for genuine failure parks that belong in `circuit_breaker`.
    pub const fn counts_in_circuit_breaker(self) -> bool {
        matches!(self, Self::FailedParked)
    }

    /// Returns `true` only when the hold represents an error state (never calm DAG sequencing
    /// or intentional external holds).
    pub const fn is_error(self) -> bool {
        matches!(self, Self::FailedParked)
    }
}

impl fmt::Display for WorkHoldState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Non-expiring intentional external hold persisted on `body.external_hold`
/// (replaces expiring `deferred_until_ms` snoozes for external waits).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalHold {
    /// External milestone, change, or dependency identifier being waited on.
    pub target: String,
    /// Plain-English reason explaining why the task is intentionally held.
    pub reason: String,
    /// Positive epoch-millisecond timestamp when the hold was set (auto-stamped from `now_ms`
    /// when omitted on create/update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at_ms: Option<i64>,
}

/// Validates and normalizes an [`ExternalHold`] fail-closed, stamping `set_at_ms` from `now_ms`
/// when omitted.
pub(crate) fn validate_external_hold(
    raw: &ExternalHold,
    now_ms: i64,
) -> Result<ExternalHold, String> {
    let target = clean_single_line(
        "external_hold.target",
        &raw.target,
        MAX_EXTERNAL_HOLD_TARGET_CHARS,
    )
    .map_err(|e| format!("Validation: {e}"))?;
    let reason = clean_single_line(
        "external_hold.reason",
        &raw.reason,
        MAX_EXTERNAL_HOLD_REASON_CHARS,
    )
    .map_err(|e| format!("Validation: {e}"))?;
    let set_at_ms = match raw.set_at_ms {
        Some(ts) if ts <= 0 => {
            return Err("Validation: external_hold.set_at_ms must be > 0".into());
        }
        Some(ts) => ts,
        None => {
            if now_ms <= 0 {
                return Err("Validation: external_hold.set_at_ms must be > 0".into());
            }
            now_ms
        }
    };
    Ok(ExternalHold { target, reason, set_at_ms: Some(set_at_ms) })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    #[default]
    Question,
    Choice,
    Approval,
    Escalation,
}

impl DecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Choice => "choice",
            Self::Approval => "approval",
            Self::Escalation => "escalation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskResolution {
    AlreadyShipped,
    NoCode,
    Duplicate,
    Wontfix,
    Cancelled,
    Superseded,
    Ungrouped,
    OrphanWrapper,
}

impl TaskResolution {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlreadyShipped => "already_shipped",
            Self::NoCode => "no_code",
            Self::Duplicate => "duplicate",
            Self::Wontfix => "wontfix",
            Self::Cancelled => "cancelled",
            Self::Superseded => "superseded",
            Self::Ungrouped => "ungrouped",
            Self::OrphanWrapper => "orphan_wrapper",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "already_shipped" => Some(Self::AlreadyShipped),
            "no_code" => Some(Self::NoCode),
            "duplicate" => Some(Self::Duplicate),
            "wontfix" => Some(Self::Wontfix),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            "superseded" => Some(Self::Superseded),
            "ungrouped" => Some(Self::Ungrouped),
            "orphan_wrapper" => Some(Self::OrphanWrapper),
            _ => None,
        }
    }

    /// Returns `true` for resolutions that close a task as terminal `status:done`
    /// without shipping a new change (never parked in `status:blocked`).
    pub const fn is_terminal_done(self) -> bool {
        matches!(self, Self::AlreadyShipped | Self::Superseded | Self::Duplicate)
    }
}

/// Explicit 6-state lifecycle for a canonical decision (wire-compatible with
/// `packages/services::decision::DecisionStatus` without introducing a sibling crate dependency).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    #[default]
    Open,
    Clarifying,
    Answered,
    Resolved,
    Superseded,
    #[serde(alias = "canceled")]
    Cancelled,
}

impl DecisionStatus {
    pub const ALL: [Self; 6] = [
        Self::Open,
        Self::Clarifying,
        Self::Answered,
        Self::Resolved,
        Self::Superseded,
        Self::Cancelled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Clarifying => "clarifying",
            Self::Answered => "answered",
            Self::Resolved => "resolved",
            Self::Superseded => "superseded",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "clarifying" => Some(Self::Clarifying),
            "answered" => Some(Self::Answered),
            "resolved" => Some(Self::Resolved),
            "superseded" => Some(Self::Superseded),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub const fn is_open_or_clarifying(self) -> bool {
        matches!(self, Self::Open | Self::Clarifying)
    }

    pub const fn is_answered(self) -> bool {
        matches!(self, Self::Answered)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Resolved | Self::Superseded | Self::Cancelled)
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Open, Self::Clarifying | Self::Answered | Self::Superseded | Self::Cancelled,)
                | (
                    Self::Clarifying,
                    Self::Clarifying
                        | Self::Open
                        | Self::Answered
                        | Self::Superseded
                        | Self::Cancelled,
                )
                | (Self::Answered, Self::Resolved | Self::Superseded | Self::Cancelled)
        )
    }
}

/// Kind of evidence attached to a [`DecisionPacket`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvidenceKind {
    Diff,
    Log,
    Link,
    Error,
    Thread,
}

/// Typed evidence item supporting a [`DecisionPacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionEvidence {
    pub label: String,
    pub kind: DecisionEvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// Reversibility classification for a [`DecisionOption`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionDoor {
    #[default]
    TwoWay,
    OneWay,
}

/// Typed selectable option in a [`DecisionPacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tradeoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what_happens_next: Option<String>,
    #[serde(default)]
    pub door: DecisionDoor,
}

/// Inline clarifying Q&A exchange attached to a canonical decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionClarification {
    pub question: String,
    pub asked_by: String,
    pub asked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_message_id: Option<String>,
}

/// Canonical human-facing decision packet (wire-compatible with
/// `packages/services::decision::DecisionPacket`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionPacket {
    pub headline: String,
    pub context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_ignored: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<DecisionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical_details: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DecisionOption>,
    /// Foreign key into `options[].id`, validated fail-closed by [`Self::validate`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_option_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_rationale: Option<String>,
    /// Single canonical snooze deadline (epoch milliseconds) shared across surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
}

pub(crate) fn is_uuid_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 32 {
        return b.iter().all(u8::is_ascii_hexdigit);
    }
    b.len() == 36
        && b.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

pub(crate) fn is_epoch_ts_token(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    first.len() >= 10
        && first.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Returns the first raw `msg-<uuid>` / `msg-<ts>` or `node-<ts>` machine-ID token in `text`,
/// mirroring `packages/services::decision::find_raw_machine_id` without a sibling crate dependency.
pub fn find_raw_machine_id(text: &str) -> Option<&str> {
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let tok = raw.trim_matches('-');
        if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
            let rest = &tok[4..];
            if is_uuid_token(rest) || is_epoch_ts_token(rest) {
                return Some(tok);
            }
        } else if tok.len() > 5
            && tok[..5].eq_ignore_ascii_case("node-")
            && is_epoch_ts_token(&tok[5..])
        {
            return Some(tok);
        }
    }
    None
}

fn trim_non_empty(val: Option<&str>) -> Option<String> {
    val.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

impl DecisionPacket {
    pub fn validate(&self) -> Result<(), String> {
        if self.headline.trim().is_empty() {
            return Err("decision headline must not be empty".into());
        }
        if self.context.trim().is_empty() {
            return Err("decision context must not be empty".into());
        }
        for (field, text) in [("headline", &self.headline), ("context", &self.context)] {
            if let Some(tok) = find_raw_machine_id(text) {
                return Err(format!(
                    "decision {field} must not contain raw machine ID '{tok}'; place IDs in evidence[] or technical_details"
                ));
            }
        }
        let mut seen_ids = BTreeSet::new();
        for opt in &self.options {
            let id = opt.id.trim();
            if id.is_empty() {
                return Err("decision option id must not be empty".into());
            }
            if id != opt.id {
                return Err(format!(
                    "decision option id '{}' must not have leading or trailing whitespace",
                    opt.id
                ));
            }
            if !seen_ids.insert(id) {
                return Err(format!("duplicate decision option id '{id}'"));
            }
            if opt.label.trim().is_empty() {
                return Err(format!("decision option '{id}' label must not be empty"));
            }
        }
        if let Some(ref rec) = self.recommended_option_id {
            if rec.trim().is_empty() || !seen_ids.contains(rec.as_str()) {
                let valid: Vec<&str> = seen_ids.into_iter().collect();
                return Err(format!(
                    "recommended_option_id '{rec}' does not match any option id in {valid:?}"
                ));
            }
        }
        for ev in &self.evidence {
            if ev.label.trim().is_empty() {
                return Err("decision evidence label must not be empty".into());
            }
            if let Some(ref url) = ev.url {
                let compact: String = url
                    .chars()
                    .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if compact.is_empty() {
                    return Err(format!("decision evidence '{}' url must not be empty", ev.label));
                }
                let allowed = compact.starts_with("https://")
                    || compact.starts_with("http://")
                    || compact.starts_with("aux://")
                    || (compact.starts_with('/')
                        && !compact.starts_with("//")
                        && !compact.starts_with("/\\"))
                    || compact.starts_with('?')
                    || compact.starts_with('#');
                if !allowed {
                    return Err(format!(
                        "decision evidence '{}' url uses a disallowed scheme",
                        ev.label
                    ));
                }
            }
        }
        if let Some(ts) = self.snoozed_until_ms {
            if ts <= 0 {
                return Err(format!("decision snoozed_until_ms must be positive, got {ts}"));
            }
        }
        Ok(())
    }

    /// Returns a whitespace-trimmed copy and validates all packet invariants.
    pub fn normalized(&self) -> Result<Self, String> {
        let out = Self {
            headline: self.headline.trim().to_string(),
            context: self.context.trim().to_string(),
            if_ignored: trim_non_empty(self.if_ignored.as_deref()),
            evidence: self
                .evidence
                .iter()
                .map(|ev| DecisionEvidence {
                    label: ev.label.trim().to_string(),
                    kind: ev.kind,
                    url: ev.url.as_deref().map(|u| u.trim().to_string()),
                    snippet: trim_non_empty(ev.snippet.as_deref()),
                })
                .collect(),
            technical_details: trim_non_empty(self.technical_details.as_deref()),
            options: self
                .options
                .iter()
                .map(|o| DecisionOption {
                    id: o.id.trim().to_string(),
                    label: o.label.trim().to_string(),
                    summary: trim_non_empty(o.summary.as_deref()),
                    tradeoff: trim_non_empty(o.tradeoff.as_deref()),
                    what_happens_next: trim_non_empty(o.what_happens_next.as_deref()),
                    door: o.door,
                })
                .collect(),
            recommended_option_id: self
                .recommended_option_id
                .as_deref()
                .map(|r| r.trim().to_string()),
            recommendation_rationale: trim_non_empty(self.recommendation_rationale.as_deref()),
            snoozed_until_ms: self.snoozed_until_ms,
        };
        out.validate()?;
        Ok(out)
    }

    pub fn recommended_option(&self) -> Option<&DecisionOption> {
        let rec = self.recommended_option_id.as_deref()?;
        self.options.iter().find(|o| o.id == rec)
    }

    pub fn is_snoozed_at(&self, now_ms: i64) -> bool {
        self.snoozed_until_ms.is_some_and(|ts| ts > now_ms)
    }
}

fn deserialize_task_decision_options<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<Value>::deserialize(deserializer)?;
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        match item {
            Value::String(s) => out.push(s),
            Value::Object(_) => {
                let opt: DecisionOption =
                    serde_json::from_value(item).map_err(serde::de::Error::custom)?;
                out.push(opt.label);
            }
            _ => {
                return Err(serde::de::Error::custom(
                    "task decision option must be a string or DecisionOption object",
                ));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDecision {
    pub id: String,
    pub kind: DecisionKind,
    #[serde(default)]
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_blocked: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_task_decision_options",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decider: Option<String>,
    pub requested_by: String,
    pub requested_at_ms: i64,
    #[serde(default)]
    pub resume_status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<String>,
}

impl TaskDecision {
    /// Projects a legacy [`TaskDecision`] into a canonical [`DecisionPacket`]. Unmatched prose
    /// `recommendation` strings are preserved in `recommendation_rationale` and never silently
    /// mapped to `options[0]`.
    pub fn to_decision_packet(&self) -> DecisionPacket {
        let options: Vec<DecisionOption> = self
            .options
            .iter()
            .enumerate()
            .filter_map(|(idx, raw)| {
                let label = raw.trim();
                (!label.is_empty()).then(|| DecisionOption {
                    id: format!("opt_{idx}"),
                    label: label.to_string(),
                    summary: None,
                    tradeoff: None,
                    what_happens_next: None,
                    door: DecisionDoor::TwoWay,
                })
            })
            .collect();
        let rec = self
            .recommendation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let recommended_option_id = rec.as_deref().and_then(|r| {
            options
                .iter()
                .find(|o| o.id == r || o.label.eq_ignore_ascii_case(r))
                .map(|o| o.id.clone())
        });
        let recommendation_rationale = if recommended_option_id.is_none() { rec } else { None };
        DecisionPacket {
            headline: self.question.trim().to_string(),
            context: self.why_blocked.as_deref().map(str::trim).unwrap_or("").to_string(),
            if_ignored: None,
            evidence: Vec::new(),
            technical_details: None,
            options,
            recommended_option_id,
            recommendation_rationale,
            snoozed_until_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDecisionRecord {
    pub id: String,
    pub kind: DecisionKind,
    #[serde(default)]
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_blocked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decider: Option<String>,
    pub answer: String,
    pub resolved_by: String,
    pub resolved_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrontierSummary {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskRollup {
    pub direct_counts: BTreeMap<String, u64>,
    pub leaf_counts: BTreeMap<String, u64>,
    pub leaf_done: u64,
    pub leaf_total: u64,
    pub active_leaves: u64,
    pub live: bool,
    pub own_decision: bool,
    pub descendant_decisions: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontier: Vec<FrontierSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskGrouping {
    pub source: String,
    pub rule: String,
    pub fingerprint: String,
    pub score: f64,
    pub grouped_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParentLock {
    pub locked_by: String,
    pub locked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockingDepState {
    Missing,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BlockingDep {
    pub node_id: String,
    pub via_edge: String,
    pub via_ancestor: Option<String>,
    pub state: BlockingDepState,
    pub node: Option<Node>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskReadiness {
    pub task_id: String,
    pub ready: bool,
    /// `true` iff all own and inherited ancestor `depends_on`/`blocks` prerequisites are
    /// satisfied (independent of `status`, `waiting_on`, `external_hold`, and children).
    #[serde(default)]
    pub deps_ready: bool,
    pub blocking: Vec<BlockingDep>,
    pub unblocks_count: usize,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_category: Option<WorkHoldState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_hold: Option<ExternalHold>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_children: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn has_tag(tags: &[String], want: &str) -> bool {
    tags.iter().any(|t| t.eq_ignore_ascii_case(want))
}

pub fn status_tags_in(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .filter_map(|t| {
            let prefix = t.get(..TAG_PREFIX_STATUS.len())?;
            if !prefix.eq_ignore_ascii_case(TAG_PREFIX_STATUS) {
                return None;
            }
            let rest = t.get(TAG_PREFIX_STATUS.len()..)?.trim().to_ascii_lowercase();
            (!rest.is_empty()).then_some(rest)
        })
        .collect()
}

pub fn status_of_raw(tags: &[String], body: &Value) -> Option<TaskStatus> {
    for raw in status_tags_in(tags) {
        if let Some(st) = TaskStatus::parse(&raw) {
            return Some(st);
        }
    }
    if let Some(st) = body.get("status").and_then(Value::as_str).and_then(TaskStatus::parse) {
        return Some(st);
    }
    // Never let a cancelled node missing a canonical `status:*` tag or `body.status` fall back
    // to `TaskStatus::Todo`.
    if has_tag(tags, TAG_CANCELLED)
        || has_tag(tags, "canceled")
        || body
            .get("resolution")
            .and_then(Value::as_str)
            .and_then(TaskResolution::parse)
            == Some(TaskResolution::Cancelled)
    {
        return Some(TaskStatus::Cancelled);
    }
    None
}

/// Returns the first raw status string present on `tags` or `body.status` (for diagnostics when
/// a status cannot be parsed as a known [`TaskStatus`]).
pub(crate) fn raw_status_label(tags: &[String], body: &Value) -> Option<String> {
    status_tags_in(tags).into_iter().next().or_else(|| {
        body.get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    })
}

pub fn status_of_node(node: &Node) -> TaskStatus {
    status_of_raw(&node.tags, &node.body).unwrap_or(TaskStatus::Todo)
}

pub fn is_task_node(node: &Node) -> bool {
    !node.deleted && has_tag(&node.tags, TAG_TASK)
}

pub fn is_container_node(node: &Node) -> bool {
    has_tag(&node.tags, TAG_TASK_CONTAINER) || node.body.get("rollup").is_some_and(|v| !v.is_null())
}

pub fn blocked_kind_of(node: &Node) -> Option<BlockedKind> {
    node.body
        .get("blocked_kind")
        .and_then(Value::as_str)
        .and_then(BlockedKind::parse)
}

/// Parses a valid [`ExternalHold`] from `body.external_hold`, if present.
fn external_hold_of_body(body: &Value) -> Option<ExternalHold> {
    let val = body.get("external_hold").filter(|v| !v.is_null())?;
    let hold: ExternalHold = serde_json::from_value(val.clone()).ok()?;
    let target = hold.target.trim();
    let reason = hold.reason.trim();
    if target.is_empty() || reason.is_empty() || hold.set_at_ms.is_some_and(|ts| ts <= 0) {
        return None;
    }
    Some(ExternalHold {
        target: target.to_string(),
        reason: reason.to_string(),
        set_at_ms: hold.set_at_ms,
    })
}

/// Parses a valid [`ExternalHold`] from `node.body.external_hold`, if present.
pub fn external_hold_of(node: &Node) -> Option<ExternalHold> {
    external_hold_of_body(&node.body)
}

/// Returns the canonical [`DecisionStatus`] recorded on a task body, if any.
///
/// Checks `body.decision.{status,decision_status}` first (defaulting legacy non-null
/// `body.decision` objects without a status field to [`DecisionStatus::Open`]), then falls back
/// to top-level `body.decision_status`.
pub fn decision_status_of(body: &Value) -> Option<DecisionStatus> {
    if let Some(dec) = body.get("decision").filter(|v| !v.is_null()) {
        if let Some(raw) =
            dec.get("status").or_else(|| dec.get("decision_status")).and_then(Value::as_str)
        {
            return DecisionStatus::parse(raw);
        }
        return Some(DecisionStatus::Open);
    }
    body.get("decision_status").and_then(Value::as_str).and_then(DecisionStatus::parse)
}

/// Returns `true` when `body` holds an embedded `decision` that is still `open` or `clarifying`
/// (including legacy `TaskDecision` rows without an explicit `status` field).
pub fn has_open_decision(body: &Value) -> bool {
    let Some(dec) = body.get("decision").filter(|v| !v.is_null()) else {
        return false;
    };
    match dec
        .get("status")
        .or_else(|| dec.get("decision_status"))
        .and_then(Value::as_str)
        .and_then(DecisionStatus::parse)
    {
        Some(st) => st.is_open_or_clarifying(),
        None => true,
    }
}

/// Returns `true` when `body` records a [`DecisionStatus::Answered`] decision.
pub fn has_answered_decision(body: &Value) -> bool {
    decision_status_of(body) == Some(DecisionStatus::Answered)
}

pub fn is_managed_task_tag(tag: &str) -> bool {
    let lc = tag.trim().to_ascii_lowercase();
    lc == TAG_TASK
        || lc == TAG_TASK_CONTAINER
        || lc == TAG_AUTO_GROUPED
        || lc == TAG_SUPERSEDED
        || lc.starts_with(TAG_PREFIX_STATUS)
        || lc.starts_with(TAG_PREFIX_PRIORITY)
        || lc.starts_with(TAG_PREFIX_CHANNEL)
        || lc == "wl"
        || lc.starts_with(TAG_PREFIX_WL)
}

/// Returns `true` for directed dependency edge kinds (`"depends_on"` and inverse `"blocks"`).
pub fn is_dependency_edge_kind(kind: &str) -> bool {
    let k = kind.trim();
    k.eq_ignore_ascii_case(EDGE_KIND_DEPENDS_ON) || k.eq_ignore_ascii_case(EDGE_KIND_BLOCKS)
}

/// Normalizes a dependency edge into `(dependent_id, prerequisite_id)`.
///
/// - `<dep> --depends_on--> node:<prereq>` => `Some((dep, prereq))`
/// - `<prereq> --blocks--> node:<dep>` => `Some((dep, prereq))`
pub fn dependency_pair(src: &str, dst: &str, kind: &str) -> Option<(String, String)> {
    let s = src.trim();
    let d = parse_node_handle(dst)?;
    if s.is_empty() || d.is_empty() {
        return None;
    }
    let k = kind.trim();
    if k.eq_ignore_ascii_case(EDGE_KIND_DEPENDS_ON) {
        Some((s.to_string(), d.to_string()))
    } else if k.eq_ignore_ascii_case(EDGE_KIND_BLOCKS) {
        Some((d.to_string(), s.to_string()))
    } else {
        None
    }
}

/// Extracts distinct standalone `task-<id>` (and `node:task-<id>`) references from free-form
/// reason text in deterministic first-seen order (deduplicated case-insensitively), including
/// immediate slash-chained continuations such as `task-95/task-112` and `task-182/183/184`.
///
/// Ignores non-task handle schemes (`external:task-queue`, `human:task-owner`, `agent:task-bot`,
/// `role:task-runner`, `channel:task-ops`, `external:task-ci`), URL/file paths
/// (`/task-123`, `tasks/task-95/task-112`, `task-dag.rs`, `task-95/task-112.md`), dotted tokens
/// (`foo.task-1`), and compound words (`subtask-1`, `multi-task-foo`, `foo_task-2`).
pub fn extract_task_id_refs(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let parse_task_suffix = |suffix_start: usize| -> (usize, usize, Option<(&str, bool)>) {
        let mut end = suffix_start;
        while end < len
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
        {
            end += 1;
        }
        // Trim trailing `-` or `_` punctuation so `"task-42-"` resolves to `"task-42"`.
        let mut trimmed_end = end;
        while trimmed_end > suffix_start
            && (bytes[trimmed_end - 1] == b'-' || bytes[trimmed_end - 1] == b'_')
        {
            trimmed_end -= 1;
        }
        // Ignore filename-like tokens such as `task-dag.rs` or `task-foo.toml`, while keeping
        // sentence-final `"blocked on task-42."` and `"task-42. Next"`.
        let has_file_ext = trimmed_end == end
            && end + 1 < len
            && bytes[end] == b'.'
            && bytes[end + 1].is_ascii_alphabetic();
        if trimmed_end > suffix_start && !has_file_ext {
            let suffix = &text[suffix_start..trimmed_end];
            // Require at least one digit (matching canonical `task-N` / `task-NNNN` / `task-w2-1`
            // IDs) or an underscore so plain English hyphenations like `"task-force"` or
            // `"task-local"` never false-positive.
            if suffix.bytes().any(|b| b.is_ascii_digit()) || suffix.contains('_') {
                let all_digits = suffix.bytes().all(|b| b.is_ascii_digit());
                return (end, trimmed_end, Some((suffix, all_digits)));
            }
        }
        (end, trimmed_end, None)
    };
    let mut push_ref = |suffix: &str| {
        let key = format!("task-{}", suffix.to_ascii_lowercase());
        if seen.insert(key) {
            out.push(format!("task-{suffix}"));
        }
    };
    let mut i = 0usize;
    while i + 5 < len {
        if !bytes[i..i + 5].eq_ignore_ascii_case(b"task-") {
            i += 1;
            continue;
        }
        // Check left boundary.
        let left_ok = if i == 0 {
            true
        } else {
            let prev = bytes[i - 1];
            if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b'/' | b'.') {
                false
            } else if prev == b':' {
                // Only permit `node:task-<id>` (not preceded by another identifier/colon/path/dot).
                let scheme_end = i - 1;
                let mut scheme_start = scheme_end;
                while scheme_start > 0
                    && (bytes[scheme_start - 1].is_ascii_alphanumeric()
                        || bytes[scheme_start - 1] == b'_'
                        || bytes[scheme_start - 1] == b'-')
                {
                    scheme_start -= 1;
                }
                let scheme = &bytes[scheme_start..scheme_end];
                let before_scheme_ok = scheme_start == 0
                    || !matches!(bytes[scheme_start - 1], b'/' | b':' | b'.');
                before_scheme_ok && scheme.eq_ignore_ascii_case(b"node")
            } else {
                true
            }
        };
        let (end, trimmed_end, parsed) = parse_task_suffix(i + 5);
        let mut next_i = end.max(i + 1);
        if let (true, Some((suffix, mut numeric_chain))) = (left_ok, parsed) {
            push_ref(suffix);
            // Buffer slash-chained continuations (`task-95/task-112`, `task-182/183/184`) and
            // commit them only when the whole chain ends cleanly, avoiding path suffixes like
            // `task-1/2/out.log`, `task-1/2/`, or `task-95/task-112.md`.
            if trimmed_end == end && bytes.get(end) == Some(&b'/') {
                let mut pos = end;
                let mut chained: Vec<&str> = Vec::new();
                let mut chain_ok = true;
                while bytes.get(pos) == Some(&b'/') {
                    let seg_start = pos + 1;
                    if seg_start + 5 < len
                        && bytes[seg_start..seg_start + 5].eq_ignore_ascii_case(b"task-")
                    {
                        let (sub_end, sub_trim, sub_parsed) = parse_task_suffix(seg_start + 5);
                        if let Some((sub_suffix, sub_num)) = sub_parsed {
                            if sub_trim == sub_end || bytes.get(sub_end) != Some(&b'/') {
                                chained.push(sub_suffix);
                                numeric_chain = sub_num;
                                pos = sub_end;
                                continue;
                            }
                        }
                        chain_ok = false;
                        break;
                    }
                    if numeric_chain {
                        let mut num_end = seg_start;
                        while num_end < len && bytes[num_end].is_ascii_digit() {
                            num_end += 1;
                        }
                        let boundary_ok = num_end == len
                            || !(bytes[num_end].is_ascii_alphabetic()
                                || matches!(bytes[num_end], b'_' | b'-'));
                        let has_dot_cont = num_end + 1 < len
                            && bytes[num_end] == b'.'
                            && bytes[num_end + 1].is_ascii_alphanumeric();
                        if num_end > seg_start && boundary_ok && !has_dot_cont {
                            chained.push(&text[seg_start..num_end]);
                            pos = num_end;
                            continue;
                        }
                    }
                    chain_ok = false;
                    break;
                }
                if chain_ok {
                    for sub_suffix in chained {
                        push_ref(sub_suffix);
                    }
                }
                next_i = pos.max(next_i);
            }
        }
        i = next_i;
    }
    out
}

/// Fail-closed check rejecting prose-only `parked_reason` / `blocked_reason` strings that
/// reference prerequisite `task-*` IDs without corresponding typed `depends_on` DAG edges.
///
/// Non-task human/external wait reasons (e.g. `"external:ci-outage"`, `"waiting on human:alice"`,
/// `"submit cap until 10:58Z"`) contain zero `task-*` refs and pass cleanly.
pub fn validate_reason_task_deps(
    task_id: &str,
    field: &str,
    reason: &str,
    effective_prereqs: &BTreeSet<String>,
) -> Result<(), String> {
    let refs = extract_task_id_refs(reason);
    if refs.is_empty() {
        return Ok(());
    }
    let missing: Vec<String> = refs
        .into_iter()
        .filter(|rid| {
            !effective_prereqs
                .iter()
                .any(|p| p == rid || p.eq_ignore_ascii_case(rid))
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{field} on task '{task_id}' references prerequisite task(s) [{}] without typed \
         '{EDGE_KIND_DEPENDS_ON}' DAG edge(s); declare task prerequisites via '{EDGE_KIND_DEPENDS_ON}' \
         edges (not prose-only {field}), or use 'external:<label>' / 'human:<id>' \
         for non-task blockers",
        missing.join(", ")
    ))
}

/// Returns `true` when `reason` describes pure DAG prerequisite sequencing (rather than an
/// operator/human/external/failure hold) so attaching it to `parked_reason` on a
/// `status:blocked` task with typed `depends_on` edges routes to `blocked_reason` instead of
/// latching `TAG_PARKED` and preventing `TaskDag` auto-unblock when prerequisites complete.
pub fn is_pure_dependency_sequencing_reason(reason: &str) -> bool {
    let lc = reason.trim().to_ascii_lowercase();
    if lc.is_empty() {
        return false;
    }
    const NON_DEP_HOLD_MARKERS: &[&str] = &[
        "human:",
        "external:",
        "agent:",
        "role:",
        "owner",
        "approval",
        "sign-off",
        "signoff",
        "decision",
        "submit cap",
        "cap until",
        "rate limit",
        "rate-limit",
        "quota",
        "outage",
        "freeze",
        "maintenance",
        "paused",
        "on hold",
        "hold until",
        "hold for",
        "defer",
        "manual",
        "operator",
        "do not ",
        "don't ",
        "superseded",
        "duplicate",
        "replaced by",
        "merged into",
        "obsoleted",
        "failed",
        "error",
        "timeout",
        "timed out",
        "panic",
        "crash",
        "circuit",
    ];
    if NON_DEP_HOLD_MARKERS.iter().any(|kw| lc.contains(kw)) {
        return false;
    }
    const DEP_SEQUENCING_MARKERS: &[&str] = &[
        "sequenced ",
        "blocked on task-",
        "blocked by task-",
        "depends on task-",
        "depend on task-",
        "dependent on task-",
        "dependency on task-",
        "waiting on task-",
        "waiting for task-",
        "awaiting task-",
        "after task-",
        "requires task-",
        "pending task-",
        "once task-",
        "until task-",
        "gated on task-",
        "gated by task-",
        "behind task-",
        "needs task-",
        "blocked on prerequisite",
        "blocked by prerequisite",
        "waiting on prerequisite",
        "waiting for prerequisite",
        "awaiting prerequisite",
        "after prerequisite",
        "behind prerequisite",
        "until prerequisite",
        "once prerequisite",
    ];
    DEP_SEQUENCING_MARKERS.iter().any(|kw| lc.contains(kw))
}

/// Validates a worker model identifier and returns `(clean_model, "wl:model:<tag>")`.
pub fn model_to_wl_tag(raw: &str) -> Result<(String, String), String> {
    let cleaned = clean_single_line("model", raw, 128)?;
    if cleaned.chars().any(char::is_whitespace) {
        return Err(format!("model '{cleaned}' must not contain whitespace"));
    }
    let tag = normalize_tag(&format!("{TAG_PREFIX_WL_MODEL}{cleaned}"))?;
    Ok((cleaned, tag))
}

/// Returns `true` when `tag` is a registered non-`task` `NodeKind` (including any overlay kinds
/// registered via [`impromptu_core::state::register_known_node_kinds`]) that would violate single-kind
/// strict `GraphSchemaRegistry` enforcement if attached directly to a `task` node.
/// [`strip_managed_caller_tags`] namespaces these cleanly as `topic:<tag>`.
pub fn is_sibling_node_kind_tag(tag: &str) -> bool {
    if tag == TAG_TASK {
        return false;
    }
    is_known_node_kind_tag(tag)
        || matches!(
            tag,
            "review"
                | "task_proposal"
                | "task_seq"
                | "task_dag_epoch"
                | TAG_TASK_MIGRATION
                | "defect_rollup"
                | "message"
                | "branch"
                | "note"
                | "goal"
                | "actor"
                | "channel"
                | "lock"
                | "swarm_wake"
                | "fork_receipt"
                | "feedback_record"
                | "flywheel_binding"
                | "shift_left_state"
                | "flywheel_health_snapshot"
                | "media_cursor"
                | "media_item"
                | "media_cluster"
                | "media_proposal"
                | "media_budget"
                | "media_calibration"
                | "inbox"
                | "tool"
                | "blob_ref"
                | "kind:policy"
                | "kind:human"
                | "kind:agent"
                | "kind:rbac_policy"
                | "kind:plugin_policy"
                | "kind:elevation"
                | "kind:channel_acl"
                | "ui_construction"
                | "onboarding_state"
                | "artifact"
                | "artifact_version"
                | "idea"
                | "decision"
                | "cron_trigger"
                | "github_issue"
                | "github_comment"
                | "github_sync_state"
                | "github_comment_idem"
                | "github_issue_idem"
                | "reply"
        )
}

pub fn strip_managed_caller_tags_for_store<I, S>(
    schemas: Option<&GraphSchemaRegistry>,
    tags: I,
) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = BTreeSet::new();
    for raw in tags {
        let s = raw.as_ref().trim();
        if s.is_empty() {
            continue;
        }
        let norm = normalize_tag(s)?;
        if !is_managed_task_tag(&norm) {
            if is_sibling_node_kind_tag(&norm)
                || schemas.is_some_and(|reg| norm != TAG_TASK && reg.has_node_kind(&norm))
            {
                out.insert(format!("{TOPIC_TAG_PREFIX}{norm}"));
            } else {
                out.insert(norm);
            }
        }
    }
    Ok(out.into_iter().collect())
}

pub fn strip_managed_caller_tags<I, S>(tags: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    strip_managed_caller_tags_for_store(None, tags)
}

pub fn clean_single_line(label: &str, raw: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = validate_non_empty(label, raw)?;
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(format!("{label} must be a single line"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{label} exceeds {max_chars} characters"));
    }
    Ok(trimmed.to_string())
}

pub fn clean_multiline(label: &str, raw: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(format!("{label} contains disallowed control characters"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{label} exceeds {max_chars} characters"));
    }
    Ok(trimmed.to_string())
}

pub fn validate_task_id(raw: &str) -> Result<String, String> {
    let id = validate_id("task id", raw)?;
    if id.len() > MAX_NODE_ID_BYTES {
        return Err(format!("task id exceeds {MAX_NODE_ID_BYTES} bytes"));
    }
    let lc = id.to_ascii_lowercase();
    if RESERVED_ID_PREFIXES.iter().any(|p| lc.starts_with(p)) {
        return Err(format!("task id '{id}' uses reserved prefix"));
    }
    if lc.starts_with("tasks:") {
        return Err(format!("task id '{id}' uses reserved tasks: prefix"));
    }
    Ok(id.to_string())
}

pub fn parse_task_seq(id: &str) -> Option<u64> {
    let rest = id.trim().strip_prefix("task-")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok().filter(|&n| n > 0)
}

pub fn validate_priority(raw: Option<u8>) -> Result<u8, String> {
    let p = raw.unwrap_or(2);
    if p > 4 {
        return Err(format!("priority must be 0..=4, got {p}"));
    }
    Ok(p)
}

pub fn validate_steps(steps: &[String]) -> Result<Vec<String>, String> {
    if steps.len() > MAX_TASK_STEPS {
        return Err(format!("steps exceeds {MAX_TASK_STEPS} items"));
    }
    let mut out = Vec::with_capacity(steps.len());
    for (idx, raw) in steps.iter().enumerate() {
        let s = clean_single_line(&format!("step {}", idx + 1), raw, MAX_TASK_STEP_CHARS)?;
        let valid_prefix = s.starts_with("[x] ") || s.starts_with("[~] ") || s.starts_with("[ ] ");
        if !valid_prefix {
            return Err(format!(
                "step {} must start with '[x] ', '[~] ', or '[ ] '",
                idx + 1
            ));
        }
        out.push(s);
    }
    Ok(out)
}

pub fn validate_acceptance(items: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(items.len());
    for (idx, raw) in items.iter().enumerate() {
        let s = clean_multiline(&format!("acceptance {}", idx + 1), raw, MAX_TASK_SUMMARY_CHARS)?;
        if !s.is_empty() {
            out.push(s);
        }
    }
    Ok(out)
}

/// Validates `checks`. Each command is kept exactly as written apart from outer whitespace, because
/// whitespace inside a shell command can matter.
pub fn validate_checks(items: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        let cmd = raw.trim();
        if cmd.is_empty() {
            return Err("checks: commands must not be empty".into());
        }
        if cmd.chars().any(|c| c.is_control() && c != '\t') {
            return Err("checks: each command must be a single line without control characters".into());
        }
        if cmd.chars().count() > MAX_TASK_CHECK_CHARS {
            return Err(format!("checks: a command is over {MAX_TASK_CHECK_CHARS} characters"));
        }
        if !out.iter().any(|c| c == cmd) {
            out.push(cmd.to_string());
        }
    }
    if out.len() > MAX_TASK_CHECKS {
        return Err(format!("checks: at most {MAX_TASK_CHECKS} commands are allowed"));
    }
    Ok(out)
}

pub fn read_seq_state(node: Option<&Node>) -> (u64, u64, Option<String>) {
    match node.filter(|n| !n.deleted) {
        Some(n) => {
            let max_seq = n.body.get("max_seq").and_then(Value::as_u64).unwrap_or(0);
            (max_seq, n.version, Some(n.owner.clone()))
        }
        None => (0, 0, None),
    }
}

pub fn read_dag_epoch_state(node: Option<&Node>) -> (u64, u64, Option<String>) {
    match node.filter(|n| !n.deleted) {
        Some(n) => {
            let epoch = n.body.get("epoch").and_then(Value::as_u64).unwrap_or(0);
            (epoch, n.version, Some(n.owner.clone()))
        }
        None => (0, 0, None),
    }
}

pub fn build_seq_put_op(
    existing_owner: Option<&str>,
    actor: &str,
    max_seq: u64,
    now_ms: i64,
) -> CommitOp {
    CommitOp::PutNode {
        id: Some(TASKS_SEQ_NODE_ID.to_string()),
        tags: vec![TAG_STATE.to_string(), "task_seq".to_string()],
        owner: if existing_owner.is_some_and(|o| !o.trim().is_empty()) {
            OMITTED_ACTOR.to_string()
        } else {
            actor.to_string()
        },
        body: json!({ "max_seq": max_seq, "updated_at_ms": now_ms }),
    }
}

pub fn build_dag_epoch_bump(
    existing: Option<&Node>,
    actor: &str,
    now_ms: i64,
) -> (Precondition, CommitOp, u64) {
    let (epoch, version, existing_owner) = read_dag_epoch_state(existing);
    let next_epoch = epoch.saturating_add(1).max(1);
    let pre = Precondition::NodeVersion {
        id: TASKS_DAG_EPOCH_NODE_ID.to_string(),
        expected: version,
    };
    let op = CommitOp::PutNode {
        id: Some(TASKS_DAG_EPOCH_NODE_ID.to_string()),
        tags: vec![TAG_STATE.to_string(), "task_dag_epoch".to_string()],
        owner: if existing_owner.as_deref().is_some_and(|o| !o.trim().is_empty()) {
            OMITTED_ACTOR.to_string()
        } else {
            actor.to_string()
        },
        body: json!({ "epoch": next_epoch, "updated_at_ms": now_ms }),
    };
    (pre, op, next_epoch)
}

pub fn parse_node_handle(raw: &str) -> Option<&str> {
    raw.trim().strip_prefix("node:").map(str::trim).filter(|s| !s.is_empty())
}

pub fn de_null_vec<'de, D>(de: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<String>>::deserialize(de)?.unwrap_or_default())
}

pub fn set_opt_json(obj: &mut Map<String, Value>, key: &str, val: Option<Value>) {
    match val {
        Some(v) => {
            obj.insert(key.to_string(), v);
        }
        None => {
            obj.insert(key.to_string(), Value::Null);
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskView {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Plain-English 1-2 sentence summary stripped of agent watermarks, scope fences, UUIDs, and
    /// raw Store tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_summary: Option<String>,
    /// Full original task spec preserved for collapsed `Agent spec` rendering when it carries
    /// detail past `human_summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_spec: Option<String>,
    pub status: TaskStatus,
    pub priority: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<BlockedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_category: Option<WorkHoldState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_hold: Option<ExternalHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_stage: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub circuit_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promote_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_canary_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_submit_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dispatch_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<TaskResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance: Vec<String>,
    /// Commands the system runs itself before the task can finish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_change: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_change: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_approvals: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollup: Option<TaskRollup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<TaskDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_history: Vec<TaskDecisionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_lock: Option<ParentLock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouping: Option<TaskGrouping>,
    pub is_container: bool,
    pub tags: Vec<String>,
    pub version: u64,
    pub updated_at: i64,
}

fn schema_task_steps(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["array", "null"],
        "maxItems": MAX_TASK_STEPS,
        "items": {
            "type": "string",
            "maxLength": MAX_TASK_STEP_CHARS
        }
    })
}

fn de_opt_resolution<'de, D>(de: D) -> Result<Option<TaskResolution>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(de)?;
    match raw {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => serde_json::from_value::<TaskResolution>(Value::String(
            s.trim().to_ascii_lowercase(),
        ))
        .map(Some)
        .map_err(serde::de::Error::custom),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateReq {
    #[serde(default)]
    pub store: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    #[schemars(range(min = 0, max = 4))]
    pub priority: Option<u8>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub allow_unbound: Option<bool>,
    #[serde(default)]
    pub goal_title: Option<String>,
    #[serde(default)]
    pub goal_summary: Option<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub pin_parent: Option<bool>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub depends_on: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub relates_to: Vec<String>,
    #[serde(default)]
    pub origin_message_id: Option<String>,
    #[serde(default, alias = "add_origins", deserialize_with = "de_null_vec")]
    pub origins: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub acceptance: Vec<String>,
    /// Shell commands the system runs itself, in the worker's workspace, after the worker hands
    /// the task off. Every one must exit 0 before the task can be reviewed or finished.
    #[serde(default, deserialize_with = "de_null_vec")]
    pub checks: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(schema_with = "schema_task_steps")]
    pub steps: Vec<String>,
    #[serde(default)]
    #[schemars(length(max = 160))]
    pub active_form: Option<String>,
    #[serde(default)]
    pub blocked_kind: Option<BlockedKind>,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    /// Optional ID of an existing open canonical `Decision` inbox node to link via `inbox_for`
    /// (required when setting `blocked_kind = "owner"` unless one is already linked).
    #[serde(default)]
    pub decision_id: Option<String>,
    #[serde(default)]
    pub parked_reason: Option<String>,
    /// Optional non-expiring intentional external hold (`{ target, reason, set_at_ms }`).
    #[serde(default)]
    pub external_hold: Option<ExternalHold>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub file_scopes: Vec<String>,
    #[serde(default, alias = "pending_cl")]
    pub pending_change: Option<Value>,
    #[serde(default, alias = "submitted_cl")]
    pub submitted_change: Option<Value>,
    #[serde(default)]
    pub required_approvals: Option<u32>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub reviewers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskCreateResp {
    pub task: TaskView,
    pub node: Node,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskVerifiedReceipt {
    /// 64-character hexadecimal SHA-256 receipt digest (optional `sha256:` prefix normalized away).
    pub verified_receipt_sha: String,
    /// Positive base revision number against which verification ran (`> 0`).
    #[schemars(range(min = 1))]
    pub base_rev: u64,
    /// Whether verification passed.
    pub passed: bool,
    /// Bounded list of modified file paths covered by this receipt.
    #[serde(default, deserialize_with = "de_null_vec")]
    pub changed_files: Vec<String>,
    /// Optional immutable snapshot hash of the verified working tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    /// Optional vendor-neutral change ref matching the task's `pending_change`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_change: Option<String>,
    /// Optional fast presubmit pass indicator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presubmit_passed: Option<bool>,
    /// Positive epoch-millisecond verification timestamp (auto-stamped from Store `now_ms` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at_ms: Option<i64>,
}

/// Validates and normalizes a [`TaskVerifiedReceipt`] fail-closed, stamping `verified_at_ms` from
/// `now_ms` when omitted.
pub fn validate_verified_receipt(
    raw: &TaskVerifiedReceipt,
    now_ms: i64,
) -> Result<TaskVerifiedReceipt, String> {
    let trimmed_sha = raw.verified_receipt_sha.trim();
    let hex_part = if trimmed_sha
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("sha256:"))
    {
        &trimmed_sha[7..]
    } else {
        trimmed_sha
    };
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "Validation: verified_receipt.verified_receipt_sha must be a 64-character hex digest"
                .into(),
        );
    }
    let verified_receipt_sha = hex_part.to_ascii_lowercase();

    if raw.base_rev == 0 {
        return Err("Validation: verified_receipt.base_rev must be > 0".into());
    }

    let verified_at_ms = match raw.verified_at_ms {
        Some(ts) if ts <= 0 => {
            return Err("Validation: verified_receipt.verified_at_ms must be > 0".into());
        }
        Some(ts) => ts,
        None => {
            if now_ms <= 0 {
                return Err("Validation: verified_receipt.verified_at_ms must be > 0".into());
            }
            now_ms
        }
    };

    if raw.changed_files.len() > MAX_VERIFIED_RECEIPT_CHANGED_FILES {
        return Err(format!(
            "Validation: verified_receipt.changed_files exceeds {MAX_VERIFIED_RECEIPT_CHANGED_FILES} entries"
        ));
    }
    let mut changed_files = Vec::with_capacity(raw.changed_files.len());
    let mut seen = BTreeSet::new();
    for entry in &raw.changed_files {
        if entry.contains('\0') {
            return Err(
                "Validation: verified_receipt.changed_files entry must not contain NUL bytes"
                    .into(),
            );
        }
        let clean = clean_single_line(
            "verified_receipt.changed_files entry",
            entry,
            MAX_VERIFIED_RECEIPT_PATH_CHARS,
        )
        .map_err(|e| format!("Validation: {e}"))?;
        if seen.insert(clean.clone()) {
            changed_files.push(clean);
        }
    }

    let clean_opt_token = |field: &str, val: &Option<String>| -> Result<Option<String>, String> {
        match val {
            None => Ok(None),
            Some(s) => {
                let clean = clean_single_line(field, s, 256)
                    .map_err(|e| format!("Validation: {e}"))?;
                if clean.chars().any(char::is_whitespace) {
                    return Err(format!("Validation: {field} must not contain whitespace"));
                }
                Ok(Some(clean))
            }
        }
    };
    let snapshot_hash = clean_opt_token("verified_receipt.snapshot_hash", &raw.snapshot_hash)?;
    let pending_change = clean_opt_token("verified_receipt.pending_change", &raw.pending_change)?;

    Ok(TaskVerifiedReceipt {
        verified_receipt_sha,
        base_rev: raw.base_rev,
        passed: raw.passed,
        changed_files,
        snapshot_hash,
        pending_change,
        presubmit_passed: raw.presubmit_passed,
        verified_at_ms: Some(verified_at_ms),
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskUpdateReq {
    #[serde(default)]
    pub store: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    #[schemars(range(min = 0, max = 4))]
    pub priority: Option<u8>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub claim_if_unassigned: Option<bool>,
    #[serde(default)]
    pub force: Option<bool>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub add_tags: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub remove_tags: Vec<String>,
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    #[serde(default)]
    pub acceptance: Option<Vec<String>>,
    /// Shell commands the system runs itself, in the worker's workspace, after the worker hands
    /// the task off. Every one must exit 0 before the task can be reviewed or finished.
    /// The assigned worker can't change these. Pass `[]` to clear.
    #[serde(default)]
    pub checks: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(schema_with = "schema_task_steps")]
    pub steps: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(length(max = 160))]
    pub active_form: Option<String>,
    #[serde(default)]
    pub blocked_kind: Option<BlockedKind>,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    /// Optional ID of an existing open canonical `Decision` inbox node to link via `inbox_for`
    /// (required when setting `blocked_kind = "owner"` unless one is already linked).
    #[serde(default)]
    pub decision_id: Option<String>,
    #[serde(default)]
    pub parked_reason: Option<String>,
    /// Optional non-expiring intentional external hold (`{ target, reason, set_at_ms }`).
    #[serde(default)]
    pub external_hold: Option<ExternalHold>,
    /// Explicitly clear any persisted `body.external_hold`.
    #[serde(default)]
    pub clear_external_hold: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_resolution")]
    pub resolution: Option<TaskResolution>,
    #[serde(default)]
    pub clear_resolution: Option<bool>,
    /// Optional replacement task/node ID to link via `<task> --superseded_by--> node:<id>`
    /// (pass `""` to clear).
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub origin_message_id: Option<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub add_origins: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub remove_origins: Vec<String>,
    #[serde(default)]
    pub file_scopes: Option<Vec<String>>,
    #[serde(default, alias = "pending_cl")]
    pub pending_change: Option<Value>,
    #[serde(default, alias = "submitted_cl")]
    pub submitted_change: Option<Value>,
    /// Optional typed verification receipt persisted at top-level `body.verified_receipt`.
    #[serde(default)]
    pub verified_receipt: Option<TaskVerifiedReceipt>,
    /// Explicitly clear any persisted `body.verified_receipt` (and legacy `body.verify_receipt`).
    #[serde(default)]
    pub clear_verified_receipt: Option<bool>,
    #[serde(default)]
    pub reviewers: Option<Vec<String>>,
    #[serde(default)]
    pub required_approvals: Option<u32>,
    /// Optional snooze timestamp (ms since epoch); `<= 0` clears an active snooze.
    #[serde(default)]
    pub deferred_until_ms: Option<i64>,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskUpdateResp {
    pub task: TaskView,
    pub node: Node,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskGetReq {
    #[serde(default)]
    pub store: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub include_timeline: Option<bool>,
    #[serde(default)]
    pub timeline_limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskGetResp {
    pub task: TaskView,
    pub children: Vec<TaskView>,
    pub ancestors: Vec<TaskView>,
    pub depends_on: Vec<String>,
    pub relates_to: Vec<String>,
    pub derived_from: Vec<String>,
    pub readiness: TaskReadiness,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<StoreEvent>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskListView {
    #[default]
    Global,
    Explore,
    NeedsYou,
    Attention,
    All,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskListReq {
    pub store: Option<String>,
    pub view: Option<TaskListView>,
    pub focus: Option<String>,
    pub scope: Option<String>,
    pub status: Option<TaskStatus>,
    pub tag: Option<String>,
    pub owner: Option<String>,
    pub reviewer: Option<String>,
    pub channel: Option<String>,
    pub parent_id: Option<String>,
    pub include_archived: Option<bool>,
    pub q: Option<String>,
    pub cursor_ts: Option<i64>,
    pub cursor_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskListResp {
    pub tasks: Vec<TaskView>,
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor_ts: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskLinkReq {
    #[serde(default)]
    pub store: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub pin_parent: Option<bool>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub add_depends_on: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub remove_depends_on: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub add_origins: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub remove_origins: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub add_relates_to: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub remove_relates_to: Vec<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskLinkResp {
    pub task: TaskView,
    pub dag_epoch: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskDecideAction {
    #[default]
    Open,
    Resolve,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDecideReq {
    #[serde(default)]
    pub store: Option<String>,
    pub task_id: String,
    pub action: TaskDecideAction,
    #[serde(default)]
    pub kind: Option<DecisionKind>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub why_blocked: Option<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub options: Vec<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
    #[serde(default)]
    pub decider: Option<String>,
    #[serde(default)]
    pub decision_id: Option<String>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub resume_status: Option<TaskStatus>,
    #[serde(default)]
    pub inbox_id: Option<String>,
    /// Optional canonical typed `DecisionPacket` for `action = "open"` (validated at write time,
    /// including `recommended_option_id` FK and no raw `msg-<uuid>` / `node-<ts>` IDs).
    #[serde(default)]
    pub decision_packet: Option<DecisionPacket>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskDecideResp {
    pub task: TaskView,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrganizeAction {
    #[default]
    Run,
    Accept,
    Dismiss,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskOrganizeReq {
    pub store: Option<String>,
    pub action: Option<TaskOrganizeAction>,
    pub dry_run: Option<bool>,
    pub proposal_id: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskReadinessReq {
    #[serde(default)]
    pub store: Option<String>,
    pub task_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskMigrateReq {
    pub store: Option<String>,
    pub dry_run: Option<bool>,
    pub backfill_prose_origins: Option<bool>,
    /// When `true`, populate missing canonical `pending_change`/`submitted_change` from legacy
    /// `pending_cl`/`submitted_cl` without stripping the legacy keys (for rolling upgrades).
    pub preserve_legacy_change_fields: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskMigrateConflict {
    pub node_id: String,
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskMigrateResp {
    pub dry_run: bool,
    pub already_converged: bool,
    pub scanned_nodes: usize,
    pub writes: usize,
    pub migrated_tasks: usize,
    pub migrated_goals: usize,
    pub wrappers_archived: usize,
    pub wrappers_promoted: usize,
    pub edges_normalized: usize,
    pub rollups_updated: usize,
    #[serde(default)]
    pub change_fields_migrated: usize,
    pub max_seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<TaskMigrateConflict>,
}

