//! Typed graph edges, `Needs You` (`AttentionReason`) classification, change/review
//! metadata, rolling `Done` counters, and deterministic `Explore` workstream grouping
//! (`specs/tasks.md` §§3.3, 3.4, 7.1, 7.2, 7.5).
//!
//! Zero dependency on sibling runtime/policy plugins and zero raw wait-tag parsing;
//! callers supply pre-projected [`TaskWaitSignals`] from their wait-state owner.

mod workstreams;

pub use workstreams::{
    build_origin_entry, build_prereq_entry, build_prereq_entry_for, extract_task_areas,
    project_workstreams, CriticalBlockerView, WorkstreamKind, WorkstreamOriginThread,
    WorkstreamView,
};
pub(crate) use workstreams::{
    build_prereq_entry_full, build_unblocks_stub, collect_extra_container_actor_ids,
    collect_workstream_actor_ids, project_workstreams_with_liveness, sanitize_origin_context,
};

use crate::badge::has_terminal_done_resolution;
use crate::blocker::{summarize_error_line, summarize_node_failure, BlockerCategory};
use crate::config::TaskSlaConfig;
use crate::dag::{
    has_verified_submitted_change, is_prereq_verified_submitted_raw, requires_promoted_prereqs,
};
use crate::schema::{
    AssignedToEdge, BlocksEdge, DependsOnEdge, DerivedFromEdge, RelatesToEdge, ReviewByEdge,
    SubtaskOfEdge, SupersededByEdge,
};
use crate::types::{
    blocked_kind_of, external_hold_of, has_open_decision, has_tag, is_container_node,
    is_epoch_ts_token, is_uuid_token, parse_node_handle, status_of_node, BlockedKind,
    TaskResolution, TaskStatus, WorkHoldState, EDGE_KIND_CHILD_OF, EDGE_KIND_STEP_OF,
    MAX_TASK_DEPTH, TAG_AUTO_GROUPED, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    TAG_PREFIX_AREA, TAG_PREFIX_CHANNEL, TAG_PREFIX_GOAL, TAG_PREFIX_PRIORITY, TAG_PREFIX_STATUS,
    TAG_PREFIX_WL, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_ACTIVITY, TAG_TASK_CONTAINER,
    TAG_TASK_PROPOSAL, TAG_TRIAGE,
};
use impromptu_core::state::{
    Edge, EdgeKind, EdgeSchema, Handle, Node, StoreBackend, StoreBackendExt, StoreRead,
    StoreReadResult, TypedEdge, TypedEdgeRecord,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const DONE_WINDOW_30M_MS: i64 = 30 * 60 * 1_000;
pub const DONE_WINDOW_24H_MS: i64 = 24 * 60 * 60 * 1_000;
pub const DONE_WINDOW_7D_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const DEFAULT_MAX_RETRY_FAILURES: u32 = 2;

/// Read-only containment alias (`<child> --child_of--> <parent>`); canonical task
/// edges and [`crate::schema::TasksSchemaProvider`] live in [`crate::schema`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChildOfEdge;
impl TypedEdge for ChildOfEdge {
    const KIND: &'static str = EDGE_KIND_CHILD_OF;
    fn schema() -> EdgeSchema {
        EdgeSchema::any(EdgeKind::parse(Self::KIND).expect("valid child_of EdgeKind"))
    }
}

/// Normalized typed-edge view projected on each task (`specs/tasks.md` §7.5).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskEdgesView {
    pub parent_id: Option<String>,
    pub child_ids: Vec<String>,
    pub depends_on: Vec<String>,
    pub unblocks: Vec<String>,
    pub derived_from: Vec<String>,
    pub relates_to: Vec<String>,
    pub assigned_to: Vec<String>,
    pub review_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_on: Vec<String>,
}

/// In-memory normalized graph over canonical and cutover-alias typed task edges.
#[derive(Debug, Clone, Default)]
pub struct TaskEdgeGraph {
    pub parent_by_child: BTreeMap<String, String>,
    pub children_by_parent: BTreeMap<String, BTreeSet<String>>,
    pub depends_on: BTreeMap<String, BTreeSet<String>>,
    pub unblocks: BTreeMap<String, BTreeSet<String>>,
    pub derived_from: BTreeMap<String, BTreeSet<String>>,
    pub relates_to: BTreeMap<String, BTreeSet<String>>,
    pub assigned_to: BTreeMap<String, BTreeSet<String>>,
    pub review_by: BTreeMap<String, BTreeSet<String>>,
    pub working_on: BTreeMap<String, BTreeSet<String>>,
    pub superseded_by: BTreeMap<String, String>,
}

fn typed_node_target<E: TypedEdge>(edge: Edge) -> Option<(String, String)> {
    let rec = TypedEdgeRecord::<E>::try_from_edge(edge).ok()?;
    let dst = rec.dst.as_str();
    let nid = parse_node_handle(&dst)?.to_string();
    Some((rec.src, nid))
}

fn typed_handle_target<E: TypedEdge>(edge: Edge) -> Option<(String, String)> {
    let rec = TypedEdgeRecord::<E>::try_from_edge(edge).ok()?;
    Some((rec.src, rec.dst.as_str()))
}

/// Task typed-edge kinds in ingestion (precedence) order; see [`TaskEdgeGraph::ingest_kind`].
const TASK_GRAPH_EDGE_KINDS: [&str; 10] = [
    SubtaskOfEdge::KIND,
    ChildOfEdge::KIND,
    EDGE_KIND_STEP_OF,
    DependsOnEdge::KIND,
    BlocksEdge::KIND,
    DerivedFromEdge::KIND,
    RelatesToEdge::KIND,
    AssignedToEdge::KIND,
    ReviewByEdge::KIND,
    SupersededByEdge::KIND,
];

impl TaskEdgeGraph {
    /// Loads and normalizes all task typed edges in one batched `StoreRead::Snapshot`.
    /// Containment precedence: `subtask_of` > `child_of` > legacy cutover parent edge.
    /// Dependency normalization: `depends_on` plus inverted `blocks`.
    pub fn load(store: &dyn StoreBackend) -> Result<Self, String> {
        let reads = TASK_GRAPH_EDGE_KINDS
            .iter()
            .map(|k| StoreRead::Edges { src: None, dst: None, kind: Some((*k).to_string()) })
            .collect();
        let results = match store.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => snap.results,
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        };
        let mut g = Self::default();
        for (idx, res) in results.into_iter().enumerate() {
            let StoreReadResult::Edges(edges) = res else {
                continue;
            };
            g.ingest_kind(idx, edges);
        }
        Ok(g)
    }

    /// Loads only `id`'s incoming and outgoing typed edges plus its ancestor chain, using
    /// endpoint-bounded reads. Agents connected to the Store over RPC must use this instead of
    /// [`Self::load`], whose kind-wide scans the Store rejects for them.
    pub fn load_around(store: &dyn StoreBackend, id: &str) -> Result<Self, String> {
        let mut g = Self::default();
        let mut edges = store.edge_list(Some(id), None)?;
        edges.extend(store.edge_list(None, Some(&Handle::Node(id.to_string()).as_str()))?);
        g.ingest_mixed(edges);
        let mut seen = BTreeSet::from([id.to_string()]);
        let mut cur = id.to_string();
        while let Some(parent) = g.parent_by_child.get(&cur).cloned() {
            if seen.len() > MAX_TASK_DEPTH || !seen.insert(parent.clone()) {
                break;
            }
            g.ingest_mixed(store.edge_list(Some(&parent), None)?);
            cur = parent;
        }
        Ok(g)
    }

    fn ingest_mixed(&mut self, edges: Vec<Edge>) {
        for (idx, kind) in TASK_GRAPH_EDGE_KINDS.iter().enumerate() {
            self.ingest_kind(idx, edges.iter().filter(|e| e.kind == *kind).cloned().collect());
        }
    }

    /// Normalizes edges of `TASK_GRAPH_EDGE_KINDS[idx]` into the graph.
    fn ingest_kind(&mut self, idx: usize, edges: Vec<Edge>) {
        match idx {
            0 => {
                for e in edges {
                    if let Some((child, parent)) = typed_node_target::<SubtaskOfEdge>(e) {
                        self.insert_parent(child, parent);
                    }
                }
            }
            1 => {
                for e in edges {
                    if let Some((child, parent)) = typed_node_target::<ChildOfEdge>(e) {
                        self.insert_parent(child, parent);
                    }
                }
            }
            2 => {
                for e in edges {
                    if let Some(parent) = parse_node_handle(&e.dst) {
                        self.insert_parent(e.src, parent.to_string());
                    }
                }
            }
            3 => {
                for e in edges {
                    if let Some((dep, prereq)) = typed_node_target::<DependsOnEdge>(e) {
                        self.insert_dep(dep, prereq);
                    }
                }
            }
            4 => {
                for e in edges {
                    if let Some((prereq, dep)) = typed_node_target::<BlocksEdge>(e) {
                        self.insert_dep(dep, prereq);
                    }
                }
            }
            5 => {
                for e in edges {
                    if let Some((src, dst)) = typed_handle_target::<DerivedFromEdge>(e) {
                        self.derived_from.entry(src).or_default().insert(dst);
                    }
                }
            }
            6 => {
                for e in edges {
                    if let Some((src, dst)) = typed_node_target::<RelatesToEdge>(e) {
                        if src != dst {
                            self.relates_to.entry(src).or_default().insert(dst);
                        }
                    }
                }
            }
            7 => {
                for e in edges {
                    if let Some((src, dst)) = typed_handle_target::<AssignedToEdge>(e) {
                        self.insert_actor_link(true, src, dst);
                    }
                }
            }
            8 => {
                for e in edges {
                    if let Some((src, dst)) = typed_handle_target::<ReviewByEdge>(e) {
                        self.insert_actor_link(false, src, dst);
                    }
                }
            }
            9 => {
                for e in edges {
                    if let Some((src, dst)) = typed_node_target::<SupersededByEdge>(e) {
                        self.superseded_by
                            .entry(src)
                            .and_modify(|cur| {
                                if dst < *cur {
                                    *cur = dst.clone();
                                }
                            })
                            .or_insert(dst);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn insert_parent(&mut self, child: String, parent: String) {
        if child.is_empty() || parent.is_empty() || child == parent {
            return;
        }
        if self.parent_by_child.contains_key(&child) {
            return;
        }
        self.parent_by_child.insert(child.clone(), parent.clone());
        self.children_by_parent.entry(parent).or_default().insert(child);
    }

    pub fn insert_dep(&mut self, dep: String, prereq: String) {
        if dep.is_empty() || prereq.is_empty() || dep == prereq {
            return;
        }
        self.depends_on.entry(dep.clone()).or_default().insert(prereq.clone());
        self.unblocks.entry(prereq).or_default().insert(dep);
    }

    fn insert_actor_link(&mut self, assigned: bool, src: String, dst: String) {
        let map = if assigned { &mut self.assigned_to } else { &mut self.review_by };
        if let Some(task_id) = parse_node_handle(&dst) {
            if !src.is_empty() {
                map.entry(task_id.to_string()).or_default().insert(src);
            }
        } else if !src.is_empty() && !dst.is_empty() {
            map.entry(src).or_default().insert(dst);
        }
    }

    /// Ingests actor-subject edges (`<actor> --working_on--> node:<task>`).
    pub fn ingest_working_on(&mut self, edges: impl IntoIterator<Item = Edge>) {
        for e in edges {
            if let Some(task_id) = parse_node_handle(&e.dst) {
                let actor = e.src.trim();
                if !actor.is_empty() {
                    self.working_on
                        .entry(task_id.to_string())
                        .or_default()
                        .insert(actor.to_string());
                }
            }
        }
    }

    /// Populates `superseded_by` on a serialized task JSON object from the graph's
    /// outgoing `superseded_by` edge when absent or null.
    pub fn hydrate_superseded_by_json(&self, task_json: &mut Value) {
        let Some(obj) = task_json.as_object_mut() else {
            return;
        };
        if !obj.get("superseded_by").is_none_or(Value::is_null) {
            return;
        }
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(target) = self.superseded_by.get(id) {
            obj.insert("superseded_by".into(), json!(target));
        }
    }

    pub fn edges_for(&self, id: &str) -> TaskEdgesView {
        let to_vec = |m: &BTreeMap<String, BTreeSet<String>>| -> Vec<String> {
            m.get(id).map(|s| s.iter().cloned().collect()).unwrap_or_default()
        };
        TaskEdgesView {
            parent_id: self.parent_by_child.get(id).cloned(),
            child_ids: to_vec(&self.children_by_parent),
            depends_on: to_vec(&self.depends_on),
            unblocks: to_vec(&self.unblocks),
            derived_from: to_vec(&self.derived_from),
            relates_to: to_vec(&self.relates_to),
            assigned_to: to_vec(&self.assigned_to),
            review_by: to_vec(&self.review_by),
            working_on: to_vec(&self.working_on),
        }
    }

    pub fn is_container(&self, node: &Node, live_task_ids: &BTreeSet<String>) -> bool {
        is_container_node(node)
            || self
                .children_by_parent
                .get(&node.id)
                .is_some_and(|cs| cs.iter().any(|c| live_task_ids.contains(c)))
    }

    /// Returns transitive descendants up to `MAX_TASK_DEPTH`, guarding against cycles.
    pub fn descendant_ids(&self, root: &str) -> Vec<String> {
        let mut seen = BTreeSet::from([root.to_string()]);
        let mut out = Vec::new();
        let mut q = VecDeque::from([(root.to_string(), 0usize)]);
        while let Some((cur, depth)) = q.pop_front() {
            if depth >= MAX_TASK_DEPTH {
                continue;
            }
            if let Some(children) = self.children_by_parent.get(&cur) {
                for ch in children {
                    if seen.insert(ch.clone()) {
                        out.push(ch.clone());
                        q.push_back((ch.clone(), depth + 1));
                    }
                }
            }
        }
        out
    }

    /// Counts exact transitive non-terminal dependents of `id`.
    pub fn transitive_unblocks_count(
        &self,
        id: &str,
        non_terminal_ids: &BTreeSet<String>,
    ) -> usize {
        let Some(first) = self.unblocks.get(id) else {
            return 0;
        };
        let mut visited = BTreeSet::from([id.to_string()]);
        let mut q: VecDeque<String> = first
            .iter()
            .filter(|d| non_terminal_ids.contains(*d))
            .cloned()
            .collect();
        while let Some(cur) = q.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            if let Some(nexts) = self.unblocks.get(&cur) {
                for nxt in nexts {
                    if non_terminal_ids.contains(nxt) && !visited.contains(nxt) {
                        q.push_back(nxt.clone());
                    }
                }
            }
        }
        visited.len().saturating_sub(1)
    }

    pub fn compute_unblocks_map(
        &self,
        non_terminal_ids: &BTreeSet<String>,
    ) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for id in non_terminal_ids {
            out.insert(id.clone(), self.transitive_unblocks_count(id, non_terminal_ids));
        }
        out
    }
}

/// Four typed human-action buckets for `Needs You` (`specs/tasks.md` §3.3).
/// Variant order matches deterministic precedence: `decision > review > triage > stalled`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    Decision,
    Review,
    Triage,
    Stalled,
}

impl AttentionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Review => "review",
            Self::Triage => "triage",
            Self::Stalled => "stalled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decision" => Some(Self::Decision),
            "review" => Some(Self::Review),
            "triage" => Some(Self::Triage),
            "stalled" => Some(Self::Stalled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StallKind {
    RetryCapped,
    ConflictPeeled,
    IdlePastSla,
}

/// Host-supplied liveness snapshot for the agent currently associated with a stalled task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StallActorState {
    Working,
    Idle,
    Stale,
    Offline,
}

fn is_false(b: &bool) -> bool {
    !*b
}

const MAX_STALL_CAUSE_CHARS: usize = 200;
const MAX_STALL_CONFLICT_FILES: usize = 8;

/// Compact structured diagnosis for `attention_reason == "stalled"` tasks, keeping list
/// projections readable without shipping bulky raw `last_*_error` logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskStallInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sla_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub circuit_open: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_state: Option<StallActorState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAttention {
    pub reason: AttentionReason,
    pub ask: String,
    pub unblocks_count: usize,
    pub since_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_kind: Option<StallKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<TaskStallInfo>,
    pub inline_actions: Vec<String>,
}

/// Typed classification for a task that crossed a stall/SLA threshold while
/// automation is still actively handling it (no human action required).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutoHandlingKind {
    LongRunning,
    AutoRetrying,
    AutoRebasing,
    AutoLanding,
}

impl AutoHandlingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LongRunning => "long_running",
            Self::AutoRetrying => "auto_retrying",
            Self::AutoRebasing => "auto_rebasing",
            Self::AutoLanding => "auto_landing",
        }
    }
}

/// Passive monitoring projection disjoint from human-action [`TaskAttention`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAutoHandling {
    pub kind: AutoHandlingKind,
    pub label: String,
    pub summary: String,
    pub unblocks_count: usize,
    pub since_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_kind: Option<StallKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<TaskStallInfo>,
    pub inline_actions: Vec<String>,
}

/// Host-supplied liveness snapshot for background dispatch and landing lanes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskAutomationState {
    pub dispatch_active: bool,
    pub submit_active: bool,
    pub promote_active: bool,
}

/// Compact, decoupled promote-gate summary surfaced optionally on `Explore` when a
/// host-configured promote state node exists (zero dependency on `packages/flywheel`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PromoteStateSummary {
    /// `"active"`, `"paused"`, `"blocked"`, or `"failed"`.
    pub status: String,
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_culprit_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promoted_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_failures: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_revs_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_revs: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Pre-projected principal-wait facts supplied by the caller (e.g. from `WaitTarget`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskWaitSignals {
    pub swarm_active: bool,
    pub has_viewer_wait: bool,
    pub has_other_human_wait: bool,
    pub has_autonomous_wait: bool,
    pub viewer_wait_since_ms: Option<i64>,
    pub viewer_wait_reason: Option<String>,
    pub viewer_review_requested: bool,
    pub has_external_wait: bool,
    pub external_wait_since_ms: Option<i64>,
    pub latest_escalation_ms: Option<i64>,
    pub linked_question: Option<String>,
    pub peel_count_floor: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NeedsYouCounts {
    pub total: usize,
    pub decision: usize,
    pub review: usize,
    pub triage: usize,
    pub stalled: usize,
}

impl NeedsYouCounts {
    pub fn record(&mut self, reason: AttentionReason) {
        match reason {
            AttentionReason::Decision => self.decision += 1,
            AttentionReason::Review => self.review += 1,
            AttentionReason::Triage => self.triage += 1,
            AttentionReason::Stalled => self.stalled += 1,
        }
        self.total += 1;
    }
}

/// Canonical leaf-task lifecycle stage shared across summary, Explore, and Pipeline projections
/// (distinguishing `submitted` from unsubmitted `approved`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkStage {
    Todo,
    InProgress,
    InReview,
    Approved,
    Submitted,
    NeedsDecision,
    Blocked,
    Done,
    Cancelled,
    Archived,
}

impl WorkStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Submitted => "submitted",
            Self::NeedsDecision => "needs_decision",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Archived => "archived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Archived)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StageCounts {
    pub blocked: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub approved: usize,
    #[serde(default)]
    pub submitted: usize,
    pub todo: usize,
    #[serde(default)]
    pub needs_decision: usize,
    pub done: usize,
    #[serde(default)]
    pub cancelled: usize,
}

impl StageCounts {
    pub(crate) fn record(&mut self, stage: WorkStage) {
        match stage {
            WorkStage::Blocked => self.blocked += 1,
            WorkStage::InProgress => self.in_progress += 1,
            WorkStage::InReview => self.in_review += 1,
            WorkStage::Approved => self.approved += 1,
            WorkStage::Submitted => self.submitted += 1,
            WorkStage::Todo => self.todo += 1,
            WorkStage::NeedsDecision => self.needs_decision += 1,
            WorkStage::Done => self.done += 1,
            WorkStage::Cancelled => self.cancelled += 1,
            WorkStage::Archived => {}
        }
    }
}

/// Mutually exclusive leaf-task counts across the four [`WorkHoldState`] categories.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkHoldCounts {
    pub waiting_on_dep: usize,
    pub held_external: usize,
    pub awaiting_decision: usize,
    pub failed_parked: usize,
}

impl WorkHoldCounts {
    pub fn record(&mut self, state: WorkHoldState) {
        match state {
            WorkHoldState::WaitingOnDep => self.waiting_on_dep += 1,
            WorkHoldState::HeldExternal => self.held_external += 1,
            WorkHoldState::AwaitingDecision => self.awaiting_decision += 1,
            WorkHoldState::FailedParked => self.failed_parked += 1,
        }
    }
}

/// Canonical single-source leaf-task stage, hold, readiness, and rolling-done counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeafWorkCounts {
    pub stage_counts: StageCounts,
    pub hold_counts: WorkHoldCounts,
    pub todo_ready_count: usize,
    /// Total live leaf tasks carrying `superseded` (both `status:done` closeouts counted in
    /// `stage_counts.done` and non-done superseded leaves excluded from `stage_counts`).
    pub superseded_count: usize,
    /// Total live container/parent tasks excluded from leaf counts.
    pub container_count: usize,
    pub done_30m_count: usize,
    pub done_24h_count: usize,
}

/// Pre-projected per-node signals supplied to [`classify_work_hold_state`] and
/// [`count_leaf_work`] (zero raw wait-tag parsing inside `packages/tasks`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkHoldSignals {
    pub has_unresolved_deps: bool,
    pub has_human_wait: bool,
    pub has_external_wait: bool,
    pub has_role_wait: bool,
    pub has_other_wait: bool,
    pub has_open_linked_decision: bool,
    pub dispatch_ledger_parked: bool,
    pub is_stopped: bool,
    pub awaiting_trust: bool,
    pub blocker_category: Option<BlockerCategory>,
}

impl WorkHoldSignals {
    pub const fn has_any_wait(&self) -> bool {
        self.has_human_wait || self.has_external_wait || self.has_role_wait || self.has_other_wait
    }

    /// Folds a single wait-target handle (e.g. `human:alice`, `external:ci`, `role:reviewer`)
    /// into this signal set.
    pub fn record_wait_target(&mut self, raw: &str) {
        let t = raw.trim();
        let t = t.strip_prefix("node:").unwrap_or(t).trim();
        if t.is_empty() {
            return;
        }
        let lc = t.to_ascii_lowercase();
        if lc.starts_with("human:") || lc == "role:owner" || lc == "role:admin" {
            self.has_human_wait = true;
        } else if lc.starts_with("external:") {
            self.has_external_wait = true;
        } else if lc.starts_with("role:") {
            self.has_role_wait = true;
        } else {
            self.has_other_wait = true;
        }
    }
}

/// Optional scoping/truncation parameters for [`count_leaf_work_scoped`].
#[derive(Debug, Clone, Copy, Default)]
pub struct LeafCountScope<'a> {
    /// When `Some`, only nodes whose IDs are in this set contribute to counts (while all input
    /// nodes still participate in container-child and prerequisite-satisfaction resolution).
    pub include_ids: Option<&'a BTreeSet<String>>,
    /// Additional node IDs known to be containers (e.g. parents with unloaded children during a
    /// truncated snapshot scan).
    pub extra_container_ids: Option<&'a BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskReviewView {
    pub reviewers: Vec<String>,
    pub round: u32,
    pub approvals: u32,
    pub required_approvals: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDiffStat {
    pub additions: u64,
    pub deletions: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskChangeView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peel_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stat: Option<TaskDiffStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergeTrainBatch {
    pub batch_id: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    pub task_ids: Vec<String>,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rev: Option<String>,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergeTrainSummary {
    pub in_train_count: usize,
    pub unbatched_count: usize,
    pub batches: Vec<MergeTrainBatch>,
}

/// One bounded finding entry inside a [`TaskTriageContext`] (domain-neutral contract).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskTriageFinding {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Resolved task reference linked from a trusted [`TaskTriageItem`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskTriageRelatedTask {
    pub id: String,
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Validated in-app navigation link related to a [`TaskTriageItem`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskTriageLink {
    pub label: String,
    pub view: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

/// Optional structured decision context explaining what a peer triage item is, why it matters,
/// and what it relates to (domain-neutral contract populated by the owning intake plugin).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskTriageContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_description: Option<String>,
    #[serde(default)]
    pub automated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks_landing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_it_matters: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downsides: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caveat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<TaskTriageFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    #[serde(default, skip_serializing)]
    pub related_task_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_tasks: Vec<TaskTriageRelatedTask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_links: Vec<TaskTriageLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub re_triage_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_hint: Option<String>,
}

/// Optional peer intake item surfaced in `Needs You -> Triage` (domain-neutral contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskTriageItem {
    pub id: String,
    pub title: String,
    pub ask: String,
    pub source: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub trusted: bool,
    pub priority: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TaskTriageContext>,
}

pub(crate) fn non_empty_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn pos_i64(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(Value::as_i64).filter(|&v| v > 0)
}

fn value_as_ref_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn single_line_snippet(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn format_compact_duration(ms: i64) -> String {
    let mins = (ms.max(0) / 60_000).max(1);
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 48 * 60 {
        let h = mins / 60;
        let m = mins % 60;
        if m == 0 { format!("{h}h") } else { format!("{h}h {m}m") }
    } else {
        format!("{}d", mins / (24 * 60))
    }
}

pub fn is_parked_task(node: &Node) -> bool {
    has_tag(&node.tags, TAG_PARKED) || blocked_kind_of(node) == Some(BlockedKind::Parked)
}

pub fn is_cancelled_task(node: &Node) -> bool {
    let is_c = |s: &str| {
        let t = s.trim();
        t.eq_ignore_ascii_case(TaskResolution::Cancelled.as_str())
            || t.eq_ignore_ascii_case("canceled")
    };
    has_tag(&node.tags, TAG_CANCELLED)
        || has_tag(&node.tags, "canceled")
        || has_tag(&node.tags, "status:cancelled")
        || has_tag(&node.tags, "status:canceled")
        || node.body.get("resolution").and_then(Value::as_str).is_some_and(is_c)
        || node.body.get("status").and_then(Value::as_str).is_some_and(is_c)
}

pub fn stage_entered_ms_of(node: &Node) -> i64 {
    pos_i64(&node.body, "stage_entered_ms")
        .or_else(|| pos_i64(&node.body, "updated_at_ms"))
        .unwrap_or(node.updated_at)
}

pub fn completed_at_ms_of(node: &Node) -> Option<i64> {
    if status_of_node(node) != TaskStatus::Done {
        return None;
    }
    Some(
        pos_i64(&node.body, "completed_at_ms")
            .or_else(|| pos_i64(&node.body, "promoted_at_ms"))
            .or_else(|| pos_i64(&node.body, "updated_at_ms"))
            .unwrap_or(node.updated_at),
    )
}

pub fn last_progress_ms_of(node: &Node) -> i64 {
    let mut best = 0i64;
    for key in ["updated_at_ms", "active_form_at_ms", "stage_entered_ms", "submitted_at_ms"] {
        if let Some(v) = pos_i64(&node.body, key) {
            best = best.max(v);
        }
    }
    if best > 0 { best } else { node.updated_at }
}

pub fn deferred_until_ms_of(node: &Node) -> Option<i64> {
    pos_i64(&node.body, "deferred_until_ms")
}

/// Returns `true` when `node` is actively snoozed past `now_ms` without a strictly newer
/// escalation arriving after `deferred_at_ms`.
pub fn is_snoozed(node: &Node, latest_escalation_ms: Option<i64>, now_ms: i64) -> bool {
    if pos_i64(&node.body, "snoozed_until_ms").is_some_and(|until| until > now_ms) {
        return true;
    }
    let Some(until_ms) = deferred_until_ms_of(node) else {
        return false;
    };
    if until_ms <= now_ms {
        return false;
    }
    let Some(deferred_at) = pos_i64(&node.body, "deferred_at_ms") else {
        return true;
    };
    let mut newest = latest_escalation_ms.unwrap_or(0);
    for key in ["last_peeled_ms", "last_failure_ms", "circuit_opened_at_ms"] {
        if let Some(v) = pos_i64(&node.body, key) {
            newest = newest.max(v);
        }
    }
    newest <= deferred_at
}

fn conflict_files_of(body: &Value) -> Vec<String> {
    body.get("conflict_files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn peel_count_of(body: &Value) -> u32 {
    body.get("peel_count").and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32
}

/// Inputs for [`classify_task_attention`].
pub struct AttentionInput<'a> {
    pub node: &'a Node,
    pub is_container: bool,
    pub signals: &'a TaskWaitSignals,
    pub unblocks_count: usize,
    pub sla: &'a TaskSlaConfig,
    pub max_consecutive_failures: u32,
    pub now_ms: i64,
}

/// Classifies a single task node into at most one typed `Needs You` bucket (`specs/tasks.md` §3.3).
pub fn classify_task_attention(inp: AttentionInput<'_>) -> Option<TaskAttention> {
    let AttentionInput {
        node,
        is_container,
        signals,
        unblocks_count,
        sla,
        max_consecutive_failures,
        now_ms,
    } = inp;
    if node.deleted
        || !has_tag(&node.tags, TAG_TASK)
        || has_tag(&node.tags, TAG_SUPERSEDED)
        || is_cancelled_task(node)
    {
        return None;
    }
    let status = status_of_node(node);
    if status.is_terminal()
        || (status == TaskStatus::Blocked && has_terminal_done_resolution(node))
        || is_snoozed(node, signals.latest_escalation_ms, now_ms)
    {
        return None;
    }

    let body = &node.body;
    let parked = is_parked_task(node);
    let held_external = external_hold_of(node).is_some();
    let bk = blocked_kind_of(node);
    let other_only = signals.has_other_human_wait && !signals.has_viewer_wait;

    let own_decision = !other_only
        && (has_open_decision(body) || (!is_container && status == TaskStatus::NeedsDecision));
    let owner_hold = !is_container
        && !parked
        && !held_external
        && status == TaskStatus::Blocked
        && bk == Some(BlockedKind::Owner)
        && (signals.has_viewer_wait
            || (!signals.has_other_human_wait
                && !signals.has_autonomous_wait
                && crate::query::owner_reply_grace_until_ms(
                    node,
                    signals.latest_escalation_ms,
                    now_ms,
                )
                .is_none()));
    let is_review =
        signals.has_viewer_wait && (status == TaskStatus::InReview || signals.viewer_review_requested);
    let is_triage = !parked
        && !held_external
        && status == TaskStatus::Todo
        && has_tag(&node.tags, TAG_TRIAGE)
        && (signals.has_viewer_wait || !signals.swarm_active);
    let is_decision =
        own_decision || owner_hold || (signals.has_viewer_wait && !is_review && !is_triage);

    let wait_since = signals.viewer_wait_since_ms.unwrap_or_else(|| stage_entered_ms_of(node));
    let clean_reason = signals
        .viewer_wait_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty() && !r.eq_ignore_ascii_case("review_requested"));

    if is_decision {
        let dec_q = body
            .pointer("/decision/question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                body.pointer("/decision/why_blocked")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let raw_ask = dec_q
            .or(signals.linked_question.as_deref())
            .or(clean_reason)
            .or_else(|| non_empty_str(body, "blocked_reason"))
            .or_else(|| non_empty_str(body, "summary"))
            .unwrap_or("Decision needed from you");
        let since_ms = body
            .pointer("/decision/requested_at_ms")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
            .unwrap_or(wait_since);
        return Some(TaskAttention {
            reason: AttentionReason::Decision,
            ask: single_line_snippet(raw_ask, 200),
            unblocks_count,
            since_ms,
            stall_kind: None,
            stall: None,
            inline_actions: vec!["decide".into(), "defer".into()],
        });
    }

    if is_review {
        let change_ref = body
            .get("pending_change")
            .or_else(|| body.get("pending_cl"))
            .and_then(value_as_ref_str);
        let fallback = change_ref
            .map(|c| format!("Review and sign off on {c}"))
            .unwrap_or_else(|| "Awaiting your review".to_string());
        let raw_ask = clean_reason
            .or_else(|| non_empty_str(body, "summary"))
            .unwrap_or(&fallback);
        return Some(TaskAttention {
            reason: AttentionReason::Review,
            ask: single_line_snippet(raw_ask, 200),
            unblocks_count,
            since_ms: wait_since,
            stall_kind: None,
            stall: None,
            inline_actions: vec!["approve".into(), "decide".into(), "defer".into()],
        });
    }

    if is_triage {
        let raw_ask = clean_reason
            .or_else(|| non_empty_str(body, "summary"))
            .or_else(|| non_empty_str(body, "title"))
            .unwrap_or("Intake item awaiting triage");
        return Some(TaskAttention {
            reason: AttentionReason::Triage,
            ask: single_line_snippet(raw_ask, 200),
            unblocks_count,
            since_ms: wait_since,
            stall_kind: None,
            stall: None,
            inline_actions: vec!["accept".into(), "reject".into(), "defer".into()],
        });
    }

    if parked || held_external || is_container {
        return None;
    }

    let has_submitted_change = has_submitted_change_of(body);

    // (a) retry_capped
    let last_prog = last_progress_ms_of(node);
    let has_circuit_tag = has_tag(&node.tags, TAG_CIRCUIT_OPEN);
    let body_circuit_open = body.get("circuit_open").and_then(Value::as_bool).unwrap_or(false);
    let is_external_block = status == TaskStatus::Blocked && bk == Some(BlockedKind::External);
    let (max_fail, max_attempts, dispatch_attempts, consec_fail, submit_fail) =
        retry_counters_of(body, max_consecutive_failures);
    let retry_counter = if dispatch_attempts > 0 && dispatch_attempts >= max_attempts {
        Some((dispatch_attempts, max_attempts, "dispatch"))
    } else if submit_fail >= max_fail {
        Some((submit_fail, max_fail, "submit"))
    } else if consec_fail >= max_fail {
        Some((consec_fail, max_fail, "dispatch"))
    } else {
        None
    };
    if has_circuit_tag || is_external_block || retry_counter.is_some() {
        let failure = summarize_node_failure(node, true, MAX_STALL_CAUSE_CHARS);
        let blocked_cause = non_empty_str(body, "blocked_reason")
            .map(|r| summarize_error_line(r, MAX_STALL_CAUSE_CHARS))
            .filter(|s| !s.is_empty());
        let (stage, label, cause, headline, count, limit) = if is_external_block && !has_circuit_tag
        {
            (
                "external",
                "External failure",
                blocked_cause.or_else(|| failure.and_then(|f| f.cause)),
                "Blocked on an external failure".to_string(),
                None,
                None,
            )
        } else {
            let prefer_submit = matches!(retry_counter, Some((_, _, "submit")))
                && failure.as_ref().is_none_or(|f| f.stage == "dispatch");
            let (stage, label) = if prefer_submit {
                ("submit", "Submit failed")
            } else if let Some(ref f) = failure {
                (f.stage, f.label)
            } else {
                ("dispatch", "Dispatch failed")
            };
            let fail_cause = if prefer_submit { None } else { failure.and_then(|f| f.cause) };
            let cause = if has_circuit_tag {
                blocked_cause.or(fail_cause)
            } else {
                fail_cause.or(blocked_cause)
            };
            let noun = match stage {
                "submit" => "submit",
                "promote" => "promote",
                "canary" => "canary",
                _ => "worker",
            };
            let (headline, count, limit) = match retry_counter {
                Some((c, l, _)) => {
                    let word = if l == 1 { "attempt" } else { "attempts" };
                    (format!("Stopped after {c} of {l} {noun} {word}"), Some(c), Some(l))
                }
                None => (format!("Stopped after repeated {noun} failures"), None, None),
            };
            (stage, label, cause, headline, count, limit)
        };
        let ask = match cause.as_deref() {
            Some(c) => single_line_snippet(&format!("{headline}: {c}"), 240),
            None => headline,
        };
        return Some(TaskAttention {
            reason: AttentionReason::Stalled,
            ask,
            unblocks_count,
            since_ms: last_prog,
            stall_kind: Some(StallKind::RetryCapped),
            stall: Some(TaskStallInfo {
                stage: Some(stage.into()),
                label: Some(label.into()),
                cause,
                count,
                limit,
                circuit_open: has_circuit_tag || body_circuit_open,
                ..Default::default()
            }),
            inline_actions: stall_inline_actions(
                status,
                StallKind::RetryCapped,
                has_submitted_change,
            ),
        });
    }

    // (b) conflict_peeled
    let peels = peel_count_of(body).max(signals.peel_count_floor);
    if sla.peel_threshold > 0 && peels >= sla.peel_threshold {
        let conflicts = conflict_files_of(body);
        let cause = summarize_node_failure(node, false, MAX_STALL_CAUSE_CHARS).and_then(|f| f.cause);
        let times = if peels == 1 { "time" } else { "times" };
        let headline = format!("Pulled from merge train {peels} {times} due to conflicts");
        let ask = match conflicts.first() {
            Some(path) if conflicts.len() > 1 => {
                format!("{headline} · {path} (+{} more)", conflicts.len() - 1)
            }
            Some(path) => format!("{headline} · {path}"),
            None => headline,
        };
        return Some(TaskAttention {
            reason: AttentionReason::Stalled,
            ask,
            unblocks_count,
            since_ms: pos_i64(body, "last_peeled_ms").unwrap_or(last_prog),
            stall_kind: Some(StallKind::ConflictPeeled),
            stall: Some(TaskStallInfo {
                stage: Some("merge_train".into()),
                label: Some("Merge conflict".into()),
                cause,
                count: Some(peels),
                limit: Some(sla.peel_threshold),
                conflict_files: conflicts.into_iter().take(MAX_STALL_CONFLICT_FILES).collect(),
                ..Default::default()
            }),
            inline_actions: stall_inline_actions(
                status,
                StallKind::ConflictPeeled,
                has_submitted_change,
            ),
        });
    }

    // (c) idle_past_sla (skip when awaiting another human or a healthy external wait)
    if other_only || last_prog <= 0 {
        return None;
    }
    if signals.has_external_wait {
        if sla.external_ms <= 0 {
            return None;
        }
        let ext_since = signals.external_wait_since_ms.unwrap_or(last_prog);
        let elapsed = now_ms.saturating_sub(ext_since);
        if elapsed >= sla.external_ms {
            let cause = non_empty_str(body, "blocked_reason")
                .map(|r| single_line_snippet(r, MAX_STALL_CAUSE_CHARS));
            return Some(TaskAttention {
                reason: AttentionReason::Stalled,
                ask: format!(
                    "Waiting on external dependency for {} ({} threshold)",
                    format_compact_duration(elapsed),
                    format_compact_duration(sla.external_ms),
                ),
                unblocks_count,
                since_ms: ext_since,
                stall_kind: Some(StallKind::IdlePastSla),
                stall: Some(TaskStallInfo {
                    stage: Some("external".into()),
                    label: Some("External wait".into()),
                    cause,
                    sla_ms: Some(sla.external_ms),
                    ..Default::default()
                }),
                inline_actions: stall_inline_actions(
                    status,
                    StallKind::IdlePastSla,
                    has_submitted_change,
                ),
            });
        }
        return None;
    }

    let (stage_sla_ms, stage_key, stage_label, badge_label) = match status {
        TaskStatus::InProgress => (sla.in_progress_ms, "in_progress", "in progress", "No recent update"),
        TaskStatus::InReview => (sla.in_review_ms, "in_review", "in review", "Quiet in review"),
        TaskStatus::Approved => (
            sla.approved_ms,
            "approved",
            if has_submitted_change { "awaiting promote" } else { "awaiting submit" },
            if has_submitted_change { "Awaiting promote" } else { "Awaiting submit" },
        ),
        _ => return None,
    };
    let elapsed = now_ms.saturating_sub(last_prog);
    if stage_sla_ms > 0 && elapsed >= stage_sla_ms {
        let cause = match status {
            TaskStatus::InProgress => {
                summarize_node_failure(node, true, MAX_STALL_CAUSE_CHARS).and_then(|f| f.cause)
            }
            TaskStatus::Approved => {
                summarize_node_failure(node, false, MAX_STALL_CAUSE_CHARS).and_then(|f| f.cause)
            }
            _ => None,
        };
        return Some(TaskAttention {
            reason: AttentionReason::Stalled,
            ask: format!(
                "No task update for {} while {stage_label} ({} threshold)",
                format_compact_duration(elapsed),
                format_compact_duration(stage_sla_ms),
            ),
            unblocks_count,
            since_ms: last_prog,
            stall_kind: Some(StallKind::IdlePastSla),
            stall: Some(TaskStallInfo {
                stage: Some(stage_key.into()),
                label: Some(badge_label.into()),
                cause,
                sla_ms: Some(stage_sla_ms),
                ..Default::default()
            }),
            inline_actions: stall_inline_actions(
                status,
                StallKind::IdlePastSla,
                has_submitted_change,
            ),
        });
    }
    None
}

fn has_submitted_change_of(body: &Value) -> bool {
    has_verified_submitted_change(body)
}

/// Returns `true` when `node` or any live ancestor (up to `MAX_TASK_DEPTH` hops) carries
/// `requires:promoted`.
pub(crate) fn node_requires_promoted_in_graph<'a>(
    node: &Node,
    graph: &TaskEdgeGraph,
    lookup: impl Fn(&str) -> Option<&'a Node>,
) -> bool {
    if requires_promoted_prereqs(&node.tags) {
        return true;
    }
    let mut cur = node.id.as_str();
    let mut seen = BTreeSet::from([cur]);
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(pid) = graph.parent_by_child.get(cur).map(String::as_str) else {
            break;
        };
        if !seen.insert(pid) {
            break;
        }
        if let Some(anc) = lookup(pid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
            if requires_promoted_prereqs(&anc.tags) {
                return true;
            }
        }
        cur = pid;
    }
    false
}

fn retry_counters_of(body: &Value, max_consecutive_failures: u32) -> (u32, u32, u32, u32, u32) {
    let max_fail = max_consecutive_failures.max(1);
    let max_attempts = body
        .get("max_attempts")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(max_fail);
    let u32_of = |k: &str| body.get(k).and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32;
    (max_fail, max_attempts, u32_of("dispatch_attempts"), u32_of("consecutive_failures"), u32_of("submit_consecutive_failures"))
}

fn attempt_word(n: u32) -> &'static str {
    if n == 1 { "attempt" } else { "attempts" }
}

fn format_idle_suffix(elapsed_ms: i64, sla_ms: Option<i64>) -> String {
    let mut out = String::new();
    if elapsed_ms > 0 {
        out.push_str(" for ");
        out.push_str(&format_compact_duration(elapsed_ms));
    }
    if let Some(sla) = sla_ms.filter(|&v| v > 0) {
        out.push_str(" (");
        out.push_str(&format_compact_duration(sla));
        out.push_str(" threshold)");
    }
    out
}

fn format_landing_summary(batch: Option<(&str, &str)>, submitted: bool, dur: &str) -> String {
    if let Some((bid, phase)) = batch {
        format!("In merge train batch #{bid} ({phase})")
    } else if submitted {
        format!("Submitted — awaiting automatic promotion{dur}")
    } else {
        format!("Queued for automatic merge-train landing{dur}")
    }
}

/// Reclassifies a `stalled` [`TaskAttention`] into [`TaskAutoHandling`] when
/// automation is still actively running or queued to recover the task.
///
/// Returns `None` for non-stalled attentions and for genuinely halted tasks
/// (`blocked`, `parked`, `circuit-open`, external stage, exhausted retries with
/// no running actor, or paused/absent recovery lanes).
pub fn classify_auto_handling(
    node: &Node,
    att: &TaskAttention,
    automation: TaskAutomationState,
    batch: Option<(&str, &str)>,
    max_consecutive_failures: u32,
    now_ms: i64,
) -> Option<TaskAutoHandling> {
    if att.reason != AttentionReason::Stalled {
        return None;
    }
    let status = status_of_node(node);
    if status.is_terminal()
        || status == TaskStatus::Blocked
        || is_parked_task(node)
        || external_hold_of(node).is_some()
    {
        return None;
    }
    let body = &node.body;
    let stall_ref = att.stall.as_ref();
    let circuit_open = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || stall_ref.is_some_and(|s| s.circuit_open);
    if circuit_open || stall_ref.and_then(|s| s.stage.as_deref()) == Some("external") {
        return None;
    }

    let actor_working = stall_ref.and_then(|s| s.actor_state) == Some(StallActorState::Working);
    let (max_fail, max_attempts, dispatch_attempts, consec_fail, submit_fail) =
        retry_counters_of(body, max_consecutive_failures);
    let below_cap = (dispatch_attempts == 0 || dispatch_attempts < max_attempts)
        && consec_fail < max_fail
        && submit_fail < max_fail;
    let has_submitted = has_submitted_change_of(body);
    let no_worker = non_empty_str(body, "dispatched_worker").is_none();
    let needs_redispatch = no_worker
        && body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
        && body.get("needs_redispatch").and_then(Value::as_bool) == Some(true);
    let queued_dispatch = automation.dispatch_active
        && below_cap
        && ((status == TaskStatus::InProgress && needs_redispatch)
            || (status == TaskStatus::Todo && no_worker));
    let landing_active = if has_submitted {
        automation.promote_active
    } else {
        automation.submit_active
    };
    let prior_fail = if submit_fail > 0 && submit_fail < max_fail {
        Some((submit_fail, max_fail, "submit"))
    } else if consec_fail > 0 && consec_fail < max_fail {
        Some((consec_fail, max_fail, "dispatch"))
    } else {
        None
    };
    let elapsed = if att.since_ms > 0 { now_ms.saturating_sub(att.since_ms) } else { 0 };
    let dur = format_idle_suffix(elapsed, stall_ref.and_then(|s| s.sla_ms));
    let mut counter_override: Option<(u32, u32, &'static str)> = None;

    let (kind, label, summary) = match att.stall_kind? {
        StallKind::RetryCapped if actor_working => {
            if status == TaskStatus::InReview {
                (
                    AutoHandlingKind::LongRunning,
                    "Long-running review",
                    format!("Still in review — no task update{dur}"),
                )
            } else {
                let summary = match (stall_ref.and_then(|s| s.count), stall_ref.and_then(|s| s.limit)) {
                    (Some(c), Some(l)) => {
                        format!("Retry in progress — worker is still running ({c} of {l} {})", attempt_word(l))
                    }
                    _ => "Retry in progress — worker is still running".to_string(),
                };
                (AutoHandlingKind::AutoRetrying, "Auto-retrying", summary)
            }
        }
        StallKind::ConflictPeeled => {
            let peels = stall_ref.and_then(|s| s.count).unwrap_or_else(|| peel_count_of(body));
            let after = if peels > 0 {
                let w = if peels == 1 { "conflict" } else { "conflicts" };
                format!(" after {peels} merge-train {w}")
            } else {
                " after merge-train conflict".to_string()
            };
            if actor_working {
                let verb = if status == TaskStatus::InReview { "Reviewing" } else { "Rebasing" };
                (AutoHandlingKind::AutoRebasing, "Auto-rebasing", format!("{verb} automatically{after}"))
            } else if queued_dispatch {
                (AutoHandlingKind::AutoRebasing, "Auto-rebasing", format!("Queued for automatic rebase{after}"))
            } else if status == TaskStatus::Approved && landing_active && below_cap {
                (
                    AutoHandlingKind::AutoLanding,
                    "Auto-landing",
                    format_landing_summary(batch, has_submitted, &dur),
                )
            } else {
                return None;
            }
        }
        StallKind::IdlePastSla => match status {
            TaskStatus::InProgress if actor_working => {
                if let Some((c, l, stage)) = prior_fail {
                    counter_override = Some((c, l, stage));
                    (
                        AutoHandlingKind::AutoRetrying,
                        "Auto-retrying",
                        format!("Retrying automatically ({c} of {l} {} failed) — no task update{dur}", attempt_word(l)),
                    )
                } else {
                    (
                        AutoHandlingKind::LongRunning,
                        "Long-running",
                        format!("Still running — no task update{dur}"),
                    )
                }
            }
            TaskStatus::InProgress if queued_dispatch => {
                let summary = if let Some((c, l, stage)) = prior_fail {
                    counter_override = Some((c, l, stage));
                    format!("Queued for automatic retry ({c} of {l} {} failed)", attempt_word(l))
                } else {
                    "Queued for automatic redispatch".to_string()
                };
                (AutoHandlingKind::AutoRetrying, "Auto-retrying", summary)
            }
            TaskStatus::InReview if actor_working => (
                AutoHandlingKind::LongRunning,
                "Long-running review",
                format!("Still in review — no task update{dur}"),
            ),
            TaskStatus::Approved if landing_active && below_cap => {
                let submit_retry = !has_submitted
                    && (pos_i64(body, "submit_next_retry_at_ms").is_some() || submit_fail > 0);
                let canary_retry = has_submitted && pos_i64(body, "next_canary_retry_at_ms").is_some();
                if canary_retry {
                    (AutoHandlingKind::AutoRetrying, "Auto-retrying", "Queued for automatic promote retry".to_string())
                } else if submit_retry {
                    let summary = if submit_fail > 0 {
                        counter_override = Some((submit_fail, max_fail, "submit"));
                        format!(
                            "Queued for automatic submit retry ({submit_fail} of {max_fail} {} failed)",
                            attempt_word(max_fail)
                        )
                    } else {
                        "Queued for automatic submit retry".to_string()
                    };
                    (AutoHandlingKind::AutoRetrying, "Auto-retrying", summary)
                } else {
                    (
                        AutoHandlingKind::AutoLanding,
                        "Auto-landing",
                        format_landing_summary(batch, has_submitted, &dur),
                    )
                }
            }
            TaskStatus::Approved if actor_working => (
                AutoHandlingKind::LongRunning,
                "Long-running",
                format!("Still running — no task update{dur}"),
            ),
            _ => return None,
        },
        _ => return None,
    };

    let mut stall = att.stall.clone();
    if let Some(ref mut s) = stall {
        s.label = Some(label.to_string());
        if let Some((c, l, stage)) = counter_override {
            s.stage = Some(stage.to_string());
            s.count = Some(c);
            s.limit = Some(l);
        }
    }
    Some(TaskAutoHandling {
        kind,
        label: label.to_string(),
        summary,
        unblocks_count: att.unblocks_count,
        since_ms: att.since_ms,
        stall_kind: att.stall_kind,
        stall,
        inline_actions: att.inline_actions.clone(),
    })
}

/// Moves every automatically handled `stalled` entry out of `attentions` into a
/// disjoint [`TaskAutoHandling`] map so `Needs You` counts, filters, badges,
/// and workstream critical blockers only reflect tasks needing human action.
pub fn partition_auto_handled_tasks<'a>(
    tasks: &[Node],
    attentions: &mut BTreeMap<String, TaskAttention>,
    automation: TaskAutomationState,
    batch_for: impl Fn(&str) -> Option<(&'a str, &'a str)>,
    max_consecutive_failures: u32,
    now_ms: i64,
) -> BTreeMap<String, TaskAutoHandling> {
    let mut out = BTreeMap::new();
    for node in tasks {
        let Some(att) = attentions.get(&node.id) else { continue };
        if let Some(ah) = classify_auto_handling(
            node,
            att,
            automation,
            batch_for(&node.id),
            max_consecutive_failures,
            now_ms,
        ) {
            attentions.remove(&node.id);
            out.insert(node.id.clone(), ah);
        }
    }
    out
}

fn stall_inline_actions(
    status: TaskStatus,
    kind: StallKind,
    has_submitted_change: bool,
) -> Vec<String> {
    let idle_post_handoff = kind == StallKind::IdlePastSla
        && matches!(status, TaskStatus::InReview | TaskStatus::Approved);
    if has_submitted_change || idle_post_handoff {
        return vec!["defer".into(), "park".into()];
    }
    if status == TaskStatus::Blocked {
        vec!["unblock".into(), "retry".into(), "park".into(), "defer".into()]
    } else {
        vec!["retry".into(), "park".into(), "defer".into()]
    }
}

pub fn file_scopes_of(node: &Node) -> Vec<String> {
    node.body
        .get("file_scopes")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Projects vendor-neutral change/PR & diff metadata for a task (§7.4, §7.5).
pub fn project_task_change(
    node: &Node,
    batch: Option<(&str, &str, Option<&str>)>,
    peel_count_floor: u32,
) -> Option<TaskChangeView> {
    let body = &node.body;
    let pending_change =
        body.get("pending_change").or_else(|| body.get("pending_cl")).and_then(value_as_ref_str);
    let submitted_change = body
        .get("submitted_change")
        .or_else(|| body.get("submitted_cl"))
        .and_then(value_as_ref_str);
    let promoted_rev = body
        .pointer("/promotion_receipt/target_rev")
        .or_else(|| body.pointer("/promotion_receipt/rev"))
        .and_then(value_as_ref_str);
    let peels = peel_count_of(body).max(peel_count_floor);
    let peel_count = (peels > 0).then_some(peels);
    let conflict_files = conflict_files_of(body);
    let diff_stat = body.get("diff_stat").and_then(Value::as_object).and_then(|o| {
        let add = o.get("additions").or_else(|| o.get("added")).and_then(Value::as_u64);
        let del = o.get("deletions").or_else(|| o.get("deleted")).and_then(Value::as_u64);
        let files = o.get("files").and_then(Value::as_u64);
        (add.is_some() || del.is_some() || files.is_some()).then_some(TaskDiffStat {
            additions: add.unwrap_or(0),
            deletions: del.unwrap_or(0),
            files,
        })
    });
    let review_url = non_empty_str(body, "review_url")
        .or_else(|| non_empty_str(body, "change_url"))
        .or_else(|| non_empty_str(body, "pr_url"))
        .map(str::to_string);
    let (batch_id, batch_phase, batch_tier) = match batch {
        Some((id, phase, tier)) => {
            (Some(id.to_string()), Some(phase.to_string()), tier.map(str::to_string))
        }
        None => (None, None, None),
    };
    if pending_change.is_none()
        && submitted_change.is_none()
        && promoted_rev.is_none()
        && batch_id.is_none()
        && peel_count.is_none()
        && conflict_files.is_empty()
        && diff_stat.is_none()
    {
        return None;
    }
    let status = status_of_node(node);
    let state = if let Some(ref rev) = promoted_rev {
        Some(format!("promoted @ {rev}"))
    } else if let (Some(ref bid), Some(ref ph)) = (&batch_id, &batch_phase) {
        Some(format!("batch:{bid} {ph}"))
    } else if submitted_change.is_some() {
        if status == TaskStatus::Approved {
            Some("Awaiting promote".to_string())
        } else {
            Some("submitted".to_string())
        }
    } else if status == TaskStatus::Approved {
        Some("Awaiting submit".to_string())
    } else if status == TaskStatus::InReview {
        Some("in review".to_string())
    } else if pending_change.is_some() {
        Some("draft".to_string())
    } else {
        None
    };
    Some(TaskChangeView {
        pending_change,
        submitted_change,
        promoted_rev,
        state,
        batch_id,
        batch_phase,
        batch_tier,
        peel_count,
        conflict_files,
        diff_stat,
        review_url,
    })
}

fn is_landed_done_leaf(n: &Node) -> bool {
    !has_tag(&n.tags, TAG_SUPERSEDED)
        && !has_terminal_done_resolution(n)
        && non_empty_str(&n.body, "superseded_by").is_none()
}

/// Counts rolling `done` leaf tasks over `(total_done, done_30m, done_24h)`.
///
/// `total_done` includes `status:done` tasks closed as `superseded` / `already_shipped` /
/// `duplicate`, while the rolling landed windows (`done_30m`, `done_24h`) exclude them so
/// non-shipped closeouts do not inflate landed throughput.
pub fn count_done_windows(
    done_nodes: &[Node],
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    now_ms: i64,
) -> (usize, usize, usize) {
    let cutoff_30m = now_ms.saturating_sub(DONE_WINDOW_30M_MS);
    let cutoff_24h = now_ms.saturating_sub(DONE_WINDOW_24H_MS);
    let mut total = 0usize;
    let mut c30 = 0usize;
    let mut c24 = 0usize;
    for n in done_nodes {
        if n.deleted
            || !has_tag(&n.tags, TAG_TASK)
            || status_of_node(n) != TaskStatus::Done
            || is_container_node(n)
            || children_by_parent.get(&n.id).is_some_and(|cs| !cs.is_empty())
        {
            continue;
        }
        total += 1;
        if !is_landed_done_leaf(n) {
            continue;
        }
        if let Some(ts) = completed_at_ms_of(n) {
            if ts >= cutoff_30m {
                c30 += 1;
            }
            if ts >= cutoff_24h {
                c24 += 1;
            }
        }
    }
    (total, c30, c24)
}

/// Truncates trimmed text to `max_chars` Unicode scalar values, appending `…` when shortened.
pub fn snippet_chars(raw: &str, max_chars: usize) -> String {
    let t = raw.trim();
    if t.chars().count() <= max_chars {
        return t.to_string();
    }
    let mut s: String = t.chars().take(max_chars.saturating_sub(1)).collect();
    s.push('…');
    s
}

/// Projects a pending `task_proposal` node with resolved member summaries.
pub fn build_proposal_row(p: &Node, nodes_map: &BTreeMap<String, Node>) -> Value {
    let member_ids: Vec<String> = p
        .body
        .get("member_ids")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let members: Vec<Value> = member_ids
        .iter()
        .map(|mid| match nodes_map.get(mid) {
            Some(mn) if !mn.deleted => json!({
                "id": mid,
                "exists": true,
                "title": mn.body.get("title").and_then(Value::as_str).unwrap_or(mid),
                "status": status_of_node(mn).as_str(),
            }),
            _ => json!({ "id": mid, "exists": false, "title": Value::Null, "status": Value::Null }),
        })
        .collect();
    json!({
        "id": p.id,
        "title": p.body.get("title").and_then(Value::as_str).unwrap_or(&p.id),
        "rule": p.body.get("rule").and_then(Value::as_str).unwrap_or("cluster"),
        "score": p.body.get("score").cloned().unwrap_or(Value::Null),
        "area": p.body.get("area").cloned().unwrap_or(Value::Null),
        "member_ids": member_ids,
        "members": members,
        "updated_at": p.updated_at,
        "node_version": p.version,
    })
}

/// Projects reviewer list, 1-indexed review round, and approval quorum for a task.
pub fn project_task_review(
    node: &Node,
    graph: &TaskEdgeGraph,
    fallback_reviewers: &[String],
    history: Option<&[Value]>,
    approvals: u32,
    edge_changes: usize,
) -> Option<TaskReviewView> {
    let mut reviewers = BTreeSet::new();
    if let Some(rs) = graph.review_by.get(&node.id) {
        reviewers.extend(rs.iter().cloned());
    }
    for k in ["reviewers", "dispatched_reviewers"] {
        if let Some(arr) = node.body.get(k).and_then(Value::as_array) {
            for r in arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                reviewers.insert(r.to_string());
            }
        }
    }
    if let Some(r) = non_empty_str(&node.body, "dispatched_reviewer") {
        reviewers.insert(r.to_string());
    }
    let status = status_of_node(node);
    if status == TaskStatus::InReview && reviewers.is_empty() {
        reviewers.extend(fallback_reviewers.iter().cloned());
    }
    let hist_changes = history
        .map(|rows| {
            rows.iter()
                .filter(|r| {
                    r.get("verdict").and_then(Value::as_str).is_some_and(|v| {
                        matches!(
                            v.to_ascii_lowercase().as_str(),
                            "changes" | "request_changes" | "reject"
                        )
                    })
                })
                .count()
        })
        .unwrap_or(0);
    let changes = hist_changes.max(edge_changes) as u32;
    if status != TaskStatus::InReview && reviewers.is_empty() && approvals == 0 && changes == 0 {
        return None;
    }
    let required_approvals = node
        .body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(1) as u32;
    Some(TaskReviewView {
        reviewers: reviewers.into_iter().collect(),
        round: 1 + changes,
        approvals,
        required_approvals,
    })
}

/// Maximum Unicode scalar length of a projected plain-English `human_summary`.
const MAX_HUMAN_SUMMARY_CHARS: usize = 360;

/// Returns `true` when `node` carries `superseded` and is NOT closed as `status:done`.
///
/// `status:done` tasks closed as `superseded` remain counted in canonical `done` totals (while
/// excluded from rolling landed throughput windows); non-done `superseded` tasks are excluded
/// from all active/terminal stage buckets and active queues.
pub fn is_excluded_superseded_task(node: &Node) -> bool {
    has_tag(&node.tags, TAG_SUPERSEDED) && status_of_node(node) != TaskStatus::Done
}

/// Returns `true` when `node` is a live task participating in canonical container-child checks
/// and stage classification.
pub fn is_countable_task_node(node: &Node) -> bool {
    !node.deleted && has_tag(&node.tags, TAG_TASK) && !is_excluded_superseded_task(node)
}

/// Returns `true` when `tags` or `body` carry an explicit park or circuit-open marker
/// (excluding operator-stopped `parked_stage = "stopped"` and non-parked `blocked_kind` values).
pub fn has_explicit_park_marker_raw(tags: &[String], body: &Value) -> bool {
    tags.iter()
        .any(|t| t.eq_ignore_ascii_case(TAG_PARKED) || t.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN))
        || body.get("parked").and_then(Value::as_bool) == Some(true)
        || body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || body
            .get("parked_stage")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("stopped"))
        || body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(BlockedKind::Parked.as_str()))
}

/// Extracts deduplicated wait-target strings recorded in `body.waiting_on` (strings or objects
/// carrying `wait_target` / `id`), without reading raw wait tags.
pub(crate) fn body_waiting_on_targets(body: &Value) -> Vec<String> {
    let Some(arr) = body.get("waiting_on").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in arr {
        let raw = item.as_str().or_else(|| {
            item.get("wait_target")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        });
        let Some(raw) = raw else {
            continue;
        };
        let t = raw.trim();
        let t = t.strip_prefix("node:").unwrap_or(t).trim();
        if !t.is_empty() && seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }
    out
}

fn with_body_wait_signals(node: &Node, signals: &WorkHoldSignals) -> WorkHoldSignals {
    let mut eff = *signals;
    for target in body_waiting_on_targets(&node.body) {
        eff.record_wait_target(&target);
    }
    eff
}

/// Returns `true` iff `node` reflects a genuine automated failure / circuit-breaker park
/// (never an intentional `external_hold`, operator stop, or non-failure external/dependency wait).
pub fn is_failure_parked_task(node: &Node, signals: &WorkHoldSignals) -> bool {
    if signals.is_stopped || external_hold_of(node).is_some() {
        return false;
    }
    if signals.dispatch_ledger_parked {
        return true;
    }
    if !has_explicit_park_marker_raw(&node.tags, &node.body) {
        return false;
    }
    let body = &node.body;
    let circuit_open = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    if circuit_open {
        return true;
    }
    let eff = with_body_wait_signals(node, signals);
    let has_non_failure_wait = blocked_kind_of(node) == Some(BlockedKind::External)
        || eff.has_human_wait
        || eff.has_external_wait
        || eff.has_role_wait
        || matches!(
            eff.blocker_category,
            Some(BlockerCategory::Waiting | BlockerCategory::Dependency)
        );
    if has_non_failure_wait {
        return false;
    }
    let failure_stage = body
        .get("parked_stage")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "dispatch" | "submit" | "promote" | "canary"
            )
        });
    let attempts_capped = body
        .get("max_attempts")
        .and_then(Value::as_u64)
        .filter(|&m| m > 0)
        .is_some_and(|m| body.get("dispatch_attempts").and_then(Value::as_u64).unwrap_or(0) >= m);
    let blocker_failure = match eff.blocker_category {
        Some(cat) => cat == BlockerCategory::Failure,
        None => [
            "last_promote_error",
            "last_canary_error",
            "last_submit_error",
            "last_dispatch_error",
        ]
        .iter()
        .any(|k| non_empty_str(body, k).is_some()),
    };
    failure_stage || attempts_capped || blocker_failure
}

/// Classifies a single non-terminal task into at most one of the four mutually exclusive
/// [`WorkHoldState`] categories (`waiting_on_dep`, `held_external`, `awaiting_decision`,
/// `failed_parked`).
pub fn classify_work_hold_state(node: &Node, signals: &WorkHoldSignals) -> Option<WorkHoldState> {
    if node.deleted
        || !has_tag(&node.tags, TAG_TASK)
        || has_tag(&node.tags, TAG_SUPERSEDED)
        || is_cancelled_task(node)
    {
        return None;
    }
    let status = status_of_node(node);
    if status.is_terminal() || (status == TaskStatus::Blocked && has_terminal_done_resolution(node))
    {
        return None;
    }
    let eff = with_body_wait_signals(node, signals);
    let bk = blocked_kind_of(node);

    // 1. Explicit open decision / trust gate always surfaces as `awaiting_decision`.
    if status == TaskStatus::NeedsDecision
        || has_open_decision(&node.body)
        || eff.has_open_linked_decision
        || eff.awaiting_trust
    {
        return Some(WorkHoldState::AwaitingDecision);
    }
    // 2. Explicit non-expiring `external_hold` is NEVER counted as `failed_parked`.
    if external_hold_of(node).is_some() {
        return Some(WorkHoldState::HeldExternal);
    }
    // 3. Genuine repeated failures / open circuit breaker / active dispatch-ledger park.
    if is_failure_parked_task(node, &eff) {
        return Some(WorkHoldState::FailedParked);
    }
    // 4. Blocked on a human wait or owner-kind hold.
    if status == TaskStatus::Blocked
        && (eff.has_human_wait
            || (bk == Some(BlockedKind::Owner) && !eff.has_external_wait && !eff.has_role_wait))
    {
        return Some(WorkHoldState::AwaitingDecision);
    }
    // 5. Remaining blocked or non-failure parked tasks.
    let has_park = !eff.is_stopped && has_explicit_park_marker_raw(&node.tags, &node.body);
    if status == TaskStatus::Blocked || has_park {
        if bk == Some(BlockedKind::External) || eff.has_external_wait {
            return Some(WorkHoldState::HeldExternal);
        }
        if eff.has_unresolved_deps
            || bk == Some(BlockedKind::Dependency)
            || eff.blocker_category == Some(BlockerCategory::Dependency)
        {
            return Some(WorkHoldState::WaitingOnDep);
        }
        if !eff.is_stopped && eff.blocker_category == Some(BlockerCategory::Failure) {
            return Some(WorkHoldState::FailedParked);
        }
        return Some(WorkHoldState::HeldExternal);
    }
    // 6. Queued `todo` tasks held back by DAG prerequisites or waits.
    if status == TaskStatus::Todo {
        if eff.has_unresolved_deps {
            return Some(WorkHoldState::WaitingOnDep);
        }
        if eff.has_human_wait {
            return Some(WorkHoldState::AwaitingDecision);
        }
        if eff.has_external_wait {
            return Some(WorkHoldState::HeldExternal);
        }
    }
    None
}

/// Classifies a single task node into its canonical [`WorkStage`], returning `None` for deleted,
/// non-task, non-done `superseded`, or terminally-resolved `blocked` nodes.
pub(crate) fn classify_leaf_stage(node: &Node) -> Option<WorkStage> {
    if !is_countable_task_node(node) {
        return None;
    }
    let st = status_of_node(node);
    match st {
        TaskStatus::Done => Some(WorkStage::Done),
        TaskStatus::Cancelled => Some(WorkStage::Cancelled),
        TaskStatus::Archived => Some(WorkStage::Archived),
        _ if is_cancelled_task(node) => Some(WorkStage::Cancelled),
        TaskStatus::Blocked if has_terminal_done_resolution(node) => None,
        TaskStatus::Blocked => Some(WorkStage::Blocked),
        TaskStatus::NeedsDecision => Some(WorkStage::NeedsDecision),
        TaskStatus::InProgress => Some(WorkStage::InProgress),
        TaskStatus::InReview => Some(WorkStage::InReview),
        TaskStatus::Approved if has_verified_submitted_change(&node.body) => {
            Some(WorkStage::Submitted)
        }
        TaskStatus::Approved => Some(WorkStage::Approved),
        TaskStatus::Todo => Some(WorkStage::Todo),
    }
}

fn has_unresolved_graph_deps(
    node_id: &str,
    graph: &TaskEdgeGraph,
    is_satisfied: impl Fn(&str) -> bool,
) -> bool {
    let deps_unsatisfied = |id: &str| {
        graph
            .depends_on
            .get(id)
            .is_some_and(|deps| deps.iter().any(|d| !is_satisfied(d.as_str())))
    };
    if deps_unsatisfied(node_id) {
        return true;
    }
    let mut cur = node_id;
    let mut seen = BTreeSet::from([cur]);
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(pid) = graph.parent_by_child.get(cur).map(String::as_str) else {
            break;
        };
        if !seen.insert(pid) {
            break;
        }
        if deps_unsatisfied(pid) {
            return true;
        }
        cur = pid;
    }
    false
}

/// Returns `true` when `node` or any ancestor (up to `MAX_TASK_DEPTH`) has an unsatisfied
/// prerequisite in `graph`, honoring inherited `requires:promoted` identically to
/// [`count_leaf_work_scoped`].
pub fn node_has_unresolved_deps(
    node: &Node,
    graph: &TaskEdgeGraph,
    nodes: &BTreeMap<String, Node>,
) -> bool {
    let req_prom = node_requires_promoted_in_graph(node, graph, |aid| {
        nodes.get(aid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
    });
    has_unresolved_graph_deps(&node.id, graph, |d| {
        nodes
            .get(d)
            .is_some_and(|dn| crate::dag::is_prereq_satisfied(dn, req_prom))
    })
}

/// Computes canonical leaf-task stage, hold, readiness, and rolling-done counts over `nodes`.
pub fn count_leaf_work<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
    graph: &TaskEdgeGraph,
    signals_by_id: &BTreeMap<String, WorkHoldSignals>,
    now_ms: i64,
) -> LeafWorkCounts {
    count_leaf_work_scoped(nodes, graph, signals_by_id, &LeafCountScope::default(), now_ms)
}

/// Scoped variant of [`count_leaf_work`] supporting subset counting (e.g. flywheel-scoped
/// snapshots) and extra container IDs from truncated scans while resolving children and
/// prerequisites against the full `nodes` input.
pub fn count_leaf_work_scoped<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
    graph: &TaskEdgeGraph,
    signals_by_id: &BTreeMap<String, WorkHoldSignals>,
    scope: &LeafCountScope<'_>,
    now_ms: i64,
) -> LeafWorkCounts {
    let mut by_id: BTreeMap<&str, &Node> = BTreeMap::new();
    for n in nodes {
        if !n.deleted && has_tag(&n.tags, TAG_TASK) {
            by_id.entry(n.id.as_str()).or_insert(n);
        }
    }
    let mut live_child_ids: BTreeSet<&str> = BTreeSet::new();
    let mut done_ids: BTreeSet<&str> = BTreeSet::new();
    let mut submitted_ids: BTreeSet<&str> = BTreeSet::new();
    for (&id, &n) in &by_id {
        if !is_excluded_superseded_task(n) {
            live_child_ids.insert(id);
        }
        if status_of_node(n) == TaskStatus::Done {
            done_ids.insert(id);
        } else if is_prereq_verified_submitted_raw(&n.tags, &n.body) {
            submitted_ids.insert(id);
        }
    }

    let cutoff_30m = now_ms.saturating_sub(DONE_WINDOW_30M_MS);
    let cutoff_24h = now_ms.saturating_sub(DONE_WINDOW_24H_MS);
    let mut out = LeafWorkCounts::default();

    for (&id, &n) in &by_id {
        if scope.include_ids.is_some_and(|set| !set.contains(id)) {
            continue;
        }
        let is_cont = is_container_node(n)
            || graph
                .children_by_parent
                .get(id)
                .is_some_and(|cs| cs.iter().any(|c| live_child_ids.contains(c.as_str())))
            || scope.extra_container_ids.is_some_and(|set| set.contains(id));
        if is_cont {
            out.container_count += 1;
            continue;
        }
        if has_tag(&n.tags, TAG_SUPERSEDED) {
            out.superseded_count += 1;
        }
        let Some(stage) = classify_leaf_stage(n) else {
            continue;
        };
        out.stage_counts.record(stage);
        if stage == WorkStage::Done {
            if is_landed_done_leaf(n) {
                if let Some(ts) = completed_at_ms_of(n) {
                    if ts >= cutoff_30m {
                        out.done_30m_count += 1;
                    }
                    if ts >= cutoff_24h {
                        out.done_24h_count += 1;
                    }
                }
            }
            continue;
        }
        if stage.is_terminal() {
            continue;
        }
        let req_prom = !submitted_ids.is_empty()
            && node_requires_promoted_in_graph(n, graph, |aid| by_id.get(aid).copied());
        let mut sig = signals_by_id.get(id).copied().unwrap_or_default();
        sig.has_unresolved_deps = sig.has_unresolved_deps
            || has_unresolved_graph_deps(id, graph, |d| {
                done_ids.contains(d) || (!req_prom && submitted_ids.contains(d))
            });
        let eff = with_body_wait_signals(n, &sig);
        let hold = classify_work_hold_state(n, &eff);
        if let Some(h) = hold {
            out.hold_counts.record(h);
        }
        if stage == WorkStage::Todo && hold.is_none() && !eff.has_any_wait() && !eff.is_stopped {
            out.todo_ready_count += 1;
        }
    }
    out
}

const RAW_STORE_TAG_PREFIXES: &[&str] = &[
    TAG_PREFIX_STATUS,
    TAG_PREFIX_PRIORITY,
    TAG_PREFIX_CHANNEL,
    TAG_PREFIX_WL,
    TAG_PREFIX_AREA,
    TAG_PREFIX_GOAL,
    "triage:",
    "source:",
    "origin:",
    "resolution:",
    "requires:",
    "topic:",
    "state:",
    "agent:",
    "human:",
    "role:",
    "external:",
    "node:",
    "tag:",
    "kind:",
];

const RAW_STORE_BARE_TAGS: &[&str] = &[
    TAG_TASK_CONTAINER,
    TAG_TASK_PROPOSAL,
    TAG_TASK_ACTIVITY,
    TAG_AUTO_GROUPED,
    TAG_CIRCUIT_OPEN,
];

const BRACKETED_META_PREFIXES: &[&str] = &[
    "[agents.md",
    "[scope:",
    "[fence:",
    "[file-fence:",
    "[file fence:",
    "[owner directive",
];

const SPEC_HEADING_SUBSTRINGS: &[&str] = &[
    "file ownership",
    "file fence",
    "scope fence",
    "exclusive scope",
    "principles applied",
    "must-handle edge cases",
    "edge cases",
    "non-goals",
    "review & verification",
    "verification",
    "acceptance criteria",
    "out of scope",
    "allowed files",
    "forbidden files",
    "touch only",
    "do not touch",
    "agent spec",
    "technical details",
];

const SCOPE_FENCE_LINE_PREFIXES: &[&str] = &[
    "touch only",
    "do not touch",
    "strictly do not touch",
    "strict exclusive file fence",
    "exclusive file fence",
    "exclusive file ownership",
    "file fence:",
    "scope fence:",
    "file_scopes:",
    "allowed files:",
    "forbidden files:",
    "out of scope:",
    "in-scope files:",
    "instruction watermark",
    "agents_watermark",
    "principles applied",
    "reviewer:",
    "submit with",
    "use cargo_build_jobs",
];

const INLINE_SCOPE_FENCE_MARKERS: &[&str] = &[
    "strict exclusive file fence",
    "strictly do not touch",
    "touch only:",
    "do not touch:",
    "scope fence:",
    "file fence:",
];

const SENTENCE_ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "vs", "etc", "cf", "dr", "mr", "ms", "mrs", "no", "fig", "sec", "incl", "approx",
];

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn find_ascii_ci(haystack: &str, needle_ascii: &str) -> Option<usize> {
    let nlen = needle_ascii.len();
    if nlen == 0 || haystack.len() < nlen {
        return None;
    }
    let nb = needle_ascii.as_bytes();
    let hb = haystack.as_bytes();
    (0..=hb.len() - nlen).find(|&i| {
        haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nlen)
            && hb[i..i + nlen].eq_ignore_ascii_case(nb)
    })
}

fn strip_html_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        match after.find("-->") {
            Some(end) => rest = &after[end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn strip_bracketed_meta(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < line.len() {
        let tail = &line[i..];
        if let Some(rel) = tail.find('[') {
            let open = i + rel;
            let from_open = &line[open..];
            let is_meta = BRACKETED_META_PREFIXES
                .iter()
                .any(|p| strip_prefix_ascii_ci(from_open, p).is_some());
            if is_meta {
                out.push_str(&line[i..open]);
                if out.ends_with('`') {
                    out.pop();
                }
                if let Some(close_rel) = from_open.find(']') {
                    let mut next = open + close_rel + 1;
                    if line.get(next..next + 1) == Some("`") {
                        next += 1;
                    }
                    i = next;
                    continue;
                }
                break;
            }
            out.push_str(&line[i..open + 1]);
            i = open + 1;
        } else {
            out.push_str(tail);
            break;
        }
    }
    out
}

fn parse_markdown_heading(trimmed: &str) -> Option<(usize, &str)> {
    let level = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = trimmed.get(level..)?;
    if rest.starts_with(' ') || rest.starts_with('\t') {
        Some((level, rest.trim()))
    } else {
        None
    }
}

fn is_spec_section_heading(heading: &str) -> bool {
    let lc = heading
        .trim_matches(|c: char| matches!(c, '*' | '_' | '`' | '#' | ' ' | ':'))
        .to_ascii_lowercase();
    matches!(lc.as_str(), "scope" | "fence" | "files" | "tags" | "acceptance")
        || SPEC_HEADING_SUBSTRINGS.iter().any(|sub| lc.contains(sub))
}

fn strip_line_list_prefix(s: &str) -> &str {
    let mut t = s.trim_start();
    while let Some(rest) = t.strip_prefix('>') {
        t = rest.trim_start();
    }
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(marker) {
            return rest.trim_start();
        }
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        if let Some(after) = t.get(digits..) {
            if let Some(rest) = after.strip_prefix(". ").or_else(|| after.strip_prefix(") ")) {
                return rest.trim_start();
            }
        }
    }
    t
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.bytes().all(|b| b == b'-')
            || compact.bytes().all(|b| b == b'*')
            || compact.bytes().all(|b| b == b'_'))
}

fn is_raw_machine_or_uuid_token(core: &str) -> bool {
    let tok = core.trim_matches('-');
    if is_uuid_token(tok) {
        return true;
    }
    if let Some(rest) = strip_prefix_ascii_ci(tok, "msg-") {
        return is_uuid_token(rest) || is_epoch_ts_token(rest);
    }
    if let Some(rest) = strip_prefix_ascii_ci(tok, "node-") {
        return is_uuid_token(rest) || is_epoch_ts_token(rest);
    }
    false
}

fn is_raw_store_tag(core: &str, extra_tag_prefixes: &[&str]) -> bool {
    let tok = core.strip_prefix('#').unwrap_or(core);
    if tok.is_empty() || tok.contains("://") {
        return false;
    }
    if RAW_STORE_BARE_TAGS.iter().any(|b| tok.eq_ignore_ascii_case(b)) {
        return true;
    }
    let valid_tag_tail = |tail: &str| {
        !tail.is_empty()
            && tail.chars().all(|c| {
                c.is_alphanumeric() || matches!(c, ':' | '-' | '_' | '.' | '/' | '*' | '+' | '@')
            })
    };
    RAW_STORE_TAG_PREFIXES
        .iter()
        .chain(extra_tag_prefixes.iter())
        .filter(|p| !p.is_empty())
        .any(|prefix| strip_prefix_ascii_ci(tok, prefix).is_some_and(valid_tag_tail))
}

fn clean_line_tokens(line: &str, extra_tag_prefixes: &[&str]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let is_wrap_lead = |c: char| matches!(c, '(' | '[' | '{' | '"' | '\'' | '`' | '*' | '_');
    let is_wrap_trail = |c: char| {
        matches!(c, ')' | ']' | '}' | '"' | '\'' | '`' | '*' | '_' | '.' | ',' | ';' | ':' | '!' | '?')
    };
    for raw in line.split_whitespace() {
        let lead_end = raw
            .char_indices()
            .find(|&(_, c)| !is_wrap_lead(c))
            .map_or(raw.len(), |(idx, _)| idx);
        let lead = &raw[..lead_end];
        let after_lead = &raw[lead_end..];
        let trail_start = after_lead
            .char_indices()
            .rev()
            .find(|&(_, c)| !is_wrap_trail(c))
            .map_or(0, |(idx, c)| idx + c.len_utf8());
        let core = &after_lead[..trail_start];
        let trail = &after_lead[trail_start..];

        if !core.is_empty()
            && (is_raw_machine_or_uuid_token(core) || is_raw_store_tag(core, extra_tag_prefixes))
        {
            let kept_open: String = lead.chars().filter(|c| matches!(c, '(' | '[')).collect();
            let kept_close: String = trail.chars().filter(|c| matches!(c, ')' | ']')).collect();
            let kept_end: String = trail.chars().filter(|c| matches!(c, '.' | '!' | '?')).collect();
            if !kept_open.is_empty() && kept_close.is_empty() {
                parts.push(kept_open);
            } else if kept_open.is_empty() && !kept_close.is_empty() {
                if let Some(prev) = parts.last_mut() {
                    prev.push_str(&kept_close);
                }
            }
            if !kept_end.is_empty() {
                if let Some(prev) = parts.last_mut() {
                    prev.push_str(&kept_end);
                }
            }
            continue;
        }

        let cleaned = raw.replace('`', "").replace("**", "").replace("__", "");
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }
    parts.join(" ")
}

fn normalize_prose_punctuation(raw: &str) -> String {
    let mut s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let prev = s.clone();
        for (from, to) in [
            ("()", ""),
            ("( )", ""),
            ("(,)", ""),
            ("(, ", "("),
            (" ,)", ")"),
            (",)", ")"),
            ("(; ", "("),
            (";)", ")"),
            ("[]", ""),
            ("[ ]", ""),
            ("( ", "("),
            (" )", ")"),
            ("[ ", "["),
            (" ]", "]"),
            (" .", "."),
            (" ,", ","),
            (" ;", ";"),
            (" :", ":"),
            (" !", "!"),
            (" ?", "?"),
            (",,", ","),
            (",.", "."),
            (";.", "."),
            (":.", "."),
            ("· ·", "·"),
            ("— —", "—"),
            ("  ", " "),
        ] {
            s = s.replace(from, to);
        }
        s = s
            .trim_matches(|c: char| {
                c.is_whitespace() || matches!(c, '—' | '–' | '-' | '·' | '|' | ',' | ';' | ':')
            })
            .to_string();
        if s == prev {
            break;
        }
    }
    s
}

fn is_abbreviation_before_dot(text: &str, dot_idx: usize) -> bool {
    let before = &text[..dot_idx];
    let word = before
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\''))
        .next()
        .unwrap_or("");
    if word.is_empty() {
        return false;
    }
    if word.len() == 1 && word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    let lc = word.to_ascii_lowercase();
    SENTENCE_ABBREVIATIONS.contains(&lc.as_str())
}

fn take_first_sentences(text: &str, max_sentences: usize) -> String {
    if max_sentences == 0 || text.is_empty() {
        return String::new();
    }
    let mut sentences = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        if ch == '.' {
            if text.get(idx + 1..idx + 2) == Some(".")
                || (idx > 0 && text.get(idx - 1..idx) == Some("."))
            {
                continue;
            }
            if is_abbreviation_before_dot(text, idx) {
                continue;
            }
        }
        let mut end = idx + ch.len_utf8();
        while let Some(&(nidx, nch)) = iter.peek() {
            if matches!(nch, '"' | '\'' | ')' | ']') {
                end = nidx + nch.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        let at_boundary = iter.peek().is_none_or(|&(_, nch)| nch.is_whitespace());
        if !at_boundary {
            continue;
        }
        sentences += 1;
        if sentences >= max_sentences {
            return text[..end].trim().to_string();
        }
    }
    text.trim().to_string()
}

fn clean_human_prose(raw: &str, extra_tag_prefixes: &[&str]) -> Option<String> {
    let without_comments = strip_html_comments(raw);
    let mut in_code_fence: Option<&'static str> = None;
    let mut spec_heading_level: Option<usize> = None;
    let mut paragraphs: Vec<String> = Vec::new();
    let mut cur_para: Vec<String> = Vec::new();

    let flush_para = |cur: &mut Vec<String>, paras: &mut Vec<String>| {
        if !cur.is_empty() {
            let joined = normalize_prose_punctuation(&cur.join(" "));
            if joined.chars().any(char::is_alphanumeric) {
                paras.push(joined);
            }
            cur.clear();
        }
    };

    for raw_line in without_comments.lines() {
        let trimmed = raw_line.trim();
        if let Some(fence) = in_code_fence {
            if trimmed.starts_with(fence) {
                in_code_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            flush_para(&mut cur_para, &mut paragraphs);
            in_code_fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            flush_para(&mut cur_para, &mut paragraphs);
            in_code_fence = Some("~~~");
            continue;
        }
        if trimmed.is_empty() || is_horizontal_rule(trimmed) {
            flush_para(&mut cur_para, &mut paragraphs);
            continue;
        }
        if let Some((level, heading)) = parse_markdown_heading(trimmed) {
            flush_para(&mut cur_para, &mut paragraphs);
            if is_spec_section_heading(heading) {
                spec_heading_level = Some(level);
            } else if spec_heading_level.is_some_and(|sl| level <= sl) {
                spec_heading_level = None;
            }
            continue;
        }
        if spec_heading_level.is_some() {
            continue;
        }

        let no_meta = strip_bracketed_meta(trimmed);
        let unbulleted = strip_line_list_prefix(no_meta.trim());
        let plain_check = unbulleted
            .trim_start_matches(['*', '_', '`', ' ', '—', '–', '-', '·'])
            .to_ascii_lowercase();
        if plain_check.is_empty()
            || SCOPE_FENCE_LINE_PREFIXES.iter().any(|p| plain_check.starts_with(p))
        {
            continue;
        }

        let mut line_slice = unbulleted;
        if let Some(cut) = INLINE_SCOPE_FENCE_MARKERS
            .iter()
            .filter_map(|m| find_ascii_ci(line_slice, m))
            .min()
        {
            line_slice = line_slice[..cut].trim_end_matches(|c: char| {
                c.is_whitespace() || matches!(c, '*' | '_' | '(' | '[' | '—' | '–' | '-' | '·' | ';')
            });
        }

        let cleaned_raw =
            normalize_prose_punctuation(&clean_line_tokens(line_slice.trim(), extra_tag_prefixes));
        let mut cleaned = cleaned_raw.as_str();
        for label in ["context:", "summary:", "goal:"] {
            if let Some(rest) = strip_prefix_ascii_ci(cleaned, label) {
                if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                    cleaned = rest.trim_start();
                    break;
                }
            }
        }
        if cleaned.chars().any(char::is_alphanumeric) {
            cur_para.push(cleaned.to_string());
        }
    }
    flush_para(&mut cur_para, &mut paragraphs);

    if paragraphs.is_empty() {
        return None;
    }
    let mut combined = String::new();
    for p in paragraphs {
        if !combined.is_empty() {
            if !combined.ends_with(['.', '!', '?', ':', ';', '…']) {
                combined.push('.');
            }
            combined.push(' ');
        }
        combined.push_str(&p);
    }
    let two_sentences = normalize_prose_punctuation(&take_first_sentences(&combined, 2));
    if !two_sentences.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(snippet_chars(&two_sentences, MAX_HUMAN_SUMMARY_CHARS))
}

/// Projects a plain-English 1-2 sentence `human_summary` (stripped of `[AGENTS.md]` watermarks,
/// scope fences, UUIDs/raw machine IDs, and raw Store tags) alongside the preserved `agent_spec`
/// (omitted when the original text adds nothing past `human_summary`).
///
/// Callers with plugin-owned tag prefixes (such as a wait-tag prefix) pass them via
/// `extra_tag_prefixes` so `packages/tasks` stays decoupled from sibling tag schemas.
pub fn project_work_copy(
    summary: Option<&str>,
    description: Option<&str>,
    extra_tag_prefixes: &[&str],
) -> (Option<String>, Option<String>) {
    let raw_summary = summary.map(str::trim).filter(|s| !s.is_empty());
    let raw_desc = description.map(str::trim).filter(|s| !s.is_empty());
    if raw_summary.is_none() && raw_desc.is_none() {
        return (None, None);
    }
    let human_summary = raw_summary
        .and_then(|s| clean_human_prose(s, extra_tag_prefixes))
        .or_else(|| raw_desc.and_then(|d| clean_human_prose(d, extra_tag_prefixes)));
    let spec_source = raw_desc.or(raw_summary);
    let agent_spec = spec_source
        .filter(|src| human_summary.as_deref() != Some(*src))
        .map(str::to_string);
    (human_summary, agent_spec)
}
