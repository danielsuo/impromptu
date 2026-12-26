//! Typed graph edges, `Needs You` (`AttentionReason`) classification, change/review
//! metadata, rolling `Done` counters, and deterministic `Explore` workstream grouping
//! (`specs/tasks.md` §§3.3, 3.4, 7.1, 7.2, 7.5).
//!
//! Zero dependency on sibling runtime/policy plugins and zero raw wait-tag parsing;
//! callers supply pre-projected [`TaskWaitSignals`] from their wait-state owner.

use crate::badge::has_terminal_done_resolution;
use crate::blocker::{summarize_error_line, summarize_node_failure};
use crate::config::TaskSlaConfig;
use crate::dag::{
    has_verified_submitted_change, is_prereq_satisfied, is_prereq_verified_submitted_raw,
    requires_promoted_prereqs,
};
use crate::migrate::LEGACY_KIND_TAG;
use crate::schema::{
    AssignedToEdge, BlocksEdge, DependsOnEdge, DerivedFromEdge, RelatesToEdge, ReviewByEdge,
    SubtaskOfEdge, SupersededByEdge,
};
use crate::types::{
    blocked_kind_of, has_open_decision, has_tag, is_container_node, parse_node_handle,
    status_of_node, BlockedKind, TaskResolution, TaskStatus, EDGE_KIND_CHILD_OF,
    EDGE_KIND_STEP_OF, MAX_TASK_DEPTH, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    TAG_PREFIX_AREA, TAG_PREFIX_CHANNEL, TAG_SUPERSEDED, TAG_TASK, TAG_TRIAGE,
};
use impromptu_store::backend::{StoreRead, StoreReadResult};
use impromptu_store::{Edge, EdgeKind, EdgeSchema, Node, Store, TypedEdge, TypedEdgeRecord};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const DONE_WINDOW_30M_MS: i64 = 30 * 60 * 1_000;
pub const DONE_WINDOW_24H_MS: i64 = 24 * 60 * 60 * 1_000;
pub const DEFAULT_MAX_RETRY_FAILURES: u32 = 2;

const KNOWN_AREA_SLUGS: &[&str] = &[
    "agents",
    "core",
    "cron",
    "docs",
    "eval",
    "feedback",
    "flywheel",
    "fs",
    "gemini",
    "imp",
    "knowledge",
    "mobile",
    "models",
    "net",
    "pulse",
    "services",
    "shell",
    "skills",
    "spawn",
    "specs",
    "speech2text",
    "store",
    "swarm",
    "tape",
    "tasks",
    "telemetry",
    "turn",
    "ui",
    "verifiers",
    "workbench",
];

const TOP_LEVEL_SCOPE_AREAS: &[&str] = &[
    "agents", "core", "docs", "eval", "imp", "mobile", "skills", "specs", "ui", "verifiers",
];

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

impl TaskEdgeGraph {
    /// Loads and normalizes all task typed edges in one batched `StoreRead::Snapshot`.
    /// Containment precedence: `subtask_of` > `child_of` > legacy cutover parent edge.
    /// Dependency normalization: `depends_on` plus inverted `blocks`.
    pub fn load(store: &Store) -> Result<Self, String> {
        let kinds = [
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
        let reads = kinds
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
            match idx {
                0 => {
                    for e in edges {
                        if let Some((child, parent)) = typed_node_target::<SubtaskOfEdge>(e) {
                            g.insert_parent(child, parent);
                        }
                    }
                }
                1 => {
                    for e in edges {
                        if let Some((child, parent)) = typed_node_target::<ChildOfEdge>(e) {
                            g.insert_parent(child, parent);
                        }
                    }
                }
                2 => {
                    for e in edges {
                        if let Some(parent) = parse_node_handle(&e.dst) {
                            g.insert_parent(e.src, parent.to_string());
                        }
                    }
                }
                3 => {
                    for e in edges {
                        if let Some((dep, prereq)) = typed_node_target::<DependsOnEdge>(e) {
                            g.insert_dep(dep, prereq);
                        }
                    }
                }
                4 => {
                    for e in edges {
                        if let Some((prereq, dep)) = typed_node_target::<BlocksEdge>(e) {
                            g.insert_dep(dep, prereq);
                        }
                    }
                }
                5 => {
                    for e in edges {
                        if let Some((src, dst)) = typed_handle_target::<DerivedFromEdge>(e) {
                            g.derived_from.entry(src).or_default().insert(dst);
                        }
                    }
                }
                6 => {
                    for e in edges {
                        if let Some((src, dst)) = typed_node_target::<RelatesToEdge>(e) {
                            if src != dst {
                                g.relates_to.entry(src).or_default().insert(dst);
                            }
                        }
                    }
                }
                7 => {
                    for e in edges {
                        if let Some((src, dst)) = typed_handle_target::<AssignedToEdge>(e) {
                            g.insert_actor_link(true, src, dst);
                        }
                    }
                }
                8 => {
                    for e in edges {
                        if let Some((src, dst)) = typed_handle_target::<ReviewByEdge>(e) {
                            g.insert_actor_link(false, src, dst);
                        }
                    }
                }
                9 => {
                    for e in edges {
                        if let Some((src, dst)) = typed_node_target::<SupersededByEdge>(e) {
                            g.superseded_by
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
        Ok(g)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StageCounts {
    pub blocked: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub approved: usize,
    pub todo: usize,
    pub done: usize,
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

fn non_empty_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn pos_i64(body: &Value, key: &str) -> Option<i64> {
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

fn single_line_snippet(raw: &str, max_chars: usize) -> String {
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
    let bk = blocked_kind_of(node);
    let other_only = signals.has_other_human_wait && !signals.has_viewer_wait;

    let own_decision = !other_only
        && (has_open_decision(body) || (!is_container && status == TaskStatus::NeedsDecision));
    let owner_hold = !is_container
        && !parked
        && status == TaskStatus::Blocked
        && bk == Some(BlockedKind::Owner)
        && (signals.has_viewer_wait
            || (!signals.has_other_human_wait && !signals.has_autonomous_wait));
    let is_review =
        signals.has_viewer_wait && (status == TaskStatus::InReview || signals.viewer_review_requested);
    let is_triage = !parked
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

    if parked || is_container {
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
        TaskStatus::Approved => (sla.approved_ms, "approved", "approved", "Waiting to land"),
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
    if status.is_terminal() || status == TaskStatus::Blocked || is_parked_task(node) {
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

/// Extracts normalized `Area / Plugin` facet slugs from tags and `file_scopes` (§3.3, §7.2).
pub fn extract_task_areas(tags: &[String], file_scopes: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for raw in tags {
        let lc = raw.trim().to_ascii_lowercase();
        if let Some(rest) = lc.strip_prefix(TAG_PREFIX_AREA) {
            let slug = rest.trim();
            if !slug.is_empty() {
                out.insert(slug.to_string());
            }
        } else if KNOWN_AREA_SLUGS.binary_search(&lc.as_str()).is_ok() {
            out.insert(lc);
        }
    }
    for raw in file_scopes {
        let clean = raw.trim().trim_start_matches("./").trim_start_matches('/').to_ascii_lowercase();
        let mut parts = clean.split('/').filter(|p| !p.is_empty());
        let Some(first) = parts.next() else {
            continue;
        };
        if first == "plugins" {
            if let Some(slug) = parts.next() {
                if !slug.contains('*') && !slug.contains('.') {
                    out.insert(slug.to_string());
                }
            }
        } else if TOP_LEVEL_SCOPE_AREAS.binary_search(&first).is_ok() {
            out.insert(first.to_string());
        }
    }
    out.into_iter().collect()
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
    let state = if let Some(ref rev) = promoted_rev {
        Some(format!("promoted @ {rev}"))
    } else if let (Some(ref bid), Some(ref ph)) = (&batch_id, &batch_phase) {
        Some(format!("batch:{bid} {ph}"))
    } else if submitted_change.is_some() {
        Some("submitted".to_string())
    } else if status_of_node(node) == TaskStatus::InReview {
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
        if has_tag(&n.tags, TAG_SUPERSEDED)
            || has_terminal_done_resolution(n)
            || non_empty_str(&n.body, "superseded_by").is_some()
        {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkstreamKind {
    Container,
    Thread,
    Chain,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkstreamOriginThread {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CriticalBlockerView {
    pub task_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<AttentionReason>,
    pub unblocks_count: usize,
    pub chain_len: usize,
    pub external: bool,
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkstreamView {
    pub id: String,
    pub kind: WorkstreamKind,
    pub title: String,
    pub done_count: usize,
    pub total_count: usize,
    pub leaf_counts: BTreeMap<String, usize>,
    pub active_agents: Vec<String>,
    pub critical_blocker: Option<CriticalBlockerView>,
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread: Option<WorkstreamOriginThread>,
    pub completed: bool,
    pub task_ids: Vec<String>,
    pub updated_at: i64,
    pub priority: u8,
}

fn channel_of_node(node: &Node) -> Option<String> {
    non_empty_str(&node.body, "channel").map(str::to_string).or_else(|| {
        node.tags.iter().find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL)).map(str::to_string)
    })
}

fn title_of_node(node: &Node) -> String {
    non_empty_str(&node.body, "title")
        .or_else(|| non_empty_str(&node.body, "summary"))
        .or_else(|| non_empty_str(&node.body, "body"))
        .or_else(|| non_empty_str(&node.body, "text"))
        .map(|s| single_line_snippet(s, 120))
        .unwrap_or_else(|| node.id.clone())
}

fn is_concrete_actor(raw: &str) -> bool {
    let t = raw.trim().to_ascii_lowercase();
    !t.is_empty()
        && !t.starts_with("role:")
        && !t.starts_with("node:")
        && !t.starts_with("external:")
        && !t.starts_with("system:")
        && !matches!(t.as_str(), "system" | "store" | "unknown")
}

fn origin_thread_id_of(
    node: &Node,
    graph: &TaskEdgeGraph,
    extra_nodes: &BTreeMap<String, Node>,
) -> Option<String> {
    if let Some(tid) = non_empty_str(&node.body, "origin_thread_id") {
        return Some(tid.to_string());
    }
    let origins = graph.derived_from.get(&node.id)?;
    for h in origins {
        let oid = parse_node_handle(h).unwrap_or(h.trim());
        if let Some(on) = extra_nodes.get(oid).filter(|n| !n.deleted) {
            if let Some(tid) = non_empty_str(&on.body, "thread_id") {
                return Some(tid.to_string());
            }
            return Some(on.id.clone());
        }
        if !oid.is_empty() {
            return Some(oid.to_string());
        }
    }
    None
}

fn longest_downstream_chain(
    id: &str,
    member_open: &BTreeSet<String>,
    graph: &TaskEdgeGraph,
    memo: &mut BTreeMap<String, usize>,
    visiting: &mut BTreeSet<String>,
) -> usize {
    if let Some(&v) = memo.get(id) {
        return v;
    }
    if !visiting.insert(id.to_string()) {
        return 0;
    }
    let mut best = 0usize;
    if let Some(nexts) = graph.unblocks.get(id) {
        for nxt in nexts {
            if member_open.contains(nxt) {
                best = best.max(1 + longest_downstream_chain(nxt, member_open, graph, memo, visiting));
            }
        }
    }
    visiting.remove(id);
    memo.insert(id.to_string(), best);
    best
}

struct WorkstreamBuildCtx<'a> {
    by_id: &'a BTreeMap<String, &'a Node>,
    live_ids: &'a BTreeSet<String>,
    extra_nodes: &'a BTreeMap<String, Node>,
    graph: &'a TaskEdgeGraph,
    attentions: &'a BTreeMap<String, TaskAttention>,
    unblocks_map: &'a BTreeMap<String, usize>,
}

fn build_workstream(
    ctx: &WorkstreamBuildCtx<'_>,
    id: String,
    kind: WorkstreamKind,
    title: String,
    mut task_ids: Vec<String>,
    origin_thread: Option<WorkstreamOriginThread>,
) -> WorkstreamView {
    task_ids.sort();
    task_ids.dedup();
    let member_set: BTreeSet<String> = task_ids.iter().cloned().collect();
    let mut leaf_counts: BTreeMap<String, usize> = BTreeMap::new();
    for k in ["done", "approved", "in_review", "in_progress", "todo", "blocked"] {
        leaf_counts.insert(k.to_string(), 0);
    }
    let mut done_count = 0usize;
    let mut total_count = 0usize;
    let mut agents = BTreeSet::new();
    let mut areas = BTreeSet::new();
    let mut member_open = BTreeSet::new();
    let mut updated_at = 0i64;
    let mut priority = 4u8;

    for tid in &task_ids {
        let Some(node) = ctx.by_id.get(tid).copied() else {
            continue;
        };
        updated_at = updated_at.max(node.updated_at);
        let st = status_of_node(node);
        let p = node.body.get("priority").and_then(Value::as_u64).unwrap_or(2).min(4) as u8;
        if !st.is_terminal() {
            priority = priority.min(p);
            member_open.insert(tid.clone());
        }
        for a in extract_task_areas(&node.tags, &file_scopes_of(node)) {
            areas.insert(a);
        }
        if ctx.graph.is_container(node, ctx.live_ids) || st == TaskStatus::Archived {
            continue;
        }
        total_count += 1;
        if st == TaskStatus::Done {
            done_count += 1;
        }
        *leaf_counts.entry(st.as_str().to_string()).or_insert(0) += 1;
        if st.is_active() {
            let mut added = false;
            for map in [&ctx.graph.working_on, &ctx.graph.assigned_to, &ctx.graph.review_by] {
                if let Some(set) = map.get(tid) {
                    for a in set {
                        if is_concrete_actor(a) {
                            agents.insert(a.clone());
                            added = true;
                        }
                    }
                }
            }
            if !added {
                for key in ["dispatched_worker", "dispatched_reviewer", "owner"] {
                    if let Some(a) = non_empty_str(&node.body, key).filter(|a| is_concrete_actor(a))
                    {
                        agents.insert(a.to_string());
                    }
                }
            }
        }
    }

    let mut memo = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    let lookup_node = |nid: &str| ctx.by_id.get(nid).copied().or_else(|| ctx.extra_nodes.get(nid));
    let mut candidates: BTreeSet<String> = member_open.clone();
    let mut external_requires_promoted: BTreeSet<String> = BTreeSet::new();
    for tid in &member_open {
        if let Some(deps) = ctx.graph.depends_on.get(tid) {
            let req_prom = ctx
                .by_id
                .get(tid)
                .is_some_and(|tn| node_requires_promoted_in_graph(tn, ctx.graph, lookup_node));
            for d in deps {
                if !member_set.contains(d) {
                    candidates.insert(d.clone());
                    if req_prom {
                        external_requires_promoted.insert(d.clone());
                    }
                }
            }
        }
    }
    type BlockerRank = (u8, u8, std::cmp::Reverse<usize>, std::cmp::Reverse<usize>, u8, String);
    let mut best: Option<(BlockerRank, CriticalBlockerView)> = None;
    for cid in candidates {
        let external = !member_set.contains(&cid);
        let node_opt = lookup_node(&cid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK));
        let (st_opt, title_c, prio_c, missing) = match node_opt {
            Some(n) => {
                let st = status_of_node(n);
                if st == TaskStatus::Done
                    || (external
                        && !external_requires_promoted.contains(&cid)
                        && is_prereq_verified_submitted_raw(&n.tags, &n.body))
                {
                    continue;
                }
                let p = n.body.get("priority").and_then(Value::as_u64).unwrap_or(2).min(4) as u8;
                (Some(st), title_of_node(n), p, st == TaskStatus::Archived)
            }
            None => (None, cid.clone(), 1, true),
        };
        let attn = ctx.attentions.get(&cid).map(|a| a.reason);
        let halting = attn.is_some()
            || missing
            || external
            || matches!(st_opt, Some(TaskStatus::Blocked | TaskStatus::NeedsDecision));
        if !halting {
            continue;
        }
        let chain_len =
            longest_downstream_chain(&cid, &member_open, ctx.graph, &mut memo, &mut visiting);
        let unblocks_count = ctx.unblocks_map.get(&cid).copied().unwrap_or(chain_len);
        let attn_rank = match attn {
            Some(AttentionReason::Decision) => (0u8, 0u8),
            Some(AttentionReason::Review) => (0, 1),
            Some(AttentionReason::Triage) => (0, 2),
            Some(AttentionReason::Stalled) => (0, 3),
            None => (1, 4),
        };
        let key = (
            attn_rank.0,
            attn_rank.1,
            std::cmp::Reverse(chain_len),
            std::cmp::Reverse(unblocks_count),
            prio_c,
            cid.clone(),
        );
        if best.as_ref().is_none_or(|(bk, _)| key < *bk) {
            best = Some((
                key,
                CriticalBlockerView {
                    task_id: cid,
                    title: title_c,
                    status: st_opt,
                    attention_reason: attn,
                    unblocks_count,
                    chain_len,
                    external,
                    missing,
                },
            ));
        }
    }

    let completed = member_open.is_empty() && (total_count == 0 || done_count == total_count);
    WorkstreamView {
        id,
        kind,
        title,
        done_count,
        total_count,
        leaf_counts,
        active_agents: agents.into_iter().collect(),
        critical_blocker: best.map(|(_, v)| v),
        areas: areas.into_iter().collect(),
        origin_thread,
        completed,
        task_ids,
        updated_at,
        priority,
    }
}

/// Partitions live, non-superseded tasks into mutually exclusive `Explore` workstreams
/// (`specs/tasks.md` §7.2). Returns `(all_sorted_workstreams, completed_workstream_count)`.
pub fn project_workstreams(
    tasks: &[Node],
    extra_nodes: &BTreeMap<String, Node>,
    graph: &TaskEdgeGraph,
    attentions: &BTreeMap<String, TaskAttention>,
    unblocks_map: &BTreeMap<String, usize>,
) -> (Vec<WorkstreamView>, usize) {
    let mut by_id: BTreeMap<String, &Node> = BTreeMap::new();
    for n in tasks {
        if !n.deleted && has_tag(&n.tags, TAG_TASK) && !has_tag(&n.tags, TAG_SUPERSEDED) {
            by_id.insert(n.id.clone(), n);
        }
    }
    let live_ids: BTreeSet<String> = by_id.keys().cloned().collect();
    let is_valid_parent = |pid: &str| -> bool {
        live_ids.contains(pid)
            || extra_nodes
                .get(pid)
                .is_some_and(|n| !n.deleted && (has_tag(&n.tags, TAG_TASK) || has_tag(&n.tags, LEGACY_KIND_TAG)))
    };

    let ctx = WorkstreamBuildCtx {
        by_id: &by_id,
        live_ids: &live_ids,
        extra_nodes,
        graph,
        attentions,
        unblocks_map,
    };

    let mut assigned = BTreeSet::new();
    let mut out = Vec::new();

    // Tier 1: Container task / legacy parent roots with >= 1 live descendant.
    let mut container_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tid in &live_ids {
        let mut cur = tid.as_str();
        let mut seen = BTreeSet::from([cur]);
        let mut hops = 0usize;
        while hops < MAX_TASK_DEPTH {
            let Some(pid) = graph.parent_by_child.get(cur).map(String::as_str) else {
                break;
            };
            if !is_valid_parent(pid) || !seen.insert(pid) {
                break;
            }
            cur = pid;
            hops += 1;
        }
        if cur != tid.as_str() {
            container_groups.entry(cur.to_string()).or_default().push(tid.clone());
        }
    }
    for (root_id, mut members) in container_groups {
        if live_ids.contains(&root_id) {
            members.push(root_id.clone());
        }
        for m in &members {
            assigned.insert(m.clone());
        }
        let root_node = by_id.get(&root_id).copied().or_else(|| extra_nodes.get(&root_id));
        let title = root_node.map(title_of_node).unwrap_or_else(|| root_id.clone());
        let origin_thread = root_node.and_then(|rn| {
            let tid = origin_thread_id_of(rn, graph, extra_nodes)?;
            let tn = extra_nodes.get(&tid).filter(|n| !n.deleted);
            Some(WorkstreamOriginThread {
                id: tid,
                channel: tn.and_then(channel_of_node).or_else(|| channel_of_node(rn)),
                title: tn.map(title_of_node),
            })
        });
        out.push(build_workstream(
            &ctx,
            root_id,
            WorkstreamKind::Container,
            title,
            members,
            origin_thread,
        ));
    }

    // Tier 2: Origin-thread clusters (>= 2 ungrouped root tasks sharing origin_thread_id).
    let mut by_thread: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (tid, node) in &by_id {
        if assigned.contains(tid) {
            continue;
        }
        if let Some(ot) = origin_thread_id_of(node, graph, extra_nodes) {
            by_thread.entry(ot).or_default().push(tid.clone());
        }
    }
    for (thread_id, members) in by_thread {
        if members.len() < 2 {
            continue;
        }
        for m in &members {
            assigned.insert(m.clone());
        }
        let tn = extra_nodes.get(&thread_id).filter(|n| !n.deleted);
        let first = members.first().and_then(|id| by_id.get(id).copied());
        let title = tn
            .map(title_of_node)
            .or_else(|| first.map(title_of_node))
            .unwrap_or_else(|| thread_id.clone());
        let channel = tn.and_then(channel_of_node).or_else(|| first.and_then(channel_of_node));
        out.push(build_workstream(
            &ctx,
            format!("thread:{thread_id}"),
            WorkstreamKind::Thread,
            title.clone(),
            members,
            Some(WorkstreamOriginThread { id: thread_id, channel, title: Some(title) }),
        ));
    }

    // Tier 3: Weakly connected dependency chains (>= 2 remaining ungrouped root tasks).
    let remaining: BTreeSet<String> =
        live_ids.iter().filter(|id| !assigned.contains(*id)).cloned().collect();
    let mut visited = BTreeSet::new();
    let mut active_singletons = Vec::new();
    let mut done_singletons = Vec::new();
    for start in &remaining {
        if !visited.insert(start.clone()) {
            continue;
        }
        let mut comp = vec![start.clone()];
        let mut q = VecDeque::from([start.clone()]);
        while let Some(cur) = q.pop_front() {
            for map in [&graph.depends_on, &graph.unblocks] {
                if let Some(nbrs) = map.get(&cur) {
                    for nbr in nbrs {
                        if remaining.contains(nbr) && visited.insert(nbr.clone()) {
                            comp.push(nbr.clone());
                            q.push_back(nbr.clone());
                        }
                    }
                }
            }
        }
        comp.sort();
        if comp.len() >= 2 {
            let head = comp[0].clone();
            let title = by_id.get(&head).map(|n| title_of_node(n)).unwrap_or_else(|| head.clone());
            out.push(build_workstream(
                &ctx,
                format!("chain:{head}"),
                WorkstreamKind::Chain,
                title,
                comp,
                None,
            ));
        } else if by_id.get(start).is_some_and(|n| status_of_node(n).is_terminal()) {
            done_singletons.push(start.clone());
        } else {
            active_singletons.push(start.clone());
        }
    }

    if !active_singletons.is_empty() {
        out.push(build_workstream(
            &ctx,
            "standalone".to_string(),
            WorkstreamKind::Standalone,
            "Standalone".to_string(),
            active_singletons,
            None,
        ));
    }
    if !done_singletons.is_empty() {
        out.push(build_workstream(
            &ctx,
            "standalone-completed".to_string(),
            WorkstreamKind::Standalone,
            "Standalone (completed)".to_string(),
            done_singletons,
            None,
        ));
    }

    out.sort_by(|a, b| {
        let rank = |w: &WorkstreamView| {
            let has_ny = w.critical_blocker.as_ref().is_some_and(|c| c.attention_reason.is_some());
            let cb_unblocks = w.critical_blocker.as_ref().map_or(0, |c| c.unblocks_count);
            let active_leaves = w.leaf_counts.get("in_progress").copied().unwrap_or(0)
                + w.leaf_counts.get("in_review").copied().unwrap_or(0)
                + w.leaf_counts.get("approved").copied().unwrap_or(0);
            (
                w.completed,
                w.kind == WorkstreamKind::Standalone,
                !has_ny,
                std::cmp::Reverse(cb_unblocks),
                std::cmp::Reverse(active_leaves),
                w.priority,
                std::cmp::Reverse(w.updated_at),
            )
        };
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });

    let completed_count = out.iter().filter(|w| w.completed).count();
    (out, completed_count)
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

/// Projects a `derived_from` origin handle with graceful deleted/unavailable stubs.
pub fn build_origin_entry(handle: &str, nodes: &BTreeMap<String, Node>, max_chars: usize) -> Value {
    let nid = parse_node_handle(handle).unwrap_or(handle.trim());
    match nodes.get(nid) {
        Some(node) if !node.deleted => {
            let title = non_empty_str(&node.body, "title").map(str::to_string);
            let text = ["text", "body", "content", "summary"]
                .into_iter()
                .find_map(|k| node.body.get(k).and_then(Value::as_str))
                .map(|s| snippet_chars(s, max_chars))
                .filter(|s| !s.is_empty());
            let author = node
                .body
                .get("author")
                .or_else(|| node.body.get("sender"))
                .and_then(Value::as_str)
                .unwrap_or(&node.owner);
            let thread_id = non_empty_str(&node.body, "thread_id").unwrap_or(nid);
            json!({
                "handle": handle,
                "id": nid,
                "exists": true,
                "deleted": false,
                "title": title,
                "text": text,
                "author": author,
                "channel": channel_of_node(node),
                "thread_id": thread_id,
                "tags": node.tags,
            })
        }
        Some(_) => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": true,
            "stub": "Origin message deleted",
        }),
        None => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": false,
            "stub": "Origin message unavailable",
        }),
    }
}

/// Projects a resolved task edge endpoint (`depends_on`, `unblocks`, `relates_to`) using the
/// default code-level unlock rule (`status:done` or verified-submitted `status:approved`).
pub fn build_prereq_entry(dep_id: &str, nodes: &BTreeMap<String, Node>) -> Value {
    build_prereq_entry_for(dep_id, nodes, false)
}

/// Projects a task prerequisite endpoint, gating `resolved` on full `status:done` when
/// `requires_promoted` is `true`.
pub fn build_prereq_entry_for(
    dep_id: &str,
    nodes: &BTreeMap<String, Node>,
    requires_promoted: bool,
) -> Value {
    match nodes.get(dep_id) {
        Some(node) if !node.deleted && has_tag(&node.tags, TAG_TASK) => {
            let st = status_of_node(node);
            let resolved = is_prereq_satisfied(node, requires_promoted);
            let state = if st == TaskStatus::Done {
                "done"
            } else if resolved {
                "submitted"
            } else {
                "unresolved"
            };
            let title = node.body.get("title").and_then(Value::as_str).unwrap_or(dep_id);
            json!({
                "id": dep_id,
                "exists": true,
                "deleted": false,
                "title": title,
                "status": st.as_str(),
                "state": state,
                "resolved": resolved,
            })
        }
        other => json!({
            "id": dep_id,
            "exists": false,
            "deleted": other.is_some_and(|n| n.deleted),
            "title": Value::Null,
            "status": Value::Null,
            "state": "missing",
            "resolved": false,
        }),
    }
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
