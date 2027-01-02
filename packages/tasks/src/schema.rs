//! Strongly typed `TypedNode` and `TypedEdge` schemas for the single-owner `packages/tasks`
//! task, DAG, hierarchy, staffing, and review graph domain, registered into Store's O(1)
//! `ProtectedWrites` [`GraphSchemaRegistry`] (zero additional `store.commit.before` hooks).

use crate::types::{
    BlockedKind, TaskDecision, TaskDecisionRecord, TaskGrouping, TaskResolution, TaskRollup,
    TaskStatus, EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS,
    EDGE_KIND_CLAIMS, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO,
    EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY, EDGE_KIND_SUBTASK_OF,
    EDGE_KIND_SUPERSEDED_BY, EDGE_KIND_WORKING_ON, MAX_ACTIVE_FORM_CHARS, MAX_TASK_STEPS,
    MAX_TASK_STEP_CHARS, TAG_PARKED, TAG_PREFIX_CHANNEL, TAG_PREFIX_PRIORITY, TAG_PREFIX_WL,
    TAG_REVIEW, TAG_TASK, TAG_TASK_PROPOSAL,
};
use impromptu_core::state::{
    register_typed_edge_into, register_typed_node_into, ActorHandleKind, EdgeKind, EdgeSchema,
    FieldType, GraphSchemaProvider, GraphSchemaRegistry, GraphSchemaSink, Handle, NodeKind,
    NodeSchema, StoreBackend, StoreBackendExt, TypedEdge, TypedNode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;

fn default_priority() -> u8 {
    2
}

/// Canonical review verdict (`approve` -> `approves`, `changes` -> `requests_changes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    Changes,
}

impl ReviewVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Changes => "changes",
        }
    }

    pub const fn edge_kind(self) -> &'static str {
        match self {
            Self::Approve => EDGE_KIND_APPROVES,
            Self::Changes => EDGE_KIND_REQUESTS_CHANGES,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Approve => Self::Changes,
            Self::Changes => Self::Approve,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approve" => Some(Self::Approve),
            "changes" => Some(Self::Changes),
            _ => None,
        }
    }
}

impl fmt::Display for ReviewVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Strongly typed `task` graph node payload (`KIND = "task"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskGraphNode {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default = "default_priority")]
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
    pub goal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unbound: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_approvals: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<BlockedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<TaskResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_change: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_change: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<TaskDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_history: Vec<TaskDecisionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollup: Option<TaskRollup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouping: Option<TaskGrouping>,
    /// Canonical shared snooze deadline (positive epoch ms, bounded to 365 days).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    /// Canonical revision-fenced attention dismissal timestamp (positive epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_at_ms: Option<i64>,
    /// Canonical node version fence paired with `dismissed_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_rev: Option<u64>,
}

impl Default for TaskGraphNode {
    fn default() -> Self {
        Self {
            title: String::new(),
            summary: None,
            description: None,
            status: TaskStatus::Todo,
            priority: default_priority(),
            owner: None,
            channel: None,
            thread_id: None,
            goal_id: None,
            goal_title: None,
            goal_summary: None,
            allow_unbound: None,
            model: None,
            active_form: None,
            steps: Vec::new(),
            acceptance: Vec::new(),
            checks: Vec::new(),
            reviewers: Vec::new(),
            required_approvals: None,
            blocked_kind: None,
            blocked_reason: None,
            parked_reason: None,
            resolution: None,
            superseded_by: None,
            origin_message_id: None,
            origin_thread_id: None,
            file_scopes: Vec::new(),
            pending_change: None,
            submitted_change: None,
            decision: None,
            decision_history: Vec::new(),
            rollup: None,
            grouping: None,
            snoozed_until_ms: None,
            dismissed_at_ms: None,
            dismissed_rev: None,
        }
    }
}

pub fn task_node_kind() -> NodeKind {
    NodeKind::parse(TAG_TASK).expect("canonical 'task' NodeKind")
}

pub fn review_node_kind() -> NodeKind {
    NodeKind::parse(TAG_REVIEW).expect("canonical 'review' NodeKind")
}

pub fn task_proposal_node_kind() -> NodeKind {
    NodeKind::parse(TAG_TASK_PROPOSAL).expect("canonical 'task_proposal' NodeKind")
}

/// Resolves a task assignee or reviewer string (`"human:<id>"`, `"agent:<id>"`, `"role:<name>"`,
/// or bare `"<id>"` / `"@<id>"`) into a canonical actor [`Handle`] for [`AssignedToEdge`] and
/// [`ReviewByEdge`].
pub fn resolve_task_actor_handle(store: &dyn StoreBackend, raw: &str) -> Result<Handle, String> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() {
        return Err("actor handle must not be empty".into());
    }
    if trimmed.contains(':') {
        let parsed = Handle::parse(trimmed)?;
        return match parsed {
            Handle::Human(_) | Handle::Agent(_) | Handle::Role(_) => Ok(parsed),
            Handle::Node(other) => Err(format!(
                "staffing edge target '{raw}' must be human:<id>, agent:<id>, or role:<name>, not node:{other}"
            )),
        };
    }
    if let Ok(Some(node)) = store.node_get(&format!("human:{trimmed}")) {
        if !node.deleted {
            return Handle::parse(&format!("human:{trimmed}"));
        }
    }
    if let Ok(Some(node)) = store.node_get(trimmed) {
        if !node.deleted && node.tags.iter().any(|t| t.eq_ignore_ascii_case("human")) {
            return Handle::parse(&format!("human:{trimmed}"));
        }
    }
    Handle::parse(&format!("agent:{trimmed}"))
}

/// Canonicalizes a staffing principal (`"human:alice"`, `"agent:worker1"`, `"role:reviewer"`, or
/// bare `"worker1"` / `"@worker1"`) for comparison against `owner` / `reviewers` strings.
pub fn canonical_staffing_actor(store: &dyn StoreBackend, raw: &str) -> Result<String, String> {
    Ok(resolve_task_actor_handle(store, raw)?.as_str())
}

impl TypedNode for TaskGraphNode {
    const KIND: &'static str = TAG_TASK;

    fn schema() -> NodeSchema {
        NodeSchema::new(task_node_kind())
            .with_allowed_status_tags(TaskStatus::ALL.into_iter().map(TaskStatus::tag))
            .with_field_type("title", FieldType::NonEmptyString)
            .with_field_type("summary", FieldType::String)
            .with_field_type("description", FieldType::String)
            .with_field_type("status", FieldType::NonEmptyString)
            .with_field_type("priority", FieldType::Integer)
            .with_field_type("owner", FieldType::String)
            .with_field_type("channel", FieldType::String)
            .with_field_type("thread_id", FieldType::String)
            .with_field_type("discussion_thread_id", FieldType::String)
            .with_field_type("activity_thread_id", FieldType::String)
            .with_field_type("last_nudged_at_ms", FieldType::Integer)
            .with_field_type("owner_replied_at_ms", FieldType::Integer)
            .with_field_type("goal_id", FieldType::String)
            .with_field_type("goal_title", FieldType::String)
            .with_field_type("goal_summary", FieldType::String)
            .with_field_type("allow_unbound", FieldType::Boolean)
            .with_field_type("model", FieldType::String)
            .with_field_type("active_form", FieldType::String)
            .with_field_type("steps", FieldType::Array)
            .with_field_type("acceptance", FieldType::Array)
            .with_field_type("reviewers", FieldType::Array)
            .with_field_type("required_approvals", FieldType::Integer)
            .with_field_type("blocked_kind", FieldType::NonEmptyString)
            .with_field_type("blocked_reason", FieldType::String)
            .with_field_type("parked_reason", FieldType::String)
            .with_field_type("resolution", FieldType::String)
            .with_field_type("superseded_by", FieldType::String)
            .with_field_type("origin_message_id", FieldType::String)
            .with_field_type("origin_thread_id", FieldType::String)
            .with_field_type("file_scopes", FieldType::Array)
            .with_field_type("decision", FieldType::Object)
            .with_field_type("decision_history", FieldType::Array)
            .with_field_type("rollup", FieldType::Object)
            .with_field_type("grouping", FieldType::Object)
            .with_field_type("parent_lock", FieldType::Object)
            .with_field_type("snoozed_until_ms", FieldType::Integer)
            .with_field_type("dismissed_at_ms", FieldType::Integer)
            .with_field_type("dismissed_rev", FieldType::Integer)
            .with_json_schema(json!({
                "type": "object",
                "properties": {
                    "title": { "type": ["string", "null"], "minLength": 1 },
                    "status": {
                        "type": ["string", "null"],
                        "enum": [
                            "todo",
                            "in_progress",
                            "in_review",
                            "approved",
                            "needs_decision",
                            "blocked",
                            "done",
                            "archived",
                            "cancelled",
                            null
                        ]
                    },
                    "priority": { "type": ["integer", "null"], "minimum": 0, "maximum": 4 },
                    "required_approvals": { "type": ["integer", "null"], "minimum": 0 },
                    "active_form": {
                        "type": ["string", "null"],
                        "maxLength": MAX_ACTIVE_FORM_CHARS
                    },
                    "steps": {
                        "type": ["array", "null"],
                        "maxItems": MAX_TASK_STEPS,
                        "items": { "type": "string", "maxLength": MAX_TASK_STEP_CHARS }
                    },
                    "reviewers": {
                        "type": ["array", "null"],
                        "items": { "type": "string" }
                    },
                    "acceptance": {
                        "type": ["array", "null"],
                        "items": { "type": "string" }
                    },
                    "snoozed_until_ms": { "type": ["integer", "null"], "minimum": 1 },
                    "dismissed_at_ms": { "type": ["integer", "null"], "minimum": 1 },
                    "dismissed_rev": { "type": ["integer", "null"], "minimum": 1 }
                }
            }))
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut out = vec![
            self.status.tag().to_string(),
            format!("{TAG_PREFIX_PRIORITY}{}", self.priority),
        ];
        if let Some(ref ch) = self.channel {
            let trimmed = ch.trim();
            if !trimmed.is_empty() {
                out.push(format!("{TAG_PREFIX_CHANNEL}{}", trimmed.to_ascii_lowercase()));
            }
        }
        if let Some(ref model) = self.model {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                out.push(format!("{TAG_PREFIX_WL}model:{}", trimmed.to_ascii_lowercase()));
            }
        }
        if self.parked_reason.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            out.push(TAG_PARKED.to_string());
        }
        out
    }
}

/// Strongly typed `review` verdict record node (`KIND = "review"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewGraphNode {
    pub task_id: String,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<i64>,
}

impl TypedNode for ReviewGraphNode {
    const KIND: &'static str = TAG_REVIEW;

    fn schema() -> NodeSchema {
        NodeSchema::new(review_node_kind())
            .with_required_fields(["task_id", "verdict"])
            .with_field_type("task_id", FieldType::NonEmptyString)
            .with_field_type("verdict", FieldType::NonEmptyString)
            .with_field_type("reviewer", FieldType::NonEmptyString)
            .with_field_type("comment", FieldType::String)
            .with_field_type("defect_class", FieldType::NonEmptyString)
            .with_field_type("task_revision", FieldType::NonEmptyString)
            .with_field_type("task_version", FieldType::Integer)
            .with_field_type("task_post_version", FieldType::Integer)
            .with_field_type("task_status", FieldType::NonEmptyString)
            .with_field_type("task_updated_at_ms", FieldType::Integer)
            .with_field_type("pending_cl", FieldType::NonEmptyString)
            .with_field_type("created_ms", FieldType::Integer)
            .with_json_schema(json!({
                "type": "object",
                "required": ["task_id", "verdict"],
                "properties": {
                    "task_id": { "type": "string", "minLength": 1 },
                    "verdict": { "type": "string", "enum": ["approve", "changes"] }
                }
            }))
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut out = vec![format!("verdict:{}", self.verdict.as_str())];
        if let Some(ref dc) = self.defect_class {
            if !dc.is_empty() {
                out.push(format!("defect:{dc}"));
            }
        }
        out
    }
}

/// Strongly typed `task_proposal` organizer suggestion node (`KIND = "task_proposal"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskProposalGraphNode {
    pub title: String,
    pub rule: String,
    pub fingerprint: String,
    pub score: f64,
    #[serde(default)]
    pub member_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
}

impl TypedNode for TaskProposalGraphNode {
    const KIND: &'static str = TAG_TASK_PROPOSAL;

    fn schema() -> NodeSchema {
        NodeSchema::new(task_proposal_node_kind())
            .with_allowed_status_tags(["status:pending", "status:accepted", "status:dismissed"])
            .with_required_fields(["title", "rule", "fingerprint", "member_ids"])
            .with_field_type("title", FieldType::NonEmptyString)
            .with_field_type("rule", FieldType::NonEmptyString)
            .with_field_type("fingerprint", FieldType::NonEmptyString)
            .with_field_type("score", FieldType::Number)
            .with_field_type("member_ids", FieldType::Array)
            .with_field_type("created_at_ms", FieldType::Integer)
            .with_field_type("resolved_at_ms", FieldType::Integer)
            .with_field_type("resolved_by", FieldType::String)
            .with_field_type("container_id", FieldType::String)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec!["status:pending".to_string()]
    }
}

/// Typed subject-reference edge: `<review|message|artifact> --about--> <target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AboutEdge;

impl TypedEdge for AboutEdge {
    const KIND: &'static str = EDGE_KIND_ABOUT;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

fn edge_kind(raw: &'static str) -> EdgeKind {
    EdgeKind::parse(raw).expect("canonical tasks EdgeKind")
}

/// Directed prerequisite DAG edge: `<dependent> --depends_on--> node:<prerequisite>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DependsOnEdge;

impl TypedEdge for DependsOnEdge {
    const KIND: &'static str = EDGE_KIND_DEPENDS_ON;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Inverse prerequisite DAG edge: `<blocker> --blocks--> node:<dependent>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlocksEdge;

impl TypedEdge for BlocksEdge {
    const KIND: &'static str = EDGE_KIND_BLOCKS;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Containment hierarchy edge: `<child_task> --subtask_of--> node:<parent_task>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubtaskOfEdge;

impl TypedEdge for SubtaskOfEdge {
    const KIND: &'static str = EDGE_KIND_SUBTASK_OF;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), [task_node_kind()], [task_node_kind()])
    }
}

/// Provenance edge: `<derived> --derived_from--> <origin>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DerivedFromEdge;

impl TypedEdge for DerivedFromEdge {
    const KIND: &'static str = EDGE_KIND_DERIVED_FROM;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Non-blocking associative edge: `<src> --relates_to--> <dst>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelatesToEdge;

impl TypedEdge for RelatesToEdge {
    const KIND: &'static str = EDGE_KIND_RELATES_TO;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Supersession/dedup edge: `<old> --superseded_by--> node:<replacement>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SupersededByEdge;

impl TypedEdge for SupersededByEdge {
    const KIND: &'static str = EDGE_KIND_SUPERSEDED_BY;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Canonical single-owner task staffing edge: `<task> --assigned_to--> <human|agent|role>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AssignedToEdge;

impl TypedEdge for AssignedToEdge {
    const KIND: &'static str = EDGE_KIND_ASSIGNED_TO;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_to_actors([
                ActorHandleKind::Human,
                ActorHandleKind::Agent,
                ActorHandleKind::Role,
            ])
    }
}

/// Canonical reviewer assignment edge: `<task> --review_by--> <human|agent|role>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReviewByEdge;

impl TypedEdge for ReviewByEdge {
    const KIND: &'static str = EDGE_KIND_REVIEW_BY;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_to_actors([
                ActorHandleKind::Human,
                ActorHandleKind::Agent,
                ActorHandleKind::Role,
            ])
    }
}

/// Active work-claim edge: `<human|agent> --working_on--> node:<task>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkingOnEdge;

impl TypedEdge for WorkingOnEdge {
    const KIND: &'static str = EDGE_KIND_WORKING_ON;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Dispatcher/worker claim edge: `<human|agent> --claims--> node:<task>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaimsEdge;

impl TypedEdge for ClaimsEdge {
    const KIND: &'static str = EDGE_KIND_CLAIMS;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Structured review approval edge: `<human|agent> --approves--> node:<task>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApprovesEdge;

impl TypedEdge for ApprovesEdge {
    const KIND: &'static str = EDGE_KIND_APPROVES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Structured review change-request edge: `<human|agent> --requests_changes--> node:<task>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestsChangesEdge;

impl TypedEdge for RequestsChangesEdge {
    const KIND: &'static str = EDGE_KIND_REQUESTS_CHANGES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

fn register_typed_node_idempotent<T: TypedNode>(
    reg: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    if let Some(existing) = reg.node_schema(T::KIND) {
        let want = T::schema();
        if existing.kind == want.kind
            && existing.required_fields == want.required_fields
            && existing.field_types == want.field_types
            && existing.deny_unknown_fields == want.deny_unknown_fields
            && existing.allowed_status_tags == want.allowed_status_tags
            && existing.require_status_tag == want.require_status_tag
            && existing.json_schema == want.json_schema
        {
            return Ok(());
        }
    }
    register_typed_node_into::<T>(reg)
}

fn register_typed_edge_idempotent<E: TypedEdge>(
    reg: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    if let Some(existing) = reg.edge_schema(E::KIND) {
        if *existing == E::schema() {
            return Ok(());
        }
    }
    register_typed_edge_into::<E>(reg)
}

/// Strongly typed `task_seq` monotonic ID watermark node (`tasks:seq`, `KIND = "task_seq"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSeqGraphNode {
    pub max_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

impl TypedNode for TaskSeqGraphNode {
    const KIND: &'static str = "task_seq";

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::new(Self::KIND).expect("valid static NodeKind"))
            .with_required_fields(["max_seq"])
            .with_field_type("max_seq", FieldType::Integer)
            .with_field_type("updated_at_ms", FieldType::Integer)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec!["state".to_string()]
    }
}

/// Strongly typed `task_dag_epoch` CAS counter node (`tasks:dag_epoch`, `KIND = "task_dag_epoch"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDagEpochGraphNode {
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

impl TypedNode for TaskDagEpochGraphNode {
    const KIND: &'static str = "task_dag_epoch";

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::new(Self::KIND).expect("valid static NodeKind"))
            .with_required_fields(["epoch"])
            .with_field_type("epoch", FieldType::Integer)
            .with_field_type("updated_at_ms", FieldType::Integer)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec!["state".to_string()]
    }
}

/// Strongly typed `defect_rollup` shift-left review counter node (`KIND = "defect_rollup"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDefectRollupGraphNode {
    pub defect_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
}

impl TypedNode for TaskDefectRollupGraphNode {
    const KIND: &'static str = "defect_rollup";

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::new(Self::KIND).expect("valid static NodeKind"))
            .with_required_fields(["defect_class"])
            .with_field_type("defect_class", FieldType::NonEmptyString)
            .with_field_type("count", FieldType::Integer)
            .with_field_type("threshold", FieldType::Integer)
            .with_field_type("shift_left", FieldType::Boolean)
            .with_field_type("task_ids", FieldType::Array)
            .with_field_type("review_ids", FieldType::Array)
            .with_field_type("reviewers", FieldType::Array)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec!["state".to_string()]
    }
}

/// Idempotency marker node persisted at `id = "tasks:migration_v1"` by `task_migrate`
/// (`KIND = "task_migration"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskMigrationGraphNode {
    pub version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<Value>,
}

impl TypedNode for TaskMigrationGraphNode {
    const KIND: &'static str = crate::types::TAG_TASK_MIGRATION;

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::new(Self::KIND).expect("valid static NodeKind"))
            .with_required_fields(["version"])
            .with_field_type("version", FieldType::Integer)
            .with_field_type("migrated_at_ms", FieldType::Integer)
            .with_field_type("max_seq", FieldType::Integer)
            .with_field_type("conflicts", FieldType::Array)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec![crate::types::TAG_STATE.to_string()]
    }
}

/// Idempotently registers all `packages/tasks` [`TypedNode`] and [`TypedEdge`] schemas into `reg`.
pub fn register_tasks_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_tasks_graph_schemas_into(reg)
}

/// Idempotently registers all `packages/tasks` [`TypedNode`] and [`TypedEdge`] schemas into `reg`.
pub(crate) fn register_tasks_graph_schemas_into(reg: &mut dyn GraphSchemaSink) -> Result<(), String> {
    register_typed_node_idempotent::<TaskGraphNode>(reg)?;
    register_typed_node_idempotent::<ReviewGraphNode>(reg)?;
    register_typed_node_idempotent::<TaskProposalGraphNode>(reg)?;
    register_typed_node_idempotent::<TaskSeqGraphNode>(reg)?;
    register_typed_node_idempotent::<TaskDagEpochGraphNode>(reg)?;
    register_typed_node_idempotent::<TaskMigrationGraphNode>(reg)?;
    register_typed_node_idempotent::<TaskDefectRollupGraphNode>(reg)?;

    register_typed_edge_idempotent::<DependsOnEdge>(reg)?;
    register_typed_edge_idempotent::<BlocksEdge>(reg)?;
    register_typed_edge_idempotent::<SubtaskOfEdge>(reg)?;
    register_typed_edge_idempotent::<DerivedFromEdge>(reg)?;
    register_typed_edge_idempotent::<RelatesToEdge>(reg)?;
    register_typed_edge_idempotent::<SupersededByEdge>(reg)?;
    register_typed_edge_idempotent::<AboutEdge>(reg)?;
    register_typed_edge_idempotent::<AssignedToEdge>(reg)?;
    register_typed_edge_idempotent::<ReviewByEdge>(reg)?;
    register_typed_edge_idempotent::<WorkingOnEdge>(reg)?;
    register_typed_edge_idempotent::<ClaimsEdge>(reg)?;
    register_typed_edge_idempotent::<ApprovesEdge>(reg)?;
    register_typed_edge_idempotent::<RequestsChangesEdge>(reg)?;
    Ok(())
}

/// [`GraphSchemaProvider`] registering all task, DAG, hierarchy, staffing, and review schemas
/// into Store's O(1) `ProtectedWrites` validation pass (zero extra `store.commit.before` hooks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TasksSchemaProvider;

impl GraphSchemaProvider for TasksSchemaProvider {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_tasks_graph_schemas_into(sink)
    }
}
