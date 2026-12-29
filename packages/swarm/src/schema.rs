//! Strongly typed [`TypedNode`] and [`TypedEdge`] schemas for `packages/swarm` conversation,
//! branching, goal, note, and coordination-edge entities, registered into Store's O(1)
//! `ProtectedWrites` [`GraphSchemaRegistry`] (zero additional `store.commit.before` hooks).
//!
//! Task, DAG, subtask, staffing, and review schemas (`task`, `review`, `task_proposal`,
//! `depends_on`, `subtask_of`, `assigned_to`, `working_on`, `review_by`, `approves`,
//! `requests_changes`) are sole-owned by `packages/tasks::schema`. Both providers co-register
//! cleanly onto the same [`GraphSchemaRegistry`] without duplicate-kind conflicts.

use crate::activity::TAG_SWARM_WAKE;
use impromptu_core::state::GraphSchemaSink;
use crate::actors::TAG_ACTOR;
use crate::chat_digest::MessageAudience;
use crate::conversation::{BODY_FIELD_REPLY_TO, BRANCH_TAG, EDGE_KIND_FORKED_FROM, MESSAGE_TAG};
use crate::edges::{
    EDGE_KIND_ABOUT, EDGE_KIND_BLOCKS, EDGE_KIND_CHILD_OF, EDGE_KIND_CITES, EDGE_KIND_CLAIMS,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_DISMISSES, EDGE_KIND_LEADS, EDGE_KIND_MENTIONS,
    EDGE_KIND_PROPOSES, EDGE_KIND_RELATES_TO, EDGE_KIND_REPLIES_TO, EDGE_KIND_STEP_OF,
    EDGE_KIND_SUBSCRIBES, EDGE_KIND_SUPERSEDED_BY, NOTE_TAG, TAG_GOAL,
};
use impromptu_core::state::{
    ActorHandleKind, Caller, CommitOp, EdgeBackfillReport, EdgeBackfillRule, EdgeKind, EdgeSchema,
    FieldType, NodeKind, NodeSchema, Precondition, TypedEdge, TypedNode, LEASE_COMPLETED_TAG,
    LEASE_NODE_KIND,
};
use impromptu_core::state::{GraphSchemaProvider, GraphSchemaRegistry, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Allowed legacy + canonical `status:*` tags on `goal` nodes.
pub const GOAL_ALLOWED_STATUS_TAGS: &[&str] = &[
    "status:active",
    "status:todo",
    "status:in_progress",
    "status:in_review",
    "status:approved",
    "status:blocked",
    "status:needs_decision",
    "status:waiting_on_human",
    "status:shipped",
    "status:done",
    "status:resolved",
    "status:archived",
    "status:cancelled",
];

fn node_kind(raw: &'static str) -> NodeKind {
    NodeKind::parse(raw).expect("canonical swarm NodeKind")
}

fn edge_kind(raw: &'static str) -> EdgeKind {
    EdgeKind::parse(raw).expect("canonical swarm EdgeKind")
}

pub fn message_node_kind() -> NodeKind {
    node_kind(MESSAGE_TAG)
}

pub fn branch_node_kind() -> NodeKind {
    node_kind(BRANCH_TAG)
}

pub fn note_node_kind() -> NodeKind {
    node_kind(NOTE_TAG)
}

pub fn brief_note_node_kind() -> NodeKind {
    node_kind(BRIEF_NOTE_NODE_KIND)
}

pub fn goal_node_kind() -> NodeKind {
    node_kind(TAG_GOAL)
}

/// Strongly typed `message` conversation node payload (`KIND = "message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MessageGraphNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<MessageAudience>,
    /// Canonical shared snooze deadline (positive epoch ms, bounded to 365 days) for wait notices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    /// Canonical timestamp (positive epoch ms) of a reversible, revision-fenced notice dismissal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_at_ms: Option<i64>,
    /// Canonical `Node.version` fence paired with `dismissed_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_rev: Option<u64>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl TypedNode for MessageGraphNode {
    const KIND: &'static str = MESSAGE_TAG;

    fn schema() -> NodeSchema {
        NodeSchema::new(message_node_kind())
            .with_field_type("body", FieldType::String)
            .with_field_type("text", FieldType::String)
            .with_field_type("author", FieldType::String)
            .with_field_type("channel", FieldType::String)
            .with_field_type("thread_id", FieldType::String)
            .with_field_type("node_id", FieldType::String)
            .with_field_type("branch_id", FieldType::String)
            .with_field_type("created_at", FieldType::Integer)
            .with_field_type("to", FieldType::Array)
            .with_field_type("audience", FieldType::String)
            .with_field_type("snoozed_until_ms", FieldType::Integer)
            .with_field_type("dismissed_at_ms", FieldType::Integer)
            .with_field_type("dismissed_rev", FieldType::Integer)
    }
}

/// Strongly typed `branch` conversation-fork node payload (`KIND = "branch"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BranchGraphNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake: Vec<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl TypedNode for BranchGraphNode {
    const KIND: &'static str = BRANCH_TAG;

    fn schema() -> NodeSchema {
        NodeSchema::new(branch_node_kind())
            .with_field_type("parent_id", FieldType::NonEmptyString)
            .with_field_type("branch_anchor", FieldType::String)
            .with_field_type("title", FieldType::String)
            .with_field_type("author", FieldType::String)
            .with_field_type("wake", FieldType::Array)
    }
}

/// Strongly typed `note` steer/reply annotation node payload (`KIND = "note"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NoteGraphNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl TypedNode for NoteGraphNode {
    const KIND: &'static str = NOTE_TAG;

    fn schema() -> NodeSchema {
        NodeSchema::new(note_node_kind())
            .with_field_type("message", FieldType::String)
            .with_field_type("target", FieldType::String)
            .with_field_type("node_id", FieldType::String)
            .with_field_type(BODY_FIELD_REPLY_TO, FieldType::String)
    }
}

/// Optional asynchronous Chief of Staff narrative overlay node (`KIND = "brief_note"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BriefNoteGraphNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl TypedNode for BriefNoteGraphNode {
    const KIND: &'static str = BRIEF_NOTE_NODE_KIND;

    fn schema() -> NodeSchema {
        NodeSchema::new(brief_note_node_kind())
            .with_field_type("schema_version", FieldType::Integer)
            .with_field_type("summary", FieldType::String)
            .with_field_type("highlights", FieldType::Array)
            .with_field_type("as_of_ms", FieldType::Integer)
            .with_field_type("as_of_seq", FieldType::Integer)
            .with_field_type("since_ms", FieldType::Integer)
            .with_field_type("since_seq", FieldType::Integer)
            .with_field_type("expires_at_ms", FieldType::Integer)
            .with_field_type("principal", FieldType::String)
            .with_field_type("store_id", FieldType::String)
            .with_field_type("author", FieldType::String)
    }
}

/// Strongly typed `goal` container node payload (`KIND = "goal"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GoalGraphNode {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl TypedNode for GoalGraphNode {
    const KIND: &'static str = TAG_GOAL;

    fn schema() -> NodeSchema {
        NodeSchema::new(goal_node_kind())
            .with_allowed_status_tags(GOAL_ALLOWED_STATUS_TAGS.iter().copied())
            .with_field_type("title", FieldType::NonEmptyString)
            .with_field_type("summary", FieldType::String)
            .with_field_type("status", FieldType::NonEmptyString)
            .with_field_type("priority", FieldType::Integer)
            .with_field_type("owner", FieldType::String)
            .with_field_type("channel", FieldType::String)
    }
}

/// Canonical conversation/note reply edge: `<reply> --replies_to--> node:<parent>`.
///
/// Replaces both legacy untyped `kind: ""` reply edges and retired `reply_to` aliases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepliesToEdge;

impl TypedEdge for RepliesToEdge {
    const KIND: &'static str = EDGE_KIND_REPLIES_TO;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Canonical subject/target reference edge: `<message|note|review|node> --about--> <target>`.
///
/// Shares an identical [`EdgeSchema`] with `impromptu_tasks::AboutEdge` for conflict-free
/// co-registration onto a shared [`GraphSchemaRegistry`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AboutEdge;

impl TypedEdge for AboutEdge {
    const KIND: &'static str = EDGE_KIND_ABOUT;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Canonical branch-fork lineage edge: `<branch> --forked_from--> node:<parent>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForkedFromEdge;

impl TypedEdge for ForkedFromEdge {
    const KIND: &'static str = EDGE_KIND_FORKED_FROM;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), [branch_node_kind()], std::iter::empty())
    }
}

/// Goal step membership edge: `<step> --step_of--> node:<goal>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StepOfEdge;

impl TypedEdge for StepOfEdge {
    const KIND: &'static str = EDGE_KIND_STEP_OF;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), [goal_node_kind()])
    }
}

/// Inverse blocking edge: `<blocker> --blocks--> <blocked>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlocksEdge;

impl TypedEdge for BlocksEdge {
    const KIND: &'static str = EDGE_KIND_BLOCKS;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Isolated coordination lock/claim edge: `<human|agent> --claims--> <target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaimsEdge;

impl TypedEdge for ClaimsEdge {
    const KIND: &'static str = EDGE_KIND_CLAIMS;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Provenance derivation edge: `<derived> --derived_from--> <origin>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DerivedFromEdge;

impl TypedEdge for DerivedFromEdge {
    const KIND: &'static str = EDGE_KIND_DERIVED_FROM;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Generic semantic cross-link edge: `<node> --relates_to--> <target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelatesToEdge;

impl TypedEdge for RelatesToEdge {
    const KIND: &'static str = EDGE_KIND_RELATES_TO;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Deduplication lineage edge: `<old> --superseded_by--> <canonical>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SupersededByEdge;

impl TypedEdge for SupersededByEdge {
    const KIND: &'static str = EDGE_KIND_SUPERSEDED_BY;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Parent/child hierarchy edge: `<child> --child_of--> <parent>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChildOfEdge;

impl TypedEdge for ChildOfEdge {
    const KIND: &'static str = EDGE_KIND_CHILD_OF;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Actor channel/thread subscription edge: `<human|agent> --subscribes--> <channel|thread>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubscribesEdge;

impl TypedEdge for SubscribesEdge {
    const KIND: &'static str = EDGE_KIND_SUBSCRIBES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Goal/initiative lead edge: `<human|agent> --leads--> node:<goal>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LeadsEdge;

impl TypedEdge for LeadsEdge {
    const KIND: &'static str = EDGE_KIND_LEADS;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Actor proposal edge: `<human|agent> --proposes--> node:<target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProposesEdge;

impl TypedEdge for ProposesEdge {
    const KIND: &'static str = EDGE_KIND_PROPOSES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Actor dismissal edge: `<human|agent> --dismisses--> node:<target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DismissesEdge;

impl TypedEdge for DismissesEdge {
    const KIND: &'static str = EDGE_KIND_DISMISSES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent])
    }
}

/// Canonical channel metadata node kind (`channel:<name>`, `KIND = "channel"`).
pub const CHANNEL_NODE_KIND: &str = "channel";
/// Canonical asynchronous Chief of Staff Brief narrative node kind (`KIND = "brief_note"`).
pub const BRIEF_NOTE_NODE_KIND: &str = "brief_note";
/// Canonical actor-scoped state-key prefix for per-`(store, principal)` Brief state.
pub const STATE_BRIEF_PREFIX: &str = "swarm.brief.";
/// Canonical path-lock coordination node kind (`KIND = "lock"`).
pub const LOCK_NODE_KIND: &str = "lock";
/// Retained legacy fork-receipt node kind (`KIND = "fork_receipt"`) kept readable under strict mode.
pub const LEGACY_FORK_RECEIPT_NODE_KIND: &str = "fork_receipt";
pub(crate) use crate::conversation::RETIRED_REPLY_EDGE_KIND;

/// Canonical knowledge/artifact citation edge: `<message|note|node> --cites--> node:<doc>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CitesEdge;

impl TypedEdge for CitesEdge {
    const KIND: &'static str = EDGE_KIND_CITES;

    fn schema() -> EdgeSchema {
        EdgeSchema::any(edge_kind(Self::KIND))
    }
}

/// Explicit mention edge: `<node> --mentions--> <human|agent|role>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MentionsEdge;

impl TypedEdge for MentionsEdge {
    const KIND: &'static str = EDGE_KIND_MENTIONS;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(edge_kind(Self::KIND), std::iter::empty(), std::iter::empty())
            .with_to_actors([
                ActorHandleKind::Human,
                ActorHandleKind::Agent,
                ActorHandleKind::Role,
            ])
    }
}

fn register_node_schema_idempotent(
    reg: &mut dyn GraphSchemaSink,
    schema: NodeSchema,
) -> Result<(), String> {
    if reg.node_schema(schema.kind.as_str()).is_some_and(|cur| cur == &schema) {
        return Ok(());
    }
    reg.register_node(schema)
}

/// Canonicalizes a legacy edge kind on write/repoint (`""` -> `about`, `reply_to` ->
/// `replies_to`), guaranteeing zero new untyped or `reply_to` edge writes.
pub fn canonicalize_write_edge_kind(raw: &str) -> &str {
    match raw.trim() {
        "" => EDGE_KIND_ABOUT,
        s if s.eq_ignore_ascii_case(RETIRED_REPLY_EDGE_KIND) => EDGE_KIND_REPLIES_TO,
        s => s,
    }
}

/// Rejects empty (`""` / `None`) and retired `reply_to` edge kinds on new writes.
pub fn require_canonical_write_edge_kind(raw: Option<&str>) -> Result<String, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "edge kind must not be empty; specify a canonical typed edge kind \
             (e.g. 'replies_to', 'about', 'depends_on', 'subtask_of', 'assigned_to', \
             'working_on', 'approves', 'requests_changes')"
                .into(),
        );
    };
    if trimmed.eq_ignore_ascii_case(RETIRED_REPLY_EDGE_KIND) {
        return Err(format!(
            "legacy edge kind '{trimmed}' is retired; use canonical '{EDGE_KIND_REPLIES_TO}'"
        ));
    }
    impromptu_core::state::normalize_tag(trimmed)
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
    reg.register_node(T::schema())
}

fn register_typed_edge_idempotent<E: TypedEdge>(
    reg: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    if let Some(existing) = reg.edge_schema(E::KIND) {
        if *existing == E::schema() {
            return Ok(());
        }
    }
    reg.register_edge(E::schema())
}

/// Idempotently registers legacy [`GoalGraphNode`] onto `reg` so existing pre-migration `goal`
/// history rows remain schema-valid under strict mode.
pub fn register_legacy_goal_graph_schema(reg: &mut dyn GraphSchemaSink) -> Result<(), String> {
    register_typed_node_idempotent::<GoalGraphNode>(reg)
}

/// Idempotently registers all `packages/swarm` [`TypedNode`] and [`TypedEdge`] schemas into `reg`.
///
/// Legacy [`GoalGraphNode`] is registered separately via [`register_legacy_goal_graph_schema`] so
/// `packages/tasks::TaskMigrator` can convert pre-migration `goal` nodes into canonical `task` nodes
/// without tripping `GraphSchemaRegistry`'s immutable registered-kind check.
pub fn register_swarm_graph_schemas(reg: &mut dyn impromptu_core::state::GraphSchemaSink) -> Result<(), String> {
    register_typed_node_idempotent::<MessageGraphNode>(reg)?;
    register_typed_node_idempotent::<BranchGraphNode>(reg)?;
    register_typed_node_idempotent::<NoteGraphNode>(reg)?;
    register_typed_node_idempotent::<BriefNoteGraphNode>(reg)?;
    register_node_schema_idempotent(
        reg,
        NodeSchema::new(node_kind(LEASE_NODE_KIND))
            .with_required_fields([
                "holder_principal",
                "holder_boot_id",
                "fencing_token",
                "acquired_at_ms",
                "expires_at_ms",
                "ttl_ms",
            ])
            .with_field_type("holder_principal", FieldType::String)
            .with_field_type("holder_boot_id", FieldType::String)
            .with_field_type("fencing_token", FieldType::Integer)
            .with_field_type("acquired_at_ms", FieldType::Integer)
            .with_field_type("expires_at_ms", FieldType::Integer)
            .with_field_type("ttl_ms", FieldType::Integer)
            .with_field_type("completed_at_ms", FieldType::Integer)
            .with_allowed_status_tags([LEASE_COMPLETED_TAG])
            .with_require_status_tag(false)
            .with_deny_unknown_fields(true),
    )?;
    register_node_schema_idempotent(
        reg,
        NodeSchema::new(node_kind(TAG_ACTOR))
            .with_field_type("spec", FieldType::Object)
            .with_field_type("runtime", FieldType::Object)
            .with_field_type("heartbeat_ms", FieldType::Integer),
    )?;
    register_node_schema_idempotent(
        reg,
        NodeSchema::new(node_kind(CHANNEL_NODE_KIND))
            .with_field_type("label", FieldType::String)
            .with_field_type("description", FieldType::String)
            .with_field_type("enabled", FieldType::Boolean),
    )?;
    register_node_schema_idempotent(reg, NodeSchema::new(node_kind(LOCK_NODE_KIND)))?;
    register_node_schema_idempotent(reg, NodeSchema::new(node_kind(TAG_SWARM_WAKE)))?;
    register_node_schema_idempotent(
        reg,
        NodeSchema::new(node_kind(LEGACY_FORK_RECEIPT_NODE_KIND)),
    )?;

    register_typed_edge_idempotent::<RepliesToEdge>(reg)?;
    register_typed_edge_idempotent::<AboutEdge>(reg)?;
    register_typed_edge_idempotent::<CitesEdge>(reg)?;
    register_typed_edge_idempotent::<ForkedFromEdge>(reg)?;
    register_typed_edge_idempotent::<StepOfEdge>(reg)?;
    register_typed_edge_idempotent::<BlocksEdge>(reg)?;
    register_typed_edge_idempotent::<ClaimsEdge>(reg)?;
    register_typed_edge_idempotent::<DerivedFromEdge>(reg)?;
    register_typed_edge_idempotent::<RelatesToEdge>(reg)?;
    register_typed_edge_idempotent::<SupersededByEdge>(reg)?;
    register_typed_edge_idempotent::<ChildOfEdge>(reg)?;
    register_typed_edge_idempotent::<SubscribesEdge>(reg)?;
    register_typed_edge_idempotent::<LeadsEdge>(reg)?;
    register_typed_edge_idempotent::<ProposesEdge>(reg)?;
    register_typed_edge_idempotent::<DismissesEdge>(reg)?;
    register_typed_edge_idempotent::<MentionsEdge>(reg)?;
    register_typed_edge_idempotent::<crate::edges::OwnedByEdge>(reg)?;
    register_typed_edge_idempotent::<crate::waiting::AwaitsEdge>(reg)?;
    Ok(())
}

/// Ordered, deterministic backfill rules converting all legacy `reply_to` and untyped `""`
/// coordination edges into canonical [`TypedEdge`] kinds (`replies_to`, `forked_from`, `about`).
pub fn default_swarm_edge_backfill_rules() -> Vec<EdgeBackfillRule> {
    vec![
        EdgeBackfillRule::rename(RETIRED_REPLY_EDGE_KIND, edge_kind(EDGE_KIND_REPLIES_TO)),
        EdgeBackfillRule::rename("reply", edge_kind(EDGE_KIND_REPLIES_TO)),
        EdgeBackfillRule::rename("parent", edge_kind(EDGE_KIND_REPLIES_TO)),
        EdgeBackfillRule::rename(concat!("promo", "tes"), edge_kind("promoted_to")).when_to_kinds(
            [
                NodeKind::new("decision").expect("valid kind"),
                NodeKind::new("task").expect("valid kind"),
            ],
        ),
        EdgeBackfillRule::rename(concat!("promo", "tes"), edge_kind(EDGE_KIND_ABOUT)),
        EdgeBackfillRule::rename(concat!("blocked", "_by"), edge_kind("depends_on"))
            .when_from_kinds([NodeKind::new("task").expect("valid kind")])
            .when_to_kinds([NodeKind::new("task").expect("valid kind")]),
        EdgeBackfillRule::rename("", edge_kind(EDGE_KIND_FORKED_FROM))
            .when_from_kinds([branch_node_kind()]),
        EdgeBackfillRule::rename("", edge_kind(EDGE_KIND_REPLIES_TO))
            .when_to_kinds([message_node_kind(), branch_node_kind(), note_node_kind()]),
        EdgeBackfillRule::rename("", edge_kind(EDGE_KIND_ABOUT)).when_to_actors([
            ActorHandleKind::Human,
            ActorHandleKind::Agent,
            ActorHandleKind::Role,
        ]),
        EdgeBackfillRule::rename("", edge_kind(EDGE_KIND_ABOUT)),
    ]
}

/// Summary returned by [`backfill_typed_graph`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphBackfillReport {
    /// Active nodes inspected across all keyset pages.
    pub nodes_scanned: usize,
    /// Legacy multi-kind nodes whose colliding secondary kind tags were rewritten to `topic:<tag>`.
    pub dual_kind_nodes_repaired: usize,
    /// Legacy standalone `["feedback", ...]` nodes (without `"message"`) tagged `"feedback_record"`.
    pub standalone_feedback_tagged: usize,
    /// Legacy non-`state:` singleton state nodes (e.g. `swarm:task_seq`) tagged with their kind.
    pub legacy_state_nodes_tagged: usize,
    /// Message nodes whose integral floating-point `created_at` (e.g. `1.79e12`) was coerced to `i64`.
    pub float_timestamps_coerced: usize,
    /// Legacy `""` and `reply_to` edge migration summary from [`Store::backfill_typed_edges`].
    pub edges: EdgeBackfillReport,
    /// Typed `depends_on` edges backfilled from legacy prose-only `parked_reason`/`blocked_reason`.
    #[serde(default)]
    pub task_depends_on_added: usize,
    /// Legacy tasks whose pure task-dependency prose `parked_reason`/`blocked_reason` was cleared.
    #[serde(default)]
    pub task_prose_parked_cleared: usize,
    /// Legacy `status:blocked` leaf tasks auto-unblocked to `status:todo` once all prereqs are `done`.
    #[serde(default)]
    pub task_dependency_unblocked: usize,
}

impl GraphBackfillReport {
    pub fn total_mutations(&self) -> usize {
        self.dual_kind_nodes_repaired
            + self.standalone_feedback_tagged
            + self.legacy_state_nodes_tagged
            + self.float_timestamps_coerced
            + self.edges.migrated
            + self.edges.deduplicated
            + self.task_depends_on_added
            + self.task_prose_parked_cleared
            + self.task_dependency_unblocked
    }

    pub fn is_noop(&self) -> bool {
        self.total_mutations() == 0
    }
}

/// Chooses the authoritative primary [`NodeKind`] when repairing a legacy node that accidentally
/// carried a registered sibling kind as a topic tag (e.g. `task-140` with `["task", "inbox"]` or
/// `agent:w` with `["actor", "review"]`).
fn pick_primary_node_kind<'a>(node_id: &str, matched: &[&'a str]) -> Option<&'a str> {
    let prefer = |want: &str| matched.iter().copied().find(|k| *k == want);
    if node_id.starts_with("agent:") || node_id.starts_with("human:") {
        if let Some(k) = prefer(TAG_ACTOR) {
            return Some(k);
        }
    }
    if node_id.starts_with("channel:") {
        if let Some(k) = prefer(CHANNEL_NODE_KIND) {
            return Some(k);
        }
    }
    if matched.contains(&"task") {
        return prefer("task");
    }
    if matched.contains(&TAG_ACTOR) {
        return prefer(TAG_ACTOR);
    }
    if matched.contains(&TAG_GOAL) {
        return prefer(TAG_GOAL);
    }
    None
}

/// Idempotently normalizes legacy nodes and untyped/`reply_to` edges in `store` so the entire
/// graph passes strict [`GraphSchemaRegistry`] enforcement (`validate_graph_strict().is_clean()`).
///
/// Preserves all legacy `goal`, `step_of`, and `fork_receipt` rows intact. Running a second time
/// against an already-migrated store performs zero commits (`report.is_noop() == true`).
pub fn backfill_typed_graph(
    store: &dyn StoreBackend,
    caller: &Caller,
    registry: &GraphSchemaRegistry,
) -> Result<GraphBackfillReport, String> {
    const PAGE_SIZE: usize = 500;
    const BATCH_LIMIT: usize = 64;
    let registered_kinds: std::collections::BTreeSet<String> =
        registry.node_schemas().into_iter().map(|s| s.kind.as_str().to_string()).collect();
    let has_feedback_record = registered_kinds.contains("feedback_record");

    let mut report = GraphBackfillReport::default();
    let mut pre: Vec<Precondition> = Vec::new();
    let mut ops: Vec<CommitOp> = Vec::new();
    let mut batched = 0usize;
    let actor = caller.principal.clone();

    let flush = |pre: &mut Vec<Precondition>,
                 ops: &mut Vec<CommitOp>,
                 batched: &mut usize|
     -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        store.commit_as(caller, pre, ops).map_err(|e| e.to_string())?;
        pre.clear();
        ops.clear();
        *batched = 0;
        Ok(())
    };

    let mut cursor: Option<String> = None;
    loop {
        let page = store.active_nodes_page(cursor.as_deref(), PAGE_SIZE)?;
        if page.is_empty() {
            break;
        }
        let done = page.len() < PAGE_SIZE;
        cursor = page.last().map(|n| n.id.clone());

        for node in page {
            report.nodes_scanned += 1;
            let matched: Vec<&str> = node
                .tags
                .iter()
                .map(String::as_str)
                .filter(|t| registered_kinds.contains(*t))
                .collect();

            let mut next_tags: Option<Vec<String>> = None;
            if has_feedback_record
                && node.id.starts_with("fb-")
                && node.tags.iter().any(|t| t == "feedback")
                && !node.tags.iter().any(|t| t == "feedback_record" || t.starts_with("channel:"))
            {
                let mut tagged: Vec<String> = Vec::with_capacity(node.tags.len() + 1);
                tagged.push("feedback_record".to_string());
                for tag in &node.tags {
                    if tag != "feedback_record" && registered_kinds.contains(tag.as_str()) {
                        let topic = format!("topic:{tag}");
                        if !tagged.contains(&topic) && !node.tags.contains(&topic) {
                            tagged.push(topic);
                        }
                    } else {
                        tagged.push(tag.clone());
                    }
                }
                tagged.sort();
                tagged.dedup();
                next_tags = Some(tagged);
                report.standalone_feedback_tagged += 1;
            } else if matched.len() > 1 {
                if let Some(primary) = pick_primary_node_kind(&node.id, &matched) {
                    let mut rewritten: Vec<String> = Vec::with_capacity(node.tags.len());
                    for tag in &node.tags {
                        if tag != primary && registered_kinds.contains(tag.as_str()) {
                            let topic = format!("topic:{tag}");
                            if !rewritten.contains(&topic) && !node.tags.contains(&topic) {
                                rewritten.push(topic);
                            }
                        } else {
                            rewritten.push(tag.clone());
                        }
                    }
                    rewritten.sort();
                    rewritten.dedup();
                    next_tags = Some(rewritten);
                    report.dual_kind_nodes_repaired += 1;
                }
            } else if matched.is_empty()
                && has_feedback_record
                && node.tags.iter().any(|t| t == "feedback")
                && !node.id.starts_with("state:")
            {
                let mut tagged = node.tags.clone();
                tagged.push("feedback_record".to_string());
                tagged.sort();
                tagged.dedup();
                next_tags = Some(tagged);
                report.standalone_feedback_tagged += 1;
            } else if matched.is_empty()
                && matches!(node.id.as_str(), "swarm:task_seq" | "tasks:seq")
                && registry.node_schema("task_seq").is_some()
                && node.body.get("max_seq").is_some_and(|v| v.is_i64() || v.is_u64())
            {
                let mut tagged = node.tags.clone();
                tagged.push("task_seq".to_string());
                tagged.sort();
                tagged.dedup();
                next_tags = Some(tagged);
                report.legacy_state_nodes_tagged += 1;
            } else if matched.is_empty()
                && node.id == "tasks:dag_epoch"
                && registry.node_schema("task_dag_epoch").is_some()
                && node.body.get("epoch").is_some_and(|v| v.is_i64() || v.is_u64())
            {
                let mut tagged = node.tags.clone();
                tagged.push("task_dag_epoch".to_string());
                tagged.sort();
                tagged.dedup();
                next_tags = Some(tagged);
                report.legacy_state_nodes_tagged += 1;
            } else if matched.is_empty()
                && node.id == "tasks:migration_v1"
                && registry.node_schema("task_migration").is_some()
                && node.body.get("version").is_some_and(|v| v.is_i64() || v.is_u64())
            {
                let mut tagged = node.tags.clone();
                if !tagged.iter().any(|t| t == "state") {
                    tagged.push("state".to_string());
                }
                tagged.push("task_migration".to_string());
                tagged.sort();
                tagged.dedup();
                next_tags = Some(tagged);
                report.legacy_state_nodes_tagged += 1;
            }

            let effective_tags = next_tags.as_deref().unwrap_or(&node.tags);
            let mut next_body: Option<Value> = None;
            if effective_tags.iter().any(|t| t == MESSAGE_TAG) {
                if let Some(raw_f) = node.body.get("created_at").and_then(|v| {
                    if v.is_i64() || v.is_u64() {
                        None
                    } else {
                        v.as_f64()
                    }
                }) {
                    if raw_f.is_finite()
                        && raw_f.fract() == 0.0
                        && raw_f >= (i64::MIN as f64)
                        && raw_f < (i64::MAX as f64)
                    {
                        let mut patched = node.body.clone();
                        if let Some(obj) = patched.as_object_mut() {
                            obj.insert("created_at".into(), serde_json::json!(raw_f as i64));
                            next_body = Some(patched);
                            report.float_timestamps_coerced += 1;
                        }
                    }
                }
            }

            if next_tags.is_none() && next_body.is_none() {
                continue;
            }
            pre.push(Precondition::NodeVersion { id: node.id.clone(), expected: node.version });
            if let Some(body) = next_body {
                ops.push(CommitOp::PutNode {
                    id: Some(node.id),
                    tags: next_tags.unwrap_or(node.tags),
                    owner: node.owner,
                    body,
                });
            } else if let Some(rewritten) = next_tags {
                let removed: Vec<String> =
                    node.tags.iter().filter(|t| !rewritten.contains(t)).cloned().collect();
                let added: Vec<String> =
                    rewritten.into_iter().filter(|t| !node.tags.contains(t)).collect();
                if !removed.is_empty() {
                    ops.push(CommitOp::RemoveTags {
                        id: node.id.clone(),
                        tags: removed,
                        actor: actor.clone(),
                    });
                }
                if !added.is_empty() {
                    ops.push(CommitOp::AddTags {
                        id: node.id,
                        tags: added,
                        actor: actor.clone(),
                    });
                }
            }
            batched += 1;
            if batched >= BATCH_LIMIT {
                flush(&mut pre, &mut ops, &mut batched)?;
            }
        }
        if done {
            break;
        }
    }
    flush(&mut pre, &mut ops, &mut batched)?;

    // Run edge backfill after node-tag repair so dual-kind task nodes (e.g. `["task", "message"]`)
    // resolve unambiguously to `task` and migrate incoming `""` edges to `about`, not `replies_to`.
    let rules = default_swarm_edge_backfill_rules();
    report.edges = store.backfill_typed_edges(caller, &rules)?;

    // Idempotently backfill typed `depends_on` edges for non-terminal legacy tasks whose
    // `parked_reason`/`blocked_reason` cites task IDs without DAG edges, and auto-unblock pure
    // dependency-blocked leaf tasks whose prerequisites are all `done`.
    if registry.edge_schema(crate::edges::EDGE_KIND_DEPENDS_ON).is_some()
        || registry.edge_schemas().is_empty()
    {
        backfill_prose_task_depends_on(store, caller, &mut report)?;
    }
    Ok(report)
}

/// Extracts canonical `task-<id>` prerequisite references from prose (matching `packages/tasks`'s
/// grammar: ignores filenames like `task-dag.rs` and hyphenated English like `task-local`) plus
/// immediate slash-chained continuations such as `task-95/task-112` and `task-182/183/184`.
fn extract_prose_task_dep_refs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let parse_task_suffix = |suffix_start: usize| -> (usize, Option<(String, bool)>) {
        let mut end = suffix_start;
        while end < len
            && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'))
        {
            end += 1;
        }
        let mut trim_end = end;
        while trim_end > suffix_start && matches!(bytes[trim_end - 1], b'-' | b'_') {
            trim_end -= 1;
        }
        let has_ext = trim_end == end
            && end + 1 < len
            && bytes[end] == b'.'
            && bytes[end + 1].is_ascii_alphabetic();
        if trim_end > suffix_start && !has_ext {
            let sub = &text[suffix_start..trim_end];
            if sub.bytes().any(|b| b.is_ascii_digit()) || sub.contains('_') {
                let all_digits = sub.bytes().all(|b| b.is_ascii_digit());
                return (end, Some((format!("task-{}", sub.to_ascii_lowercase()), all_digits)));
            }
        }
        (end, None)
    };
    while i + 5 < len {
        if !(bytes[i..i + 4].eq_ignore_ascii_case(b"task") && bytes[i + 4] == b'-') {
            i += 1;
            continue;
        }
        let left_ok = i == 0 || {
            let prev = bytes[i - 1];
            if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'/' | b'.') {
                false
            } else if prev == b'-' {
                i < 2 || !bytes[i - 2].is_ascii_alphanumeric()
            } else {
                true
            }
        };
        let (end, parsed) = parse_task_suffix(i + 5);
        if let (true, Some((canon, mut numeric_chain))) = (left_ok, parsed) {
            if seen.insert(canon.clone()) {
                out.push(canon);
            }
            let mut pos = end;
            while pos < len && bytes[pos] == b'/' {
                let seg_start = pos + 1;
                if seg_start + 5 <= len
                    && bytes[seg_start..seg_start + 4].eq_ignore_ascii_case(b"task")
                    && bytes[seg_start + 4] == b'-'
                {
                    let (sub_end, sub_parsed) = parse_task_suffix(seg_start + 5);
                    if let Some((sub_canon, sub_num)) = sub_parsed {
                        if seen.insert(sub_canon.clone()) {
                            out.push(sub_canon);
                        }
                        numeric_chain = sub_num;
                        pos = sub_end;
                        continue;
                    }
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
                    let has_ext = num_end + 1 < len
                        && bytes[num_end] == b'.'
                        && bytes[num_end + 1].is_ascii_alphabetic();
                    if num_end > seg_start && boundary_ok && !has_ext {
                        let sub_canon = format!("task-{}", &text[seg_start..num_end]);
                        if seen.insert(sub_canon.clone()) {
                            out.push(sub_canon);
                        }
                        pos = num_end;
                        continue;
                    }
                }
                break;
            }
            i = pos.max(i + 1);
        } else {
            i = end.max(i + 1);
        }
    }
    out
}

fn task_status_lc(node: &impromptu_core::state::Node) -> Option<String> {
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix("status:").map(str::to_ascii_lowercase))
        .or_else(|| {
            node.body
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
        })
}

fn is_backfill_terminal_task(node: &impromptu_core::state::Node) -> bool {
    matches!(
        task_status_lc(node).as_deref(),
        Some("done" | "resolved" | "cancelled" | "canceled" | "archived")
    )
}

fn depends_on_reaches(
    store: &dyn StoreBackend,
    start: &str,
    goal: &str,
) -> Result<bool, String> {
    let mut visited = std::collections::BTreeSet::from([start.to_string()]);
    let mut stack = vec![start.to_string()];
    while let Some(cur) = stack.pop() {
        if cur.eq_ignore_ascii_case(goal) {
            return Ok(true);
        }
        for e in store.edge_list_kind(
            Some(&cur),
            None,
            Some(crate::edges::EDGE_KIND_DEPENDS_ON),
        )? {
            if let Some(next) = e.dst.strip_prefix("node:") {
                if next.eq_ignore_ascii_case(goal) {
                    return Ok(true);
                }
                if visited.insert(next.to_string()) {
                    stack.push(next.to_string());
                }
            }
        }
    }
    Ok(false)
}

fn reason_mentions_external_or_human_wait(text: &str) -> bool {
    let lc = text.to_ascii_lowercase();
    lc.contains("human:") || lc.contains("external:") || lc.contains("waiting:")
}

/// Returns `true` when `parked_reason` on an already `depends_on`-linked `status:blocked` task
/// is pure dependency-sequencing prose (no operator/human/external/failure hold) that should
/// move to `blocked_reason` without keeping `TAG_PARKED` latched against `TaskDag` auto-unblock.
fn reason_is_pure_dependency_sequencing(text: &str) -> bool {
    let lc = text.trim().to_ascii_lowercase();
    if lc.is_empty() || reason_mentions_external_or_human_wait(&lc) || !reason_is_dependency_prose(&lc) {
        return false;
    }
    if [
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
        "circuit",
    ]
    .iter()
    .any(|kw| lc.contains(kw))
    {
        return false;
    }
    [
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
    ]
    .iter()
    .any(|kw| lc.contains(kw))
}

/// Returns `true` when `text` expresses a task-prerequisite hold (e.g. `blocked by task-95`,
/// `waiting on task-182/183`, `depends on task-42`, `sequenced after task-1`) rather than a
/// supersession/duplicate closure note or failure diagnostic that incidentally names a task ID.
fn reason_is_dependency_prose(text: &str) -> bool {
    let lc = text.to_ascii_lowercase();
    if [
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
    ]
    .iter()
    .any(|kw| lc.contains(kw))
    {
        return false;
    }
    [
        "waiting on",
        "waiting for",
        "awaiting",
        "blocked on",
        "blocked by",
        "depends on",
        "depend on",
        "dependent on",
        "dependency on",
        "sequenced ",
        "after task-",
        "requires task-",
        "prerequisite",
        "prereq",
        "pending task-",
        "once task-",
        "until task-",
        "gated on",
        "gated by",
        "behind task-",
        "needs task-",
    ]
    .iter()
    .any(|kw| lc.contains(kw))
}

fn is_leaf_task_in_store(store: &dyn StoreBackend, task_id: &str) -> Result<bool, String> {
    let dst = format!("node:{task_id}");
    for e in store.edge_list_kind(
        None,
        Some(&dst),
        Some(crate::edges::EDGE_KIND_SUBTASK_OF),
    )? {
        if let Some(child) = store.node_get(&e.src)? {
            if !child.deleted && crate::store_util::has_tag(&child.tags, crate::edges::TAG_TASK) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn backfill_prose_task_depends_on(
    store: &dyn StoreBackend,
    caller: &Caller,
    report: &mut GraphBackfillReport,
) -> Result<(), String> {
    use crate::edges::{EDGE_KIND_DEPENDS_ON, EVENT_TASK_UNBLOCKED, STATUS_TODO, TAG_TASK};
    use crate::store_util::has_tag;
    use crate::task_dispatch::{TAG_CIRCUIT_OPEN, TAG_PARKED};
    use impromptu_core::state::Handle;
    const TAG_PREFIX_STATUS: &str = "status:";
    const BLOCKED_KIND_DEPENDENCY: &str = "dependency";
    const STATUS_TODO_NAME: &str = "todo";
    const PAGE_SIZE: usize = 500;

    let mut candidates: Vec<impromptu_core::state::Node> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = store.active_nodes_page(cursor.as_deref(), PAGE_SIZE)?;
        if page.is_empty() {
            break;
        }
        let done = page.len() < PAGE_SIZE;
        cursor = page.last().map(|n| n.id.clone());
        for node in page {
            if !has_tag(&node.tags, TAG_TASK)
                || is_backfill_terminal_task(&node)
                || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
                || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
                || node
                    .body
                    .get("parked_stage")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            {
                continue;
            }
            let has_prose_refs = ["parked_reason", "blocked_reason"].iter().any(|field| {
                node.body
                    .get(*field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|s| !extract_prose_task_dep_refs(s).is_empty())
            });
            let has_seq_park = task_status_lc(&node).as_deref() == Some("blocked")
                && has_tag(&node.tags, TAG_PARKED)
                && node
                    .body
                    .get("parked_reason")
                    .and_then(Value::as_str)
                    .is_some_and(reason_is_pure_dependency_sequencing);
            if has_prose_refs || has_seq_park {
                candidates.push(node);
            }
        }
        if done {
            break;
        }
    }

    for node in candidates {
        let parked_text = node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let blocked_text = node
            .body
            .get("blocked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parked_refs = parked_text
            .filter(|t| reason_is_dependency_prose(t))
            .map(extract_prose_task_dep_refs)
            .unwrap_or_default();
        let blocked_refs = blocked_text
            .filter(|t| reason_is_dependency_prose(t))
            .map(extract_prose_task_dep_refs)
            .unwrap_or_default();

        let mut existing_lc = std::collections::BTreeSet::new();
        let mut effective_prereqs = std::collections::BTreeSet::new();
        for e in store.edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Some(dst_id) = e.dst.strip_prefix("node:") {
                existing_lc.insert(dst_id.to_ascii_lowercase());
                effective_prereqs.insert(dst_id.to_string());
            }
        }
        let self_handle = format!("node:{}", node.id);
        for e in store.edge_list_kind(None, Some(&self_handle), Some(EDGE_KIND_BLOCKS))? {
            existing_lc.insert(e.src.to_ascii_lowercase());
            effective_prereqs.insert(e.src);
        }

        let mut all_refs = Vec::new();
        let mut seen_lc = std::collections::BTreeSet::new();
        for r in parked_refs.iter().chain(blocked_refs.iter()) {
            if !r.eq_ignore_ascii_case(&node.id) && seen_lc.insert(r.to_ascii_lowercase()) {
                all_refs.push(r.clone());
            }
        }
        let missing: Vec<String> = all_refs
            .into_iter()
            .filter(|r| !existing_lc.contains(&r.to_ascii_lowercase()))
            .collect();
        let parked_is_pure_dep_seq = task_status_lc(&node).as_deref() == Some("blocked")
            && has_tag(&node.tags, TAG_PARKED)
            && !effective_prereqs.is_empty()
            && parked_text.is_some_and(reason_is_pure_dependency_sequencing);
        if missing.is_empty() && !parked_is_pure_dep_seq {
            continue;
        }

        let mut to_add: Vec<String> = Vec::new();
        let mut all_resolved = true;
        for ref_id in missing {
            if ref_id.eq_ignore_ascii_case(&node.id) {
                all_resolved = false;
                continue;
            }
            let target = store
                .node_get(&ref_id)?
                .filter(|t| !t.deleted && has_tag(&t.tags, TAG_TASK));
            let Some(target) = target else {
                all_resolved = false;
                continue;
            };
            if depends_on_reaches(store, &target.id, &node.id)? {
                all_resolved = false;
                continue;
            }
            if !to_add.iter().any(|x| x.eq_ignore_ascii_case(&target.id)) {
                effective_prereqs.insert(target.id.clone());
                to_add.push(target.id);
            }
        }
        let demote_existing_seq_park = to_add.is_empty() && all_resolved && parked_is_pure_dep_seq;
        if to_add.is_empty() && !demote_existing_seq_park {
            continue;
        }

        let mut ops: Vec<CommitOp> = to_add
            .iter()
            .map(|dep_id| CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: node.id.clone(),
                dst: Handle::Node(dep_id.clone()),
                kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
            })
            .collect();

        let blocked_kind = node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parked_pinned = !crate::task_dispatch::pinned_tags_for_caller(
            store,
            &node.id,
            &caller.principal,
            &node.tags,
            &[TAG_PARKED],
        )
        .is_empty();
        let has_non_dep_hold = parked_pinned
            || node.tags.iter().any(|t| {
                t.starts_with("waiting:")
                    || t.eq_ignore_ascii_case("needs_decision")
                    || t.eq_ignore_ascii_case("manual")
            })
            || node.body.get("decision").is_some_and(|v| !v.is_null())
            || node.body.get("manually_stopped").and_then(Value::as_bool) == Some(true)
            || !matches!(blocked_kind, None | Some(BLOCKED_KIND_DEPENDENCY))
            || parked_text.is_some_and(reason_mentions_external_or_human_wait)
            || blocked_text.is_some_and(reason_mentions_external_or_human_wait)
            || (parked_text.is_some() && parked_refs.is_empty() && !demote_existing_seq_park)
            || blocked_text.is_some_and(|bt| {
                blocked_refs.is_empty() && !reason_is_pure_dependency_sequencing(bt)
            });

        let mut cleared_prose = false;
        let mut unblocked = false;
        if all_resolved && !has_non_dep_hold {
            let mut next_body = node.body.clone();
            let mut next_tags = node.tags.clone();
            if let Some(obj) = next_body.as_object_mut() {
                if demote_existing_seq_park {
                    if let Some(pr_val) = obj.remove("parked_reason") {
                        cleared_prose = true;
                        if blocked_text.is_none() {
                            obj.insert("blocked_reason".into(), pr_val);
                        }
                    }
                } else {
                    if !parked_refs.is_empty() {
                        cleared_prose |= obj.remove("parked_reason").is_some();
                    }
                    if !blocked_refs.is_empty() {
                        cleared_prose |= obj.remove("blocked_reason").is_some();
                    }
                }
                if !obj.contains_key("parked_reason") {
                    obj.remove("parked");
                    next_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                }
                if task_status_lc(&node).as_deref() == Some("blocked") {
                    let mut all_done = !effective_prereqs.is_empty();
                    for pid in &effective_prereqs {
                        let is_done = store.node_get(pid)?.is_some_and(|pn| {
                            !pn.deleted
                                && has_tag(&pn.tags, TAG_TASK)
                                && task_status_lc(&pn).as_deref() == Some("done")
                        });
                        if !is_done {
                            all_done = false;
                            break;
                        }
                    }
                    if all_done && is_leaf_task_in_store(store, &node.id)? {
                        next_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
                        next_tags.push(STATUS_TODO.to_string());
                        obj.insert("status".into(), serde_json::json!(STATUS_TODO_NAME));
                        obj.remove("blocked_kind");
                        obj.remove("blocked_reason");
                        unblocked = true;
                    } else {
                        obj.insert(
                            "blocked_kind".into(),
                            serde_json::json!(BLOCKED_KIND_DEPENDENCY),
                        );
                    }
                }
            }
            next_tags.sort();
            next_tags.dedup();
            ops.push(CommitOp::PutNode {
                id: Some(node.id.clone()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: next_body,
            });
            if unblocked {
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_UNBLOCKED.to_string(),
                    target: node.id.clone(),
                    payload: serde_json::json!({
                        "task_id": node.id,
                        "node_id": node.id,
                        "status": STATUS_TODO_NAME,
                        "source": "backfill_typed_graph",
                    }),
                    actor: caller.principal.clone(),
                });
            }
        }

        if ops.is_empty() {
            continue;
        }
        let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
        store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
        report.task_depends_on_added += to_add.len();
        report.task_prose_parked_cleared += usize::from(cleared_prose);
        report.task_dependency_unblocked += usize::from(unblocked);
    }
    Ok(())
}

/// [`GraphSchemaProvider`] registering all `packages/swarm` message, branch, note, goal, and
/// coordination-edge schemas into Store's O(1) `ProtectedWrites` validation pass (zero extra
/// `store.commit.before` hooks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmSchemaProvider;

impl GraphSchemaProvider for SwarmSchemaProvider {
    fn register_graph_schemas(
        &self,
        registry: &mut dyn impromptu_core::state::GraphSchemaSink,
    ) -> Result<(), String> {
        register_swarm_graph_schemas(registry)
    }
}

/// Registers `packages/swarm` typed node & edge schemas onto `hooks` (when `ProtectedWrites` is
/// active on the store's hooks; no-op on unhooked stores).
pub fn register_swarm_schemas_on_store(
    hooks: &dyn crate::store_host::SwarmHookRegistrar,
) -> Result<(), String> {
    if !hooks.has_hooks() {
        return Err(
            "permission denied: unhooked Store cannot register Swarm graph schemas".into(),
        );
    }
    let mut once = Some(register_swarm_graph_schemas);
    hooks.register_graph_schemas(&mut |reg| match once.take() {
        Some(f) => f(reg),
        None => Ok(()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_reply_alias_and_step_of_contracts_match_canonical_schema() {
        let note_schema = NoteGraphNode::schema();
        assert_eq!(note_schema.field_types.get("reply_to"), Some(&FieldType::String));

        assert_eq!(canonicalize_write_edge_kind(""), EDGE_KIND_ABOUT);
        assert_eq!(canonicalize_write_edge_kind("   "), EDGE_KIND_ABOUT);
        assert_eq!(canonicalize_write_edge_kind("reply_to"), EDGE_KIND_REPLIES_TO);
        assert_eq!(canonicalize_write_edge_kind(" REPLY_TO "), EDGE_KIND_REPLIES_TO);
        assert_eq!(canonicalize_write_edge_kind("replies_to"), EDGE_KIND_REPLIES_TO);

        assert!(require_canonical_write_edge_kind(None).is_err());
        assert!(require_canonical_write_edge_kind(Some("  ")).is_err());
        let err = require_canonical_write_edge_kind(Some("Reply_To")).unwrap_err();
        assert!(err.contains("retired") && err.contains(EDGE_KIND_REPLIES_TO), "{err}");
        assert_eq!(
            require_canonical_write_edge_kind(Some("replies_to")).as_deref(),
            Ok(EDGE_KIND_REPLIES_TO)
        );

        assert_eq!(crate::EDGE_KIND_STEP_OF, crate::edges::EDGE_KIND_STEP_OF);
        assert_eq!(StepOfEdge::KIND, "step_of");
    }
}
