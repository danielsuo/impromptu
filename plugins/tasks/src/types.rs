//! Domain ontology, typed enums, constants, and structural helpers for `plugins/tasks`.

use impromptu_store::backend::{validate_id, validate_non_empty};
use impromptu_store::{normalize_tag, CommitOp, Node, Precondition};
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
pub const TASK_PULSE_NAME: &str = "task_pulse";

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
pub const PULSE_COLLECT_TASKS: &str = "pulse.collect.tasks";
pub const EVENT_PULSE_SIGNAL: &str = "pulse.signal";
pub const EVENT_PULSE_COLLECTED: &str = "pulse.collected";

const RESERVED_ID_PREFIXES: &[&str] = &["agent:", "human:", "state:", "channel:", "tool:"];

/// Unified 8-variant lifecycle status for both leaf and container tasks (`specs/tasks.md` §3.2).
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
    Archived,
}

impl TaskStatus {
    pub const ALL: [Self; 8] = [
        Self::Todo,
        Self::InProgress,
        Self::InReview,
        Self::Approved,
        Self::NeedsDecision,
        Self::Blocked,
        Self::Done,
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
            Self::Archived => "status:archived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Archived)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    #[default]
    Question,
    Choice,
    Approval,
    Escalation,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDecision {
    pub id: String,
    pub kind: DecisionKind,
    #[serde(default)]
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_blocked: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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
    pub blocking: Vec<BlockingDep>,
    pub unblocks_count: usize,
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
    body.get("status").and_then(Value::as_str).and_then(TaskStatus::parse)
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

pub fn has_open_decision(body: &Value) -> bool {
    body.get("decision").is_some_and(|v| !v.is_null())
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
/// registered via [`impromptu_store::register_known_node_kinds`]) that would violate single-kind
/// strict `GraphSchemaRegistry` enforcement if attached directly to a `task` node.
/// [`strip_managed_caller_tags`] namespaces these cleanly as `topic:<tag>`.
pub fn is_sibling_node_kind_tag(tag: &str) -> bool {
    if tag == TAG_TASK {
        return false;
    }
    impromptu_store::is_known_node_kind_tag(tag)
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
    store: Option<&impromptu_store::Store>,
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
                || store.is_some_and(|st| {
                    norm != TAG_TASK && st.has_registered_node_kind(&norm)
                })
            {
                out.insert(format!("{}{norm}", impromptu_store::TOPIC_TAG_PREFIX));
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
        owner: existing_owner.unwrap_or(actor).to_string(),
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
        owner: existing_owner.as_deref().unwrap_or(actor).to_string(),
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
    #[serde(default)]
    pub parked_reason: Option<String>,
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
    #[serde(default)]
    pub parked_reason: Option<String>,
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
    pub timeline: Vec<impromptu_store::StoreEvent>,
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

