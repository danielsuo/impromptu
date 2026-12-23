//! Strongly typed [`TypedNode`] and [`TypedEdge`] schemas for `plugins/swarm` conversation,
//! branching, goal, note, and coordination-edge entities, registered into Store's O(1)
//! `ProtectedWrites` [`GraphSchemaRegistry`] (zero additional `store.commit.before` hooks).
//!
//! Task, DAG, subtask, staffing, and review schemas (`task`, `review`, `task_proposal`,
//! `depends_on`, `subtask_of`, `assigned_to`, `working_on`, `review_by`, `approves`,
//! `requests_changes`) are sole-owned by `plugins/tasks::schema`. Both providers co-register
//! cleanly onto the same [`GraphSchemaRegistry`] without duplicate-kind conflicts.

use crate::conversation::{BRANCH_TAG, EDGE_KIND_FORKED_FROM, MESSAGE_TAG};
use crate::edges::{
    EDGE_KIND_ABOUT, EDGE_KIND_BLOCKS, EDGE_KIND_CHILD_OF, EDGE_KIND_CLAIMS,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_DISMISSES, EDGE_KIND_LEADS, EDGE_KIND_PROPOSES,
    EDGE_KIND_RELATES_TO, EDGE_KIND_REPLIES_TO, EDGE_KIND_SUBSCRIBES, EDGE_KIND_SUPERSEDED_BY,
    NOTE_TAG,
};
use crate::goal_sync::{EDGE_KIND_STEP_OF, TAG_GOAL};
use impromptu_store::{
    ActorHandleKind, EdgeKind, EdgeSchema, FieldType, GraphSchemaProvider, GraphSchemaRegistry,
    NodeKind, NodeSchema, Store, TypedEdge, TypedNode,
};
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
    }
}

/// Strongly typed `branch` conversation-fork node payload (`KIND = "branch"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BranchGraphNode {
    pub parent_id: String,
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
            .with_field_type("reply_to", FieldType::String)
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
/// Replaces both legacy untyped `kind: ""` reply edges and retired `"reply_to"` aliases.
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

/// Canonicalizes a legacy edge kind on write/repoint (`""` -> `"about"`, `"reply_to"` ->
/// `"replies_to"`), guaranteeing zero new untyped or `"reply_to"` edge writes.
pub fn canonicalize_write_edge_kind(raw: &str) -> &str {
    match raw.trim() {
        "" => EDGE_KIND_ABOUT,
        s if s.eq_ignore_ascii_case("reply_to") => EDGE_KIND_REPLIES_TO,
        s => s,
    }
}

/// Rejects empty (`""` / `None`) and retired `"reply_to"` edge kinds on new writes.
pub fn require_canonical_write_edge_kind(raw: Option<&str>) -> Result<String, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "edge kind must not be empty; specify a canonical typed edge kind \
             (e.g. 'replies_to', 'about', 'depends_on', 'subtask_of', 'assigned_to', \
             'working_on', 'approves', 'requests_changes')"
                .into(),
        );
    };
    if trimmed.eq_ignore_ascii_case("reply_to") {
        return Err(format!(
            "legacy edge kind '{trimmed}' is retired; use canonical '{EDGE_KIND_REPLIES_TO}'"
        ));
    }
    impromptu_store::normalize_tag(trimmed)
}

fn register_typed_node_idempotent<T: TypedNode>(
    reg: &mut GraphSchemaRegistry,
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
    reg.register_typed_node::<T>()
}

fn register_typed_edge_idempotent<E: TypedEdge>(
    reg: &mut GraphSchemaRegistry,
) -> Result<(), String> {
    if let Some(existing) = reg.edge_schema(E::KIND) {
        if *existing == E::schema() {
            return Ok(());
        }
    }
    reg.register_typed_edge::<E>()
}

/// Idempotently registers all `plugins/swarm` [`TypedNode`] and [`TypedEdge`] schemas into `reg`.
pub fn register_swarm_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_typed_node_idempotent::<MessageGraphNode>(reg)?;
    register_typed_node_idempotent::<BranchGraphNode>(reg)?;
    register_typed_node_idempotent::<NoteGraphNode>(reg)?;
    register_typed_node_idempotent::<GoalGraphNode>(reg)?;

    register_typed_edge_idempotent::<RepliesToEdge>(reg)?;
    register_typed_edge_idempotent::<AboutEdge>(reg)?;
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
    Ok(())
}

/// [`GraphSchemaProvider`] registering all `plugins/swarm` message, branch, note, goal, and
/// coordination-edge schemas into Store's O(1) `ProtectedWrites` validation pass (zero extra
/// `store.commit.before` hooks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmSchemaProvider;

impl GraphSchemaProvider for SwarmSchemaProvider {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String> {
        register_swarm_graph_schemas(registry)
    }
}

/// Registers `plugins/swarm` typed node & edge schemas onto `store` (when `ProtectedWrites` is
/// active on `store.hooks()`; no-op on bare hookless stores).
pub fn register_swarm_schemas_on_store(store: &Store) -> Result<(), String> {
    if store.hooks().is_none() {
        return Ok(());
    }
    store.register_graph_schemas(register_swarm_graph_schemas)
}
